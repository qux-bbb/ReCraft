// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! A `Session` is the in-memory analysis view over one project database.
//!
//! Responsibilities (M0):
//! - own the writer `Project`, the parsed PE metadata and the segment table;
//! - page-cache the original image bytes so decoding does not hit SQLite per instruction;
//! - keep per-byte flags (code/data/head) with a page cache;
//! - apply user [`Command`]s atomically together with their journal record, and undo/redo;
//! - expose read-only views (linear disassembly) to the CLI/UI.
//!
//! Threading: the session is single-threaded (the writer thread). UI/MCP readers use a
//! separate `ReadOnlyProject` connection.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use recraft_common::{Address, AddressRange, Error, Result};
use recraft_decode::{DecodeCache, Formatter, Insn, Mode, decode};
use recraft_format::{Arch, Format, Image, PdataEntry};
use recraft_storage::{JournalEntry, Project};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::command::{
    self, Command, CommentKind, Effect, JournalRecord, NAME_KIND_AUTO, NAME_KIND_LOADER, StructDef,
    StructField,
};
use crate::flags::{CodeData, Flags, FlagsStore};
use crate::listing::{self, ListingHints, ListingSymbols, SharedSymbols};
use crate::segments::{self, Segment};
use crate::snapshot::SessionSnapshot;
use crate::view::{
    DisasmLine, FunctionInfo, STRING_KIND_USER, SessionView, StringEntry, StringOverride,
    XrefEntry, x86_kuna_enabled,
};

const IMAGE_PAGE_BYTES: u64 = 0x1_0000;
const IMAGE_CACHE_PAGES: usize = 512;
const FLAGS_CACHE_PAGES: usize = 1024;
const DECODE_CACHE_ENTRIES: usize = 65_536;

/// `meta` key holding the serialized [`Image`].
const IMAGE_META_KEY: &str = "image_meta";
/// The key 0.1.0 wrote the same JSON under; read for older projects.
const LEGACY_IMAGE_META_KEY: &str = "pe_meta";
/// Upper bound on the instruction sweep used to find the instruction before an address.
const SWEEP_LIMIT: usize = 50_000;

/// `func.flags` bit marking functions produced by automatic analysis (derived data).
pub const FUNC_FLAG_AUTO: u32 = 1;

/// Salt for the rendered-pseudocode cache. Bump it when the emitter's output changes in a way
/// [`Session::pseudocode_fingerprint`] cannot see (formatting, pass order, ...).
pub const PSEUDOCODE_CACHE_SALT: u32 = 1;

/// Result of IDA's `A` (MakeStrlit) on one listing address or selection.
///
/// Only [`Created`](Self::Created) and [`Restored`](Self::Restored) change the
/// project. The remaining cases are refusals that leave the store untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MakeStringOutcome {
    Created { addr: Address, len: u32 },
    Restored { addr: Address },
    AlreadyPresent { addr: Address },
    NotUndefined { addr: Address },
    OverlapsString { addr: Address },
    NoTerminatedText { addr: Address },
}

/// One journal record as reported to callers of [`Session::undo_report`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRecord {
    pub seq: i64,
    pub cmd: String,
    pub origin: String,
    pub ts: i64,
    pub batch: Option<i64>,
}

impl UndoRecord {
    fn from_entry(entry: &JournalEntry) -> Self {
        UndoRecord {
            seq: entry.seq,
            cmd: entry.cmd.clone(),
            origin: entry.origin.clone(),
            ts: entry.ts,
            batch: entry.batch,
        }
    }
}

/// What one undo reverted: the records (newest first) and the ranges to redraw.
#[derive(Debug, Clone)]
pub struct UndoReport {
    pub records: Vec<UndoRecord>,
    pub effect: Effect,
}

/// Page cache over the project's original image bytes.
struct ImageCache {
    pages: HashMap<u64, Vec<u8>>,
    order: VecDeque<u64>,
    capacity: usize,
}

impl ImageCache {
    fn new(capacity: usize) -> Self {
        Self {
            pages: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    fn page(&mut self, project: &Project, page_no: u64) -> Result<&[u8]> {
        if self.pages.contains_key(&page_no) {
            touch(&mut self.order, page_no);
        } else {
            let data = project.read_image(page_no * IMAGE_PAGE_BYTES, IMAGE_PAGE_BYTES as usize)?;
            while self.order.len() >= self.capacity {
                if let Some(evicted) = self.order.pop_front() {
                    self.pages.remove(&evicted);
                } else {
                    break;
                }
            }
            self.pages.insert(page_no, data);
            self.order.push_back(page_no);
        }
        self.pages
            .get(&page_no)
            .map(Vec::as_slice)
            .ok_or_else(|| Error::internal("image page vanished from cache"))
    }

    /// Read at a *file* offset (the cache is keyed by file offset, not VA).
    fn read_file_at(&mut self, project: &Project, offset: u64, out: &mut [u8]) -> Result<usize> {
        let mut filled = 0usize;
        while filled < out.len() {
            let cursor = offset.saturating_add(filled as u64);
            let page_no = cursor / IMAGE_PAGE_BYTES;
            let page = self.page(project, page_no)?;
            let inner = (cursor % IMAGE_PAGE_BYTES) as usize;
            if inner >= page.len() {
                break;
            }
            let take = (page.len() - inner).min(out.len() - filled);
            out[filled..filled + take].copy_from_slice(&page[inner..inner + take]);
            filled += take;
        }
        Ok(filled)
    }
}

fn touch(order: &mut VecDeque<u64>, key: u64) {
    if let Some(position) = order.iter().position(|&value| value == key)
        && position + 1 != order.len()
    {
        order.remove(position);
        order.push_back(key);
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Open/create one ReCraft project and provide the analysis-facing API.
pub struct Session {
    project: Project,
    image: Image,
    format: Format,
    arch: Arch,
    mode: Mode,
    segments: Vec<Segment>,
    // The two front-end caches are interior-mutable so `Session` can satisfy `SessionView`
    // with `&self`; rendering never mutates the project itself.
    image_cache: RefCell<ImageCache>,
    flags: FlagsStore,
    decoders: RefCell<DecodeCache>,
    /// Symbol table the listing renders through (names, function starts, mapped ranges).
    /// Rebuilt on the next listing after an edit; see [`Session::listing_symbols`].
    listing_symbols: RefCell<Option<Arc<ListingSymbols>>>,
    /// Provenance stamped on every journal record this session writes (`cli`, `mcp`,
    /// `gui`, `ai`, ...): the journal is shared by every front end.
    origin: String,
}

impl Session {
    /// Import an executable file into a new project at `path`.
    pub fn create(
        path: &Path,
        bytes: &[u8],
        progress: &mut dyn FnMut(u64, u64),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let loaded = recraft_format::load(bytes)?;
        let image = loaded.image;
        let format = loaded.format;
        let arch = loaded.arch;
        let segments = segments::from_image(&image);
        let format_name = format.meta_name(arch);
        let original_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("program")
            .to_owned();
        let project = Project::create(
            path,
            bytes,
            &original_name,
            format_name,
            progress,
            cancelled,
        )?;

        let json = serde_json::to_string(&image)
            .map_err(|error| Error::internal(format!("serialize image metadata: {error}")))?;
        project.set_meta_string(IMAGE_META_KEY, &json)?;
        project.set_meta_string("arch", arch.name())?;
        write_segments(project.conn(), &segments)?;
        install_initial_names(project.conn(), &image)?;

        Ok(Self {
            mode: Mode::from_is_64(image.is_64),
            image,
            format,
            arch,
            segments,
            project,
            image_cache: RefCell::new(ImageCache::new(IMAGE_CACHE_PAGES)),
            flags: FlagsStore::new(FLAGS_CACHE_PAGES),
            decoders: RefCell::new(DecodeCache::new(DECODE_CACHE_ENTRIES)),
            listing_symbols: RefCell::new(None),
            origin: "user".to_owned(),
        })
    }

    /// Re-open an existing project (no image bytes are re-read up front).
    pub fn open(path: &Path) -> Result<Self> {
        let project = Project::open(path)?;
        // `image_meta` is the neutral key; 0.1.0 wrote the same JSON under `pe_meta`.
        let json = match project.meta_string(IMAGE_META_KEY)? {
            Some(json) => Some(json),
            None => project.meta_string(LEGACY_IMAGE_META_KEY)?,
        };
        let json = json.ok_or_else(|| {
            Error::storage("project is missing image metadata (re-import the binary)")
        })?;
        let mut image: Image = serde_json::from_str(&json)
            .map_err(|error| Error::internal(format!("corrupt image metadata: {error}")))?;
        // Projects imported before the DLL flag was stored carry no `is_dll`; the PE header
        // in the stored image answers it without re-reading the image.
        if !image.is_dll {
            image.is_dll = stored_image_is_dll(&project).unwrap_or(false);
        }
        // Projects imported before the `.pdata` entry addresses were stored: rebuild them
        // from the original file, so a re-run of analysis can persist the
        // `; DATA XREF: .pdata:…o` references IDA shows. The bytes are the original file,
        // so the loader reads them exactly like an import would; the refreshed metadata is
        // written back, making this a one-time cost per old project.
        if image.pdata_entries.is_empty()
            && !image.pdata_functions.is_empty()
            && let Some(entries) = reload_pdata_entries(&project)
        {
            image.pdata_entries = entries;
            if let Ok(json) = serde_json::to_string(&image) {
                let _ = project.set_meta_string(IMAGE_META_KEY, &json);
            }
        }
        let format = project
            .meta_string("format")?
            .and_then(|value| Format::from_meta(&value))
            .unwrap_or(Format::Pe);
        let arch = project
            .meta_string("arch")?
            .and_then(|value| Arch::from_name(&value))
            .unwrap_or(if image.is_64 { Arch::X64 } else { Arch::X86 });
        let segments = segments::from_image(&image);
        // Best effort: a project that cannot take the cosmetic re-label (another writer holds
        // the database) still opens; the next open retries it.
        let _ = refresh_entry_name(project.conn(), &image);
        Ok(Self {
            mode: Mode::from_is_64(image.is_64),
            image,
            format,
            arch,
            segments,
            project,
            image_cache: RefCell::new(ImageCache::new(IMAGE_CACHE_PAGES)),
            flags: FlagsStore::new(FLAGS_CACHE_PAGES),
            decoders: RefCell::new(DecodeCache::new(DECODE_CACHE_ENTRIES)),
            listing_symbols: RefCell::new(None),
            origin: "user".to_owned(),
        })
    }

    // ------------------------------------------------------------- accessors --

    /// Provenance stamped on journal records (`user`, `cli`, `gui`, `mcp`, `ai`).
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Set the provenance used by later commands.
    pub fn set_origin(&mut self, origin: impl Into<String>) {
        self.origin = origin.into();
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn project_mut(&mut self) -> &mut Project {
        &mut self.project
    }

    pub fn path(&self) -> &Path {
        self.project.path()
    }

    pub fn image(&self) -> &Image {
        &self.image
    }

    /// Container format the project was imported from.
    pub fn format(&self) -> Format {
        self.format
    }

    /// Instruction set of the imported image.
    pub fn arch(&self) -> Arch {
        self.arch
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn entry_point(&self) -> Address {
        self.image.entry_point
    }

    pub fn image_len(&self) -> u64 {
        self.image.file_size
    }

    /// SHA-256 (hex) of the image bytes the project was imported from. `None`
    /// when the project carries no recorded hash, so the caller cannot tell
    /// whether a source file still matches it.
    pub fn source_sha256(&self) -> Option<String> {
        self.project.meta_string("sha256").ok().flatten()
    }

    pub fn segment_containing(&self, addr: Address) -> Option<&Segment> {
        self.segments.iter().find(|segment| segment.contains(addr))
    }

    // ------------------------------------------------------------ read paths --

    /// Copy up to `out.len()` image bytes starting at virtual address `addr`;
    /// returns the number of bytes copied. Reads stop at segment boundaries and
    /// never run into file bytes that are not mapped at `addr`.
    pub fn read_at(&self, addr: Address, out: &mut [u8]) -> Result<usize> {
        let mut filled = 0usize;
        while filled < out.len() {
            let cursor = addr.get().saturating_add(filled as u64);
            let Some(segment) = self
                .segments
                .iter()
                .find(|segment| segment.contains(Address::new(cursor)))
                .cloned()
            else {
                break;
            };
            let delta = cursor - segment.range.start.get();
            if delta >= segment.file_size {
                break;
            }
            let remaining_in_file = segment.file_size - delta;
            let remaining_in_segment = segment.range.end.get() - cursor;
            let want = (out.len() - filled) as u64;
            let take = want.min(remaining_in_file).min(remaining_in_segment) as usize;
            if take == 0 {
                break;
            }
            let file_offset = segment.file_offset + delta;
            let Session {
                project,
                image_cache,
                ..
            } = self;
            let read = image_cache.borrow_mut().read_file_at(
                project,
                file_offset,
                &mut out[filled..filled + take],
            )?;
            filled += read;
            if read < take {
                break;
            }
        }
        Ok(filled)
    }

    pub fn read_bytes(&self, addr: Address, len: usize) -> Result<Vec<u8>> {
        let mut buffer = vec![0u8; len];
        let read = self.read_at(addr, &mut buffer)?;
        buffer.truncate(read);
        Ok(buffer)
    }

    /// Decode the instruction at `addr` (cached).
    pub fn insn_at(&self, addr: Address) -> Result<Option<Insn>> {
        // AArch64 has no iced instruction; callers that need one instruction of any
        // architecture use [`Self::decoded_at`].
        if self.arch == Arch::Aarch64 {
            return Ok(None);
        }
        if let Some(insn) = self.decoders.borrow_mut().get(addr) {
            return Ok(Some(insn));
        }
        let mut raw = [0u8; 15];
        let read = self.read_at(addr, &mut raw)?;
        if read == 0 {
            return Ok(None);
        }
        let Some(insn) = decode(&raw[..read], addr, self.mode) else {
            return Ok(None);
        };
        self.decoders.borrow_mut().insert(insn);
        Ok(Some(insn))
    }

    /// Decode one instruction through the backend-neutral model (x86: iced adapter,
    /// AArch64: yaxpeax-arm).
    pub fn decoded_at(&self, addr: Address) -> Result<Option<recraft_decode::DecodedInsn>> {
        if self.arch == Arch::Aarch64 {
            let mut raw = [0u8; 4];
            let read = self.read_at(addr, &mut raw)?;
            if read < raw.len() {
                return Ok(None);
            }
            return Ok(recraft_decode::decode_aarch64(&raw, addr));
        }
        if matches!(self.arch, Arch::X86 | Arch::X64) && x86_kuna_enabled() {
            return self.decoded_x86_with_kuna_at(addr);
        }
        Ok(self.insn_at(addr)?.map(|insn| insn.neutral()))
    }

    /// AArch64 disassembly: the neutral decoder fills the same [`DisasmLine`] shape, so the
    /// CLI/MCP/UI listing code does not need an architecture branch of its own.
    fn disasm_aarch64(&mut self, start: Address, count: usize) -> Result<Vec<DisasmLine>> {
        let mut lines = Vec::with_capacity(count.min(4096));
        let mut addr = start;
        for _ in 0..count {
            let Some(segment) = self.segment_containing(addr).cloned() else {
                break;
            };
            // See `disasm`: an undefined byte ends the sweep.
            let flags = self.flags_at(addr)?;
            if flags.kind == CodeData::Undefined {
                break;
            }
            let Some(decoded) = self.decoded_at(addr)? else {
                break;
            };
            let mut raw = [0u8; 15];
            let read = self.read_at(addr, &mut raw)?;
            if read == 0 {
                break;
            }
            let mut operands = decoded.operand_text();
            if let Some(target) = decoded.branch_target
                && let Some(target_name) = self.name_at(target)?
            {
                operands.push_str("  ; ");
                operands.push_str(&target_name);
            }
            let name = self.name_at(addr)?;
            let comment = self.comment_at(addr, CommentKind::Regular)?;
            lines.push(DisasmLine {
                addr,
                len: decoded.len,
                raw,
                mnemonic: decoded.mnemonic,
                operands,
                name,
                comment,
                literal: None,
                segment: segment.name,
                xrefs: Vec::new(),
                flags,
            });
            addr = Address::new(addr.get() + u64::from(decoded.len));
        }
        if count > 1 {
            listing::attach_xref_comments(self, &mut lines)?;
        }
        Ok(lines)
    }

    /// x86-64 listing rows through the experimental Kuna backend.
    ///
    /// Opt-in via `RECRAFT_X86_BACKEND=kuna`; the default iced path is untouched.
    fn disasm_x86_kuna(&mut self, start: Address, count: usize) -> Result<Vec<DisasmLine>> {
        let mut lines = Vec::with_capacity(count.min(4096));
        let mut addr = start;
        for _ in 0..count {
            let Some(segment) = self.segment_containing(addr).cloned() else {
                break;
            };
            let flags = self.flags_at(addr)?;
            if flags.kind == CodeData::Undefined {
                break;
            }
            let mut raw = [0u8; 15];
            let read = self.read_at(addr, &mut raw)?;
            if read == 0 {
                break;
            }
            let Some(insn) =
                recraft_decode::x86_kuna::decode_x86_full(&raw[..read], addr, self.mode)
            else {
                break;
            };
            let decoded = insn.decoded;
            let mut operands = insn.display_body;
            if let Some(target) = decoded.branch_target
                && let Some(target_name) = self.name_at(target)?
            {
                operands.push_str("  ; ");
                operands.push_str(&target_name);
            }
            let name = self.name_at(addr)?;
            let comment = self.comment_at(addr, CommentKind::Regular)?;
            lines.push(DisasmLine {
                addr,
                len: decoded.len,
                raw,
                mnemonic: insn.display_mnemonic,
                operands,
                name,
                comment,
                literal: None,
                segment: segment.name,
                xrefs: Vec::new(),
                flags,
            });
            addr = Address::new(addr.get() + u64::from(decoded.len));
        }
        if count > 1 {
            listing::attach_xref_comments(self, &mut lines)?;
        }
        Ok(lines)
    }

    pub fn flags_at(&mut self, addr: Address) -> Result<Flags> {
        let Session { project, flags, .. } = self;
        flags.get(project.conn(), addr)
    }

    pub fn snapshot_flags(&mut self, range: AddressRange) -> Result<Vec<Flags>> {
        let Session { project, flags, .. } = self;
        flags.snapshot(project.conn(), range)
    }

    pub fn name_at(&self, addr: Address) -> Result<Option<String>> {
        self.project
            .conn()
            .query_row(
                "SELECT text FROM name WHERE addr = ?1",
                [addr.get() as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// All recorded names, ordered by address (IDA "Names" window).
    pub fn names(&self) -> Result<Vec<(Address, String)>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT addr, text FROM name ORDER BY addr")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(command::db_err)?;
        let mut names = Vec::new();
        for row in rows {
            let (addr, text) = row.map_err(command::db_err)?;
            names.push((Address::new(addr as u64), text));
        }
        Ok(names)
    }

    /// User-set prototype (C declaration) at `addr`, if any.
    pub fn prototype_at(&self, addr: Address) -> Result<Option<String>> {
        self.project
            .conn()
            .query_row(
                "SELECT text FROM prototype WHERE addr = ?1",
                [addr.get() as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// User-defined struct layout by name.
    pub fn struct_def(&self, name: &str) -> Result<Option<StructDef>> {
        let header: Option<i64> = self
            .project
            .conn()
            .query_row(
                "SELECT size FROM user_struct WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)?;
        let Some(size) = header else {
            return Ok(None);
        };
        let mut statement = self
            .project
            .conn()
            .prepare(
                "SELECT off, name, kind FROM user_struct_field
                 WHERE struct_name = ?1 ORDER BY off",
            )
            .map_err(command::db_err)?;
        let rows = statement
            .query_map([name], |row| {
                Ok(StructField {
                    offset: row.get::<_, i64>(0)? as u64,
                    name: row.get(1)?,
                    kind: row.get(2)?,
                })
            })
            .map_err(command::db_err)?;
        let fields: Vec<StructField> = rows
            .map(|row| row.map_err(command::db_err))
            .collect::<Result<_>>()?;
        Ok(Some(StructDef {
            name: name.to_owned(),
            size: size as u64,
            fields,
        }))
    }

    /// All user-defined struct layouts, ordered by name.
    pub fn structs(&self) -> Result<Vec<StructDef>> {
        let mut statement = self
            .project
            .conn()
            .prepare("SELECT name FROM user_struct ORDER BY name")
            .map_err(command::db_err)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(command::db_err)?;
        let names: Vec<String> = rows
            .map(|row| row.map_err(command::db_err))
            .collect::<Result<_>>()?;
        let mut defs = Vec::with_capacity(names.len());
        for name in names {
            if let Some(def) = self.struct_def(&name)? {
                defs.push(def);
            }
        }
        Ok(defs)
    }

    /// Struct layout bound to a function argument slot (`0` = first argument).
    pub fn arg_type(&self, func: Address, slot: u8) -> Result<Option<String>> {
        self.project
            .conn()
            .query_row(
                "SELECT struct_name FROM func_arg_type WHERE func_addr = ?1 AND slot = ?2",
                params![func.get() as i64, slot as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// Convenience: the struct layout bound to an argument slot, if any.
    pub fn struct_for_arg(&self, func: Address, slot: u8) -> Result<Option<StructDef>> {
        match self.arg_type(func, slot)? {
            Some(name) => self.struct_def(&name),
            None => Ok(None),
        }
    }

    pub fn comment_at(&self, addr: Address, kind: CommentKind) -> Result<Option<String>> {
        self.project
            .conn()
            .query_row(
                "SELECT text FROM comment WHERE addr = ?1 AND kind = ?2",
                params![addr.get() as i64, kind.as_i64()],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// Comments of one slot whose address falls inside `range`, ordered by address.
    ///
    /// The Decompile view reads every indented comment of the function it renders in one
    /// query: the largest listings have thousands of rows, and one `comment_at` per row
    /// would turn opening the pane into thousands of round trips.
    pub fn comments_in(
        &self,
        range: AddressRange,
        kind: CommentKind,
    ) -> Result<Vec<(Address, String)>> {
        let mut statement = self
            .project
            .conn()
            .prepare(
                "SELECT addr, text FROM comment
                 WHERE kind = ?1 AND addr >= ?2 AND addr < ?3
                 ORDER BY addr",
            )
            .map_err(command::db_err)?;
        let rows = statement
            .query_map(
                params![
                    kind.as_i64(),
                    range.start.get() as i64,
                    range.end.get() as i64
                ],
                |row| {
                    let addr: i64 = row.get(0)?;
                    let text: String = row.get(1)?;
                    Ok((Address::new(addr as u64), text))
                },
            )
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// End address of the function defined at `start`, if any.
    pub fn func_at(&self, start: Address) -> Result<Option<Address>> {
        let end: Option<i64> = self
            .project
            .conn()
            .query_row(
                "SELECT end FROM func WHERE start = ?1",
                [start.get() as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)?;
        Ok(end.map(|value| Address::new(value as u64)))
    }

    /// All defined functions, ordered by start address.
    pub fn functions(&self) -> Result<Vec<FunctionInfo>> {
        let mut statement = self
            .project
            .conn()
            .prepare("SELECT start, end FROM func ORDER BY start")
            .map_err(command::db_err)?;
        let rows = statement
            .query_map([], |row| {
                let start: i64 = row.get(0)?;
                let end: i64 = row.get(1)?;
                Ok(FunctionInfo {
                    start: Address::new(start as u64),
                    end: Address::new(end as u64),
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// All defined functions with their names, in one query.
    ///
    /// Listing functions used to issue one `name_at` query per row (500 rows → 500 round
    /// trips); a LEFT JOIN does the same work once.
    pub fn functions_named(&self) -> Result<Vec<(FunctionInfo, Option<String>)>> {
        let mut statement = self
            .project
            .conn()
            .prepare(
                "SELECT f.start, f.end, n.text FROM func f
                 LEFT JOIN name n ON n.addr = f.start
                 ORDER BY f.start",
            )
            .map_err(command::db_err)?;
        let rows = statement
            .query_map([], |row| {
                let start: i64 = row.get(0)?;
                let end: i64 = row.get(1)?;
                Ok((
                    FunctionInfo {
                        start: Address::new(start as u64),
                        end: Address::new(end as u64),
                    },
                    row.get(2)?,
                ))
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Resolve a symbol name to its address (first match).
    pub fn addr_of_name(&self, name: &str) -> Result<Option<Address>> {
        let addr: Option<i64> = self
            .project
            .conn()
            .query_row(
                "SELECT addr FROM name WHERE text = ?1 ORDER BY addr LIMIT 1",
                [name],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)?;
        Ok(addr.map(|value| Address::new(value as u64)))
    }

    /// Replace auto functions intersecting `range` (incremental re-analysis, §6.4).
    pub fn replace_auto_functions_in_range(
        &mut self,
        range: AddressRange,
        functions: &[(Address, Address)],
    ) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute(
            "DELETE FROM func WHERE (flags & ?1) != 0 AND start < ?3 AND \"end\" > ?2",
            params![
                FUNC_FLAG_AUTO,
                range.start.get() as i64,
                range.end.get() as i64
            ],
        )
        .map_err(command::db_err)?;
        for (start, end) in functions {
            if end <= start {
                continue;
            }
            tx.execute(
                "INSERT INTO func(start, end, flags, cc) VALUES (?1, ?2, ?3, 0)
                 ON CONFLICT(start) DO NOTHING",
                params![start.get() as i64, end.get() as i64, FUNC_FLAG_AUTO],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        // New function boundaries mean the rendered pseudocode no longer matches.
        self.clear_pseudocode_cache()?;
        Ok(())
    }

    /// Replace auto xrefs originating in `range` (incremental re-analysis, §6.4).
    pub fn replace_auto_xrefs_in_range(
        &mut self,
        range: AddressRange,
        xrefs: &[(Address, Address, i64)],
    ) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute(
            "DELETE FROM xref WHERE from_addr >= ?1 AND from_addr < ?2",
            params![range.start.get() as i64, range.end.get() as i64],
        )
        .map_err(command::db_err)?;
        for (from, to, kind) in xrefs {
            tx.execute(
                "INSERT OR IGNORE INTO xref(from_addr, to_addr, type) VALUES (?1, ?2, ?3)",
                params![from.get() as i64, to.get() as i64, *kind],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// Replace auto names in `range` (incremental re-analysis, §6.4).
    pub fn replace_auto_names_in_range(
        &mut self,
        range: AddressRange,
        names: &[(Address, String)],
    ) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute(
            "DELETE FROM name WHERE kind = ?1 AND addr >= ?2 AND addr < ?3",
            params![
                NAME_KIND_AUTO,
                range.start.get() as i64,
                range.end.get() as i64
            ],
        )
        .map_err(command::db_err)?;
        for (addr, text) in names {
            tx.execute(
                "INSERT OR IGNORE INTO name(addr, text, kind, flags) VALUES (?1, ?2, ?3, 0)",
                params![addr.get() as i64, text, NAME_KIND_AUTO],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// Replace API tags in `range` (incremental re-analysis, §6.4).
    pub fn replace_auto_api_tags_in_range(
        &mut self,
        range: AddressRange,
        tags: &[(Address, String, String)],
    ) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute(
            "DELETE FROM api_tag WHERE addr >= ?1 AND addr < ?2",
            params![range.start.get() as i64, range.end.get() as i64],
        )
        .map_err(command::db_err)?;
        for (addr, rule_id, category) in tags {
            tx.execute(
                "INSERT OR IGNORE INTO api_tag(addr, rule_id, category) VALUES (?1, ?2, ?3)",
                params![addr.get() as i64, rule_id, category],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// Replace functions produced by automatic analysis, keeping user-defined ones.
    ///
    /// Analysis results are derived data (see DESIGN §2.3): they are not journaled and
    /// can be recomputed at any time. User `DefineFunc` commands write `flags = 0` and
    /// therefore survive a re-analysis.
    pub fn replace_auto_functions(&mut self, functions: &[(Address, Address)]) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute("DELETE FROM func WHERE (flags & ?1) != 0", [FUNC_FLAG_AUTO])
            .map_err(command::db_err)?;
        for (start, end) in functions {
            if end <= start {
                continue;
            }
            tx.execute(
                "INSERT INTO func(start, end, flags, cc) VALUES (?1, ?2, ?3, 0)
                 ON CONFLICT(start) DO NOTHING",
                params![start.get() as i64, end.get() as i64, FUNC_FLAG_AUTO as i64],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// Replace all derived xrefs (analysis output). User data is untouched.
    pub fn replace_auto_xrefs(&mut self, xrefs: &[(Address, Address, i64)]) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute("DELETE FROM xref", [])
            .map_err(command::db_err)?;
        for (from, to, kind) in xrefs {
            tx.execute(
                "INSERT OR IGNORE INTO xref(from_addr, to_addr, type) VALUES (?1, ?2, ?3)",
                params![from.get() as i64, to.get() as i64, *kind],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// Replace analysis-produced names (`sub_...`). Loader and user names win.
    pub fn replace_auto_names(&mut self, names: &[(Address, String)]) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute("DELETE FROM name WHERE kind = ?1", [NAME_KIND_AUTO])
            .map_err(command::db_err)?;
        for (addr, text) in names {
            tx.execute(
                "INSERT OR IGNORE INTO name(addr, text, kind, flags) VALUES (?1, ?2, ?3, 0)",
                params![addr.get() as i64, text, NAME_KIND_AUTO],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// Replace API tags produced by analysis.
    pub fn replace_auto_api_tags(&mut self, tags: &[(Address, String, String)]) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute("DELETE FROM api_tag", [])
            .map_err(command::db_err)?;
        for (addr, rule_id, category) in tags {
            tx.execute(
                "INSERT OR IGNORE INTO api_tag(addr, rule_id, category) VALUES (?1, ?2, ?3)",
                params![addr.get() as i64, rule_id, category],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// API tags attached to one address (call sites referencing an import).
    pub fn api_tags_at(&self, addr: Address) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT rule_id, category FROM api_tag WHERE addr = ?1")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([addr.get() as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// All analysis API tags: `(call site, rule id, category)`.
    pub fn all_api_tags(&self) -> Result<Vec<(Address, String, String)>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT addr, rule_id, category FROM api_tag ORDER BY addr")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    Address::new(row.get::<_, i64>(0)? as u64),
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Search mapped readable segments for a byte pattern (chunked to bound memory).
    pub fn search_bytes(&mut self, needle: &[u8], limit: usize) -> Result<Vec<Address>> {
        if needle.is_empty() {
            return Err(Error::internal("empty search pattern"));
        }
        let limit = limit.max(1);
        let segments = self.segments().to_vec();
        let mut hits = Vec::new();
        'segments: for segment in segments {
            if !segment.perm.is_readable() {
                continue;
            }
            let start = segment.range.start.get();
            let size = segment.range.len();
            let chunk_size = 1usize << 20;
            let overlap = needle.len().saturating_sub(1);
            let mut offset = 0u64;
            while offset < size {
                let len = (size - offset).min(chunk_size as u64) as usize;
                let chunk = self.read_bytes(Address::new(start + offset), len)?;
                for index in 0..=chunk.len().saturating_sub(needle.len()) {
                    if chunk[index..index + needle.len()] == *needle {
                        hits.push(Address::new(start + offset + index as u64));
                        if hits.len() >= limit {
                            break 'segments;
                        }
                    }
                }
                if offset + len as u64 >= size {
                    break;
                }
                offset += (len - overlap) as u64;
            }
        }
        Ok(hits)
    }

    /// Number of analysis-produced names currently stored.
    pub fn auto_name_count(&self) -> Result<u64> {
        let count: i64 = self
            .project
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM name WHERE kind = ?1",
                [NAME_KIND_AUTO],
                |row| row.get(0),
            )
            .map_err(command::db_err)?;
        Ok(count as u64)
    }

    /// Replace the extracted strings (analysis output).
    ///
    /// Rows the user created carry [`STRING_KIND_USER`] and are kept: the rewrite only
    /// touches derived rows, and an extracted candidate at a user address does not
    /// overwrite the user's item.
    pub fn replace_auto_strings(&mut self, strings: &[(Address, u32, i64, i64)]) -> Result<()> {
        let tx = self
            .project
            .conn_mut()
            .transaction()
            .map_err(command::db_err)?;
        tx.execute(
            "DELETE FROM string WHERE (kind & ?1) = 0",
            [STRING_KIND_USER],
        )
        .map_err(command::db_err)?;
        for (addr, len, enc, kind) in strings {
            tx.execute(
                "INSERT INTO string(addr, len, enc, kind) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(addr) DO UPDATE SET len = excluded.len, enc = excluded.enc,
                                                kind = excluded.kind
                 WHERE (string.kind & ?5) = 0",
                params![
                    addr.get() as i64,
                    *len as i64,
                    *enc,
                    *kind,
                    STRING_KIND_USER
                ],
            )
            .map_err(command::db_err)?;
        }
        tx.commit().map_err(command::db_err)?;
        Ok(())
    }

    /// All stored strings, ordered by address, minus the rows the user deleted.
    pub fn strings(&self) -> Result<Vec<StringEntry>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT addr, len, enc, kind FROM string AS s
                 WHERE NOT EXISTS (SELECT 1 FROM string_override AS o
                                   WHERE o.addr = s.addr AND o.hidden != 0)
                 ORDER BY addr",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(StringEntry {
                    addr: Address::new(row.get::<_, i64>(0)? as u64),
                    len: row.get::<_, i64>(1)? as u32,
                    enc: row.get(2)?,
                    kind: row.get(3)?,
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Length and encoding of the stored string that starts at `addr`, if any.
    pub fn string_meta_at(&self, addr: Address) -> Result<Option<(u32, i64)>> {
        self.project
            .conn()
            .query_row(
                "SELECT len, enc FROM string WHERE addr = ?1",
                [addr.get() as i64],
                |row| Ok((row.get::<_, i64>(0)? as u32, row.get(1)?)),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// Stored string text at `addr`, decoded from its encoding (1 = ASCII, 2 = UTF-16LE).
    ///
    /// Returns `None` when the address is not the start of a stored string.
    pub fn string_at(&self, addr: Address) -> Result<Option<String>> {
        SessionView::string_at(self, addr)
    }

    /// All user edits of the string list, ordered by address.
    pub fn string_overrides(&self) -> Result<Vec<(Address, StringOverride)>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT addr, text, hidden FROM string_override ORDER BY addr")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    Address::new(row.get::<_, i64>(0)? as u64),
                    StringOverride {
                        text: row.get(1)?,
                        hidden: row.get::<_, i64>(2)? != 0,
                    },
                ))
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// The user edit on the string at `addr`, if the user changed or deleted it.
    pub fn string_override_at(&self, addr: Address) -> Result<Option<StringOverride>> {
        self.project
            .conn()
            .query_row(
                "SELECT text, hidden FROM string_override WHERE addr = ?1",
                [addr.get() as i64],
                |row| {
                    Ok(StringOverride {
                        text: row.get(0)?,
                        hidden: row.get::<_, i64>(1)? != 0,
                    })
                },
            )
            .optional()
            .map_err(command::db_err)
    }

    /// IDA's `A` / "Convert to string literal" for the ASCII, NUL-terminated C
    /// style ReCraft supports.
    ///
    /// Without `last_selected`, the text is the maximal run of IDA's default
    /// [`StrlitChars`](https://docs.hex-rays.com/ida-actions/makestrlit) from
    /// `first`, and must end in a NUL. With `last_selected`, the selected rows
    /// are an explicit byte extent: the final selected byte may be that NUL, or
    /// the following byte must be it.
    ///
    /// New items require every body and terminator byte to be [`CodeData::Undefined`]
    /// (the state `U` leaves). An existing string at `first` is restored when
    /// hidden, or reported as already present; any other overlap with a stored
    /// string — including strings hidden only by a `U` override — is refused.
    /// Successful writes and the byte classification share one undo batch.
    pub fn make_string_item(
        &mut self,
        first: Address,
        last_selected: Option<Address>,
        hints: ListingHints<'_>,
    ) -> Result<MakeStringOutcome> {
        const STRING_ENC_ASCII: i64 = 1;
        const MAX_TEXT_BYTES: usize = 4096;

        // An existing item at its exact start is restored rather than scanned.
        // This also covers a string hidden by E6's pane command without U.
        if last_selected.is_none() {
            if let Some((len, enc)) = self.string_meta_at(first)? {
                let hidden = self
                    .string_override_at(first)?
                    .is_some_and(|edit| edit.hidden);
                if !hidden {
                    return Ok(MakeStringOutcome::AlreadyPresent { addr: first });
                }
                let item_len = u64::from(len).saturating_add(listing::string_terminator_len(enc));
                let item =
                    AddressRange::new(first, Address::new(first.get().saturating_add(item_len)));
                let text = self.string_override_at(first)?.and_then(|edit| edit.text);
                let commands = [
                    Command::SetString {
                        addr: first,
                        text,
                        hidden: false,
                    },
                    Command::SetCodeData {
                        range: item,
                        kind: CodeData::Data,
                    },
                ];
                self.execute_batch(&commands)?;
                return Ok(MakeStringOutcome::Restored { addr: first });
            }
            if let Some(start) = self.stored_string_covering(first)? {
                return Ok(MakeStringOutcome::OverlapsString { addr: start });
            }
        }

        let (text_len, target_end) = match last_selected {
            Some(last) => {
                if last < first {
                    return Err(Error::invalid_argument(
                        "string selection must be in address order",
                    ));
                }
                let selected_end = self.next_listing_row(last, hints)?.ok_or_else(|| {
                    Error::invalid_argument(format!("no listing item starts at {:#x}", last.get()))
                })?;
                if selected_end <= first {
                    return Err(Error::invalid_argument(
                        "string selection must contain at least one byte",
                    ));
                }
                let selected_len = selected_end.get() - first.get();
                if selected_len > MAX_TEXT_BYTES as u64 + 1 {
                    return Ok(MakeStringOutcome::NoTerminatedText { addr: first });
                }
                let mut bytes = vec![0u8; selected_len as usize];
                let read = self.read_at(first, &mut bytes)?;
                bytes.truncate(read);
                if bytes.is_empty() {
                    return Ok(MakeStringOutcome::NoTerminatedText { addr: first });
                }
                let (body_len, terminator_at) = if bytes.last() == Some(&0) {
                    (bytes.len() - 1, None)
                } else {
                    let mut one = [0u8; 1];
                    let read = self.read_at(selected_end, &mut one)?;
                    if read != 1 || one[0] != 0 {
                        return Ok(MakeStringOutcome::NoTerminatedText { addr: first });
                    }
                    (bytes.len(), Some(selected_end))
                };
                let body = &bytes[..body_len];
                if body.is_empty()
                    || body_len > MAX_TEXT_BYTES
                    || !body.iter().all(|byte| is_string_text_byte(*byte))
                {
                    return Ok(MakeStringOutcome::NoTerminatedText { addr: first });
                }
                let target_end = terminator_at
                    .map(|addr| Address::new(addr.get().saturating_add(1)))
                    .unwrap_or(selected_end);
                (body_len, target_end)
            }
            None => {
                if !self.flags_at(first)?.is_undefined() {
                    return Ok(MakeStringOutcome::NotUndefined { addr: first });
                }
                let mut bytes = vec![0u8; MAX_TEXT_BYTES + 1];
                let read = self.read_at(first, &mut bytes)?;
                bytes.truncate(read);
                let text_len = bytes
                    .iter()
                    .take_while(|byte| is_string_text_byte(**byte))
                    .count();
                if text_len == 0 || text_len > MAX_TEXT_BYTES || bytes.get(text_len) != Some(&0) {
                    return Ok(MakeStringOutcome::NoTerminatedText { addr: first });
                }
                let target_end = Address::new(
                    first
                        .get()
                        .saturating_add(text_len as u64)
                        .saturating_add(1),
                );
                (text_len, target_end)
            }
        };

        let target = AddressRange::new(first, target_end);
        if let Some(start) = self.stored_string_overlapping(target)? {
            return Ok(MakeStringOutcome::OverlapsString { addr: start });
        }
        let mut addr = first;
        while addr < target_end {
            if !self.flags_at(addr)?.is_undefined() {
                return Ok(MakeStringOutcome::NotUndefined { addr });
            }
            addr = Address::new(addr.get() + 1);
        }

        let len =
            u32::try_from(text_len).map_err(|_| Error::internal("string literal is too long"))?;
        let commands = [
            Command::DefineString {
                addr: first,
                len,
                enc: STRING_ENC_ASCII,
            },
            Command::SetCodeData {
                range: target,
                kind: CodeData::Data,
            },
        ];
        self.execute_batch(&commands)?;
        Ok(MakeStringOutcome::Created { addr: first, len })
    }

    /// Start of the stored string (visible or hidden) covering `addr`.
    fn stored_string_covering(&self, addr: Address) -> Result<Option<Address>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT addr, len, enc FROM string ORDER BY addr")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    Address::new(row.get::<_, i64>(0)? as u64),
                    row.get::<_, i64>(1)? as u32,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(command::db_err)?;
        for row in rows {
            let (start, len, enc) = row.map_err(command::db_err)?;
            let end = Address::new(
                start
                    .get()
                    .saturating_add(u64::from(len))
                    .saturating_add(listing::string_terminator_len(enc)),
            );
            if start <= addr && addr < end {
                return Ok(Some(start));
            }
        }
        Ok(None)
    }

    fn stored_string_overlapping(&self, range: AddressRange) -> Result<Option<Address>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT addr, len, enc FROM string ORDER BY addr")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    Address::new(row.get::<_, i64>(0)? as u64),
                    row.get::<_, i64>(1)? as u32,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(command::db_err)?;
        for row in rows {
            let (start, len, enc) = row.map_err(command::db_err)?;
            let end = Address::new(
                start
                    .get()
                    .saturating_add(u64::from(len))
                    .saturating_add(listing::string_terminator_len(enc)),
            );
            if start < range.end && end > range.start {
                return Ok(Some(start));
            }
        }
        Ok(None)
    }

    /// The user's name for the stack variable at `offset` in `func`, if any.
    pub fn var_name(&self, func: Address, offset: i64) -> Result<Option<String>> {
        self.project
            .conn()
            .query_row(
                "SELECT v.name FROM var AS v JOIN func AS f ON f.id = v.func_id
                 WHERE f.start = ?1 AND v.stack_off = ?2",
                params![func.get() as i64, offset],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// Every user-named stack variable of `func`, keyed by stack offset.
    pub fn var_names(&self, func: Address) -> Result<BTreeMap<i64, String>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT v.stack_off, v.name FROM var AS v JOIN func AS f ON f.id = v.func_id
                 WHERE f.start = ?1 ORDER BY v.stack_off",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([func.get() as i64], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(command::db_err)?;
        let mut names = BTreeMap::new();
        for row in rows {
            let (offset, name) = row.map_err(command::db_err)?;
            names.insert(offset, name);
        }
        Ok(names)
    }

    /// The user's name for the recovered local originally printed as `original`
    /// (`v1`, `arg1`, …) in `func`, if any.
    pub fn local_var_name(&self, func: Address, original: &str) -> Result<Option<String>> {
        self.project
            .conn()
            .query_row(
                "SELECT l.name FROM local_var AS l JOIN func AS f ON f.id = l.func_id
                 WHERE f.start = ?1 AND l.original = ?2",
                params![func.get() as i64, original],
                |row| row.get(0),
            )
            .optional()
            .map_err(command::db_err)
    }

    /// Every recovered-local alias of `func`, keyed by the generated name (`v1`, `arg1`).
    pub fn local_var_names(&self, func: Address) -> Result<BTreeMap<String, String>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT l.original, l.name FROM local_var AS l JOIN func AS f ON f.id = l.func_id
                 WHERE f.start = ?1 ORDER BY l.original",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([func.get() as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(command::db_err)?;
        let mut names = BTreeMap::new();
        for row in rows {
            let (original, name) = row.map_err(command::db_err)?;
            names.insert(original, name);
        }
        Ok(names)
    }

    /// Cross-references pointing *to* `addr`.
    pub fn xrefs_to(&self, addr: Address) -> Result<Vec<XrefEntry>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT from_addr, to_addr, type FROM xref WHERE to_addr = ?1 ORDER BY from_addr",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([addr.get() as i64], |row| {
                Ok(XrefEntry {
                    from: Address::new(row.get::<_, i64>(0)? as u64),
                    to: Address::new(row.get::<_, i64>(1)? as u64),
                    kind: row.get(2)?,
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Cross-references pointing *into* `[start, end)`.
    ///
    /// One indexed range scan feeds a whole listing window's `; CODE XREF:` comments.
    pub fn xrefs_to_range(&self, start: Address, end: Address) -> Result<Vec<XrefEntry>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT from_addr, to_addr, type FROM xref
                 WHERE to_addr >= ?1 AND to_addr < ?2
                 ORDER BY to_addr, from_addr",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map(params![start.get() as i64, end.get() as i64], |row| {
                Ok(XrefEntry {
                    from: Address::new(row.get::<_, i64>(0)? as u64),
                    to: Address::new(row.get::<_, i64>(1)? as u64),
                    kind: row.get(2)?,
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Distinct data-reference targets, in address order.
    ///
    /// The listing asks once per revision which data items an operand can name. Distinct
    /// targets cost far less than every referencing instruction (shell32: 15 k against
    /// 56 k). The raw index scan plus a Rust sort/dedup is measurably cheaper than SQLite's
    /// `DISTINCT`, which has to build a temporary b-tree for the same answer.
    pub fn data_xref_targets(&self) -> Result<Vec<Address>> {
        let mut stmt = self
            .project
            .conn()
            .prepare("SELECT to_addr FROM xref WHERE type = ?1")
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([listing::XREF_DATA], |row| {
                Ok(Address::new(row.get::<_, i64>(0)? as u64))
            })
            .map_err(command::db_err)?;
        let mut targets: Vec<Address> = rows
            .map(|row| row.map_err(command::db_err))
            .collect::<Result<_>>()?;
        targets.sort_unstable();
        targets.dedup();
        Ok(targets)
    }

    /// All persisted cross-references, optionally filtered by kind.
    pub fn all_xrefs(&self, kind: Option<i64>) -> Result<Vec<XrefEntry>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT from_addr, to_addr, type FROM xref
                 WHERE (?1 IS NULL OR type = ?1)
                 ORDER BY from_addr",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map(params![kind], |row| {
                Ok(XrefEntry {
                    from: Address::new(row.get::<_, i64>(0)? as u64),
                    to: Address::new(row.get::<_, i64>(1)? as u64),
                    kind: row.get(2)?,
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Cross-references originating *at* `addr`.
    pub fn xrefs_from(&self, addr: Address) -> Result<Vec<XrefEntry>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT from_addr, to_addr, type FROM xref WHERE from_addr = ?1 ORDER BY to_addr",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map([addr.get() as i64], |row| {
                Ok(XrefEntry {
                    from: Address::new(row.get::<_, i64>(0)? as u64),
                    to: Address::new(row.get::<_, i64>(1)? as u64),
                    kind: row.get(2)?,
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    /// Cross-references originating inside `[start, end)`, optionally filtered by kind.
    ///
    /// A function summary used to scan the whole `xref` table twice per call (206 k rows on a
    /// 33 MB DLL); the range predicate keeps it to one indexed scan of the function's body.
    pub fn xrefs_from_range(
        &self,
        start: Address,
        end: Address,
        kind: Option<i64>,
    ) -> Result<Vec<XrefEntry>> {
        let mut stmt = self
            .project
            .conn()
            .prepare(
                "SELECT from_addr, to_addr, type FROM xref
                 WHERE from_addr >= ?1 AND from_addr < ?2
                   AND (?3 IS NULL OR type = ?3)
                 ORDER BY from_addr",
            )
            .map_err(command::db_err)?;
        let rows = stmt
            .query_map(params![start.get() as i64, end.get() as i64, kind], |row| {
                Ok(XrefEntry {
                    from: Address::new(row.get::<_, i64>(0)? as u64),
                    to: Address::new(row.get::<_, i64>(1)? as u64),
                    kind: row.get(2)?,
                })
            })
            .map_err(command::db_err)?;
        rows.map(|row| row.map_err(command::db_err)).collect()
    }

    // ----------------------------------------------------------- commands ----

    /// Apply a user command, journal it, and invalidate the redo stack.
    pub fn execute(&mut self, cmd: Command) -> Result<Effect> {
        let mut effects = self.execute_batch(&[cmd])?;
        Ok(effects.remove(0))
    }

    /// Fingerprint of everything that changes a function's rendered pseudocode.
    ///
    /// The `pseudocode` table is keyed by it, so renaming a function, editing its prototype,
    /// rebinding an argument type, adding a struct layout or re-analysing the function (which
    /// changes its extent) all invalidate the cached text. `engine` is the decompiler version;
    /// bump [`PSEUDOCODE_CACHE_SALT`] when the emitter itself changes shape.
    pub fn pseudocode_fingerprint(
        &self,
        func: Address,
        level: &str,
        engine: &str,
    ) -> Result<String> {
        let end = self.func_at(func)?.map(|end| end.get()).unwrap_or(0);
        let name = self.name_at(func)?.unwrap_or_default();
        let prototype = self.prototype_at(func)?.unwrap_or_default();
        let mut args = String::new();
        for slot in 0..8u8 {
            if let Some(kind) = self.arg_type(func, slot)? {
                args.push_str(&kind);
                args.push('|');
            }
        }
        let (structs, fields): (i64, i64) = self
            .project
            .conn()
            .query_row(
                "SELECT (SELECT COUNT(*) FROM user_struct),
                        (SELECT COUNT(*) FROM user_struct_field)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(command::db_err)?;
        Ok(format!(
            "{engine}|{level}|v{PSEUDOCODE_CACHE_SALT}|{end:x}|{name}|{prototype}|{args}|{structs}|{fields}"
        ))
    }

    /// Cached pseudocode for `func`, when it was rendered from the same fingerprint.
    pub fn cached_pseudocode(&self, func: Address, fingerprint: &str) -> Result<Option<String>> {
        let row = self
            .project
            .conn()
            .query_row(
                "SELECT text, version FROM pseudocode WHERE func_id = ?1",
                [func.get() as i64],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(command::db_err)?;
        Ok(match row {
            Some((text, version)) if version == fingerprint => String::from_utf8(text).ok(),
            _ => None,
        })
    }

    /// Store a freshly rendered pseudocode document under `fingerprint`.
    pub fn store_pseudocode(&self, func: Address, fingerprint: &str, text: &str) -> Result<()> {
        self.project
            .conn()
            .execute(
                "INSERT INTO pseudocode(func_id, text, span_map, version) VALUES (?1, ?2, X'', ?3)
                 ON CONFLICT(func_id) DO UPDATE SET text = excluded.text, version = excluded.version",
                params![func.get() as i64, text.as_bytes(), fingerprint],
            )
            .map_err(command::db_err)?;
        Ok(())
    }

    /// Drop every rendered-pseudocode entry (called whenever the project changes).
    pub fn clear_pseudocode_cache(&self) -> Result<()> {
        self.project
            .conn()
            .execute("DELETE FROM pseudocode", [])
            .map_err(command::db_err)?;
        // Every mutation drops the listing's symbol table too: names, function starts and
        // the xrefs the comments read all live in this project.
        *self.listing_symbols.borrow_mut() = None;
        Ok(())
    }

    /// Apply one command only when the value it overwrites still equals `expected`.
    ///
    /// `expected` has three states: `None` skips the check, `Some(None)` requires that the
    /// field is currently empty, and `Some(Some(value))` requires an exact match. The
    /// comparison runs inside the same immediate transaction as the write, so two clients
    /// cannot both believe they are changing the old value.
    pub fn execute_guarded(
        &mut self,
        command: Command,
        expected: Option<Option<String>>,
    ) -> Result<Effect> {
        let mut effects = self.execute_batch_guarded(&[command], &[(0, expected)])?;
        Ok(effects.remove(0))
    }

    /// Apply several commands in one transaction: all of them land or none does.
    ///
    /// The journal records share one batch id, so a single [`Session::undo`] reverts the
    /// whole call — that is what makes an AI "rename these 20 functions" flow one undo.
    pub fn execute_batch(&mut self, commands: &[Command]) -> Result<Vec<Effect>> {
        self.execute_batch_guarded(commands, &[])
    }

    /// [`Session::execute_batch`] with optional per-command optimistic guards.
    fn execute_batch_guarded(
        &mut self,
        commands: &[Command],
        guards: &[(usize, Option<Option<String>>)],
    ) -> Result<Vec<Effect>> {
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        // Inverses are computed against the *pre-change* state, so all of them are built
        // before the transaction opens.
        let mut payloads = Vec::with_capacity(commands.len());
        for command in commands {
            let record = JournalRecord {
                command: command.clone(),
                inverse: command.inverse(self)?,
            };
            payloads.push(
                serde_json::to_vec(&record)
                    .map_err(|error| Error::internal(format!("serialize journal: {error}")))?,
            );
        }
        let origin = self.origin.clone();

        {
            let Session {
                project,
                segments,
                flags,
                ..
            } = self;
            let batch = project.next_batch_id()?;
            // `IMMEDIATE` takes the write lock before the guards read: a second process
            // cannot commit between "the old value is X" and "write the new value".
            let tx = project
                .conn_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(command::db_err)?;
            for (index, expected) in guards {
                let Some(expected) = expected else {
                    continue;
                };
                let actual = command::current_value(&tx, &commands[*index])?;
                if actual != *expected {
                    return Err(Error::invalid_argument(format!(
                        "stale write: {} expected previous value {}, found {}; re-read and retry",
                        commands[*index].name(),
                        describe_value(expected),
                        describe_value(&actual),
                    )));
                }
            }
            // A new command invalidates everything that could be redone.
            tx.execute("DELETE FROM journal WHERE undone = 1", [])
                .map_err(command::db_err)?;
            for (command, payload) in commands.iter().zip(&payloads) {
                command::apply(&tx, segments, flags, command)?;
                tx.execute(
                    "INSERT INTO journal(ts, cmd, payload, origin, batch) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![unix_now(), command.name(), payload, origin, Some(batch)],
                )
                .map_err(command::db_err)?;
            }
            tx.commit().map_err(command::db_err)?;
        }

        self.decoders.borrow_mut().clear();
        self.clear_pseudocode_cache()?;
        Ok(commands.iter().map(Command::effect).collect())
    }

    /// Undo the newest applied command (or the newest batch, as a unit).
    pub fn undo(&mut self) -> Result<Option<Effect>> {
        Ok(self.undo_report()?.map(|report| report.effect))
    }

    /// Undo the newest applied command (or batch) and report exactly what was reverted.
    ///
    /// Unlike [`Session::undo`], the caller learns the sequence numbers, command names and
    /// origins that were rolled back: an MCP client must be able to tell its own edits from
    /// a GUI user's.
    pub fn undo_report(&mut self) -> Result<Option<UndoReport>> {
        let Some(entry) = self.project.last_active_entry()? else {
            return Ok(None);
        };
        let entries = match entry.batch {
            Some(batch) => self.project.active_batch(batch)?,
            None => vec![entry],
        };
        self.undo_entries(entries).map(Some)
    }

    /// Undo one specific journal record (only the newest applied one, to keep the stack
    /// coherent), together with the rest of its batch, and report what was reverted.
    pub fn undo_seq(&mut self, seq: i64) -> Result<UndoReport> {
        let Some(newest) = self.project.last_active_entry()? else {
            return Err(Error::unsupported("nothing to undo"));
        };
        if newest.seq != seq {
            return Err(Error::unsupported(format!(
                "cannot undo record #{seq}: #{} was applied later — undo the newer changes first",
                newest.seq
            )));
        }
        let entries = match newest.batch {
            Some(batch) => self.project.active_batch(batch)?,
            None => vec![newest],
        };
        self.undo_entries(entries)
    }

    /// SQLite's `data_version` for this connection.
    ///
    /// It changes whenever *another* connection commits to the same project file (an MCP
    /// server, a second GUI, the background analysis job), which is exactly the signal the
    /// GUI polls to pick up external edits. Writes made through this session do not change
    /// it, so a front end does not refresh itself after its own commands.
    pub fn data_version(&self) -> Result<i64> {
        self.project
            .conn()
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(command::db_err)
    }

    /// Sequence number of the newest journal record (`0` when the journal is empty).
    ///
    /// Front ends echo it back in their write results so a later `undo {seq}` can name the
    /// command it expects to revert.
    pub fn last_journal_seq(&self) -> Result<i64> {
        self.project
            .conn()
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM journal", [], |row| {
                row.get(0)
            })
            .map_err(command::db_err)
    }

    /// What [`Session::undo`] would revert right now, without changing anything.
    pub fn undo_preview(&self) -> Result<Option<Vec<UndoRecord>>> {
        let Some(entry) = self.project.last_active_entry()? else {
            return Ok(None);
        };
        let entries = match entry.batch {
            Some(batch) => self.project.active_batch(batch)?,
            None => vec![entry],
        };
        Ok(Some(entries.iter().map(UndoRecord::from_entry).collect()))
    }

    fn undo_entries(&mut self, entries: Vec<JournalEntry>) -> Result<UndoReport> {
        // `entries` is newest-first; each inverse is applied in that order and flipped in
        // the same transaction, so a crash cannot leave the journal lying about the state.
        let mut records = Vec::with_capacity(entries.len());
        let mut dirty = Vec::new();
        for entry in &entries {
            let record: JournalRecord = serde_json::from_slice(&entry.payload)
                .map_err(|error| Error::internal(format!("corrupt journal: {error}")))?;
            dirty.extend(record.inverse.effect().dirty);
            records.push(UndoRecord::from_entry(entry));
        }

        {
            let Session {
                project,
                segments,
                flags,
                ..
            } = self;
            let tx = project.conn_mut().transaction().map_err(command::db_err)?;
            for entry in &entries {
                let record: JournalRecord = serde_json::from_slice(&entry.payload)
                    .map_err(|error| Error::internal(format!("corrupt journal: {error}")))?;
                tx.execute("UPDATE journal SET undone = 1 WHERE seq = ?1", [entry.seq])
                    .map_err(command::db_err)?;
                command::apply(&tx, segments, flags, &record.inverse)?;
            }
            tx.commit().map_err(command::db_err)?;
        }

        self.decoders.borrow_mut().clear();
        self.clear_pseudocode_cache()?;
        Ok(UndoReport {
            records,
            effect: Effect { dirty },
        })
    }

    /// Redo the oldest undone command, or its whole batch in original order.
    pub fn redo(&mut self) -> Result<Option<Effect>> {
        let first = {
            let Session { project, .. } = self;
            command::first_undone_record(project.conn())?
        };
        let Some((first_seq, batch, first_payload)) = first else {
            return Ok(None);
        };
        let entries = match batch {
            Some(batch) => {
                let Session { project, .. } = self;
                command::undone_batch_records(project.conn(), batch)?
            }
            None => vec![(first_seq, first_payload)],
        };
        let records = entries
            .iter()
            .map(|(_, payload)| {
                serde_json::from_slice::<JournalRecord>(payload)
                    .map_err(|error| Error::internal(format!("corrupt journal: {error}")))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut effect = Effect { dirty: Vec::new() };
        for record in &records {
            effect.dirty.extend(record.command.effect().dirty);
        }

        {
            let Session {
                project,
                segments,
                flags,
                ..
            } = self;
            let tx = project.conn_mut().transaction().map_err(command::db_err)?;
            for ((seq, _), record) in entries.iter().zip(&records) {
                tx.execute("UPDATE journal SET undone = 0 WHERE seq = ?1", [seq])
                    .map_err(command::db_err)?;
                command::apply(&tx, segments, flags, &record.command)?;
            }
            tx.commit().map_err(command::db_err)?;
        }

        self.decoders.borrow_mut().clear();
        self.clear_pseudocode_cache()?;
        Ok(Some(effect))
    }

    pub fn can_undo(&self) -> Result<bool> {
        let count: i64 = self
            .project
            .conn()
            .query_row("SELECT COUNT(*) FROM journal WHERE undone = 0", [], |row| {
                row.get(0)
            })
            .map_err(command::db_err)?;
        Ok(count > 0)
    }

    pub fn can_redo(&self) -> Result<bool> {
        let count: i64 = self
            .project
            .conn()
            .query_row("SELECT COUNT(*) FROM journal WHERE undone = 1", [], |row| {
                row.get(0)
            })
            .map_err(command::db_err)?;
        Ok(count > 0)
    }

    // --------------------------------------------------------------- views ---

    /// Symbol table the listing renders through, rebuilt after an edit.
    ///
    /// The table holds every name, function start and mapped range, so building it per
    /// window would put a full `name`/`func` read behind every scroll. It is shared behind
    /// an [`Arc`] and dropped whenever the project changes ([`Self::clear_pseudocode_cache`]).
    fn listing_symbols(&self) -> Result<Arc<ListingSymbols>> {
        if let Some(symbols) = self.listing_symbols.borrow().as_ref() {
            return Ok(Arc::clone(symbols));
        }
        let symbols = Arc::new(ListingSymbols::collect(self)?);
        *self.listing_symbols.borrow_mut() = Some(Arc::clone(&symbols));
        Ok(symbols)
    }

    /// Formatter the linear listing renders through: IDA syntax (`28h`, symbol names).
    ///
    /// Shared so the graph view's block text and the listing print the same instruction.
    pub fn listing_formatter(&self) -> Result<Formatter> {
        let symbols = self.listing_symbols()?;
        Ok(Formatter::ida(Some(Box::new(SharedSymbols(symbols)))))
    }

    /// Drop the cached symbol table after another connection changed names or functions.
    ///
    /// `PRAGMA data_version` tells the GUI that a second writer committed; this makes the
    /// next listing window rebuild its names instead of showing the old ones.
    pub fn invalidate_listing_symbols(&self) {
        *self.listing_symbols.borrow_mut() = None;
    }

    /// Fill `; CODE XREF:` / `; DATA XREF:` comments for a rendered listing window.
    ///
    /// The UI renders a window that mixes instructions with data rows (literals, `db` gaps),
    /// so it decorates the finished rows in one pass.
    pub fn attach_xref_comments(&self, lines: &mut [DisasmLine]) -> Result<()> {
        listing::attach_xref_comments(self, lines)
    }

    /// Linear disassembly starting at `start`.
    ///
    /// Instruction text is IDA's: `h`-suffixed hex, symbol names for branch and data
    /// targets, and `; CODE XREF:` / `; DATA XREF:` comments on the rows that are referenced
    /// (only when more than one row is rendered — a single-line read, as the xref dialog
    /// does, does not pay for the extra queries).
    pub fn disasm(&mut self, start: Address, count: usize) -> Result<Vec<DisasmLine>> {
        if self.arch == Arch::Aarch64 {
            return self.disasm_aarch64(start, count);
        }
        if matches!(self.arch, Arch::X86 | Arch::X64) && x86_kuna_enabled() {
            return self.disasm_x86_kuna(start, count);
        }
        // IDA quotes the literal an instruction points at (`lea rcx, aEnterFlag; "Enter
        // flag: "`), so the listing needs the symbol table that resolves the operand, not
        // just the formatter that prints it.
        let symbols = self.listing_symbols()?;
        let mut formatter = Formatter::ida(Some(Box::new(SharedSymbols(Arc::clone(&symbols)))));
        let mut lines = Vec::with_capacity(count.min(4096));
        let mut addr = start;
        for _ in 0..count {
            let Some(segment) = self.segment_containing(addr).cloned() else {
                break;
            };
            // A byte the user undefined belongs to no item (IDA's `U`), so the sweep stops
            // there instead of decoding it: the listing then renders raw bytes.
            let flags = self.flags_at(addr)?;
            if flags.kind == CodeData::Undefined {
                break;
            }
            let Some(insn) = self.insn_at(addr)? else {
                break;
            };
            let mut raw = [0u8; 15];
            let read = self.read_at(addr, &mut raw)?;
            if read == 0 {
                break;
            }
            let (mnemonic, operands) = {
                let (mnemonic, operands) = formatter.format_parts(&insn);
                (mnemonic.to_owned(), operands.to_owned())
            };
            let literal = listing::literal_comment(&symbols, &insn);
            let name = self.name_at(addr)?;
            let comment = self.comment_at(addr, CommentKind::Regular)?;
            lines.push(DisasmLine {
                addr,
                len: insn.len(),
                raw,
                mnemonic,
                operands,
                name,
                comment,
                literal,
                segment: segment.name,
                xrefs: Vec::new(),
                flags,
            });
            addr = insn.next_addr();
        }
        if count > 1 {
            listing::attach_xref_comments(self, &mut lines)?;
        }
        Ok(lines)
    }

    /// Address of the instruction that ends exactly at `addr` (its predecessor), if any.
    ///
    /// This is the fallback used when no linear sweep can be anchored before `addr`: it scans
    /// the 15-byte window before `addr` and keeps the latest start whose decode ends on `addr`.
    /// Prefer [`Session::rewind`], which sweeps from a known boundary and cannot pick an
    /// overlapping decode.
    pub fn prev_insn(&mut self, addr: Address) -> Result<Option<Address>> {
        let Some(segment) = self.segment_containing(addr).cloned() else {
            return Ok(None);
        };
        let lowest = addr.get().saturating_sub(15).max(segment.range.start.get());
        let mut candidate = addr.get().saturating_sub(1);
        loop {
            if candidate < lowest {
                return Ok(None);
            }
            let mut raw = [0u8; 15];
            let read = self.read_at(Address::new(candidate), &mut raw)?;
            if read > 0
                && let Some(insn) = decode(&raw[..read], Address::new(candidate), self.mode)
                && insn.next_addr() == addr
            {
                return Ok(Some(Address::new(candidate)));
            }
            candidate = match candidate.checked_sub(1) {
                Some(previous) => previous,
                None => return Ok(None),
            };
        }
    }

    /// Nearest instruction boundary strictly before `addr`.
    ///
    /// Analysed function starts are guaranteed boundaries, so the latest one before `addr` is
    /// the closest place a linear sweep can start. Without analysis data (or before the first
    /// function of a segment) the segment start is used instead.
    fn instruction_anchor(&mut self, addr: Address) -> Result<Address> {
        let segment_start = self
            .segment_containing(addr)
            .map(|segment| segment.range.start)
            .unwrap_or(addr);
        let Ok(functions) = self.functions() else {
            return Ok(segment_start);
        };
        Ok(functions
            .iter()
            .filter(|function| function.start >= segment_start && function.start < addr)
            .map(|function| function.start)
            .max()
            .unwrap_or(segment_start))
    }

    /// Collect the instruction starts in `anchor..addr` (the last `limit` of them).
    ///
    /// Returns the starts plus whether the sweep landed exactly on `addr`; when it does not,
    /// `addr` is not on the instruction stream this project sees and no boundary is known.
    fn sweep_starts(
        &mut self,
        anchor: Address,
        addr: Address,
        limit: usize,
    ) -> Result<(VecDeque<Address>, bool)> {
        let mut starts: VecDeque<Address> = VecDeque::new();
        let mut probe = anchor;
        // Bound the sweep so an address far past the nearest function cannot stall the UI.
        for _ in 0..SWEEP_LIMIT {
            if probe >= addr {
                break;
            }
            starts.push_back(probe);
            if starts.len() > limit {
                starts.pop_front();
            }
            match self.insn_at(probe)? {
                Some(insn) => probe = insn.next_addr(),
                None => break,
            }
        }
        Ok((starts, probe == addr))
    }

    /// Walk `rows` instructions backwards from `addr`, stopping at the segment start.
    ///
    /// Use this instead of subtracting bytes: instructions are variable-length, so a byte
    /// offset lands in the middle of an instruction and the view then decodes nonsense. The
    /// walk sweeps forward from the nearest known boundary before `addr` (a function start, else
    /// the segment start) and takes the last `rows` instruction addresses; overlapping decodes
    /// and `int3` padding are therefore seen the same way the rest of the app sees them.
    pub fn rewind(&mut self, addr: Address, rows: usize) -> Result<Address> {
        if rows == 0 {
            return Ok(addr);
        }
        let mut cursor = addr;
        let mut remaining = rows;
        // Each sweep only covers one anchor..cursor span; crossing a function boundary needs
        // the next anchor, hence the (bounded) loop.
        for _ in 0..64 {
            if remaining == 0 {
                return Ok(cursor);
            }
            let anchor = self.instruction_anchor(cursor)?;
            if anchor >= cursor {
                break;
            }
            let (starts, aligned) = self.sweep_starts(anchor, cursor, remaining)?;
            if !aligned || starts.is_empty() {
                break;
            }
            let taken = starts.len();
            cursor = starts[0];
            remaining -= taken;
        }
        if remaining == 0 {
            return Ok(cursor);
        }
        // No sweep reached `cursor`: fall back to the byte window. Padding (`int3`) and data
        // regions decode unambiguously here; real code is covered by the sweep above.
        for _ in 0..remaining {
            match self.prev_insn(cursor)? {
                Some(previous) => cursor = previous,
                None => break,
            }
        }
        Ok(cursor)
    }

    /// Walk `rows` instructions forwards from `addr`, stopping at the segment end.
    pub fn advance(&mut self, addr: Address, rows: usize) -> Result<Address> {
        let mut cursor = addr;
        for _ in 0..rows {
            match self.insn_at(cursor)? {
                Some(insn) if self.segment_containing(insn.next_addr()).is_some() => {
                    cursor = insn.next_addr();
                }
                _ => break,
            }
        }
        Ok(cursor)
    }
}

fn write_segments(conn: &Connection, segments: &[Segment]) -> Result<()> {
    conn.execute("DELETE FROM segment", [])
        .map_err(command::db_err)?;
    for segment in segments {
        conn.execute(
            "INSERT INTO segment(name, start, end, file_off, kind, perm, bitness)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            params![
                segment.name,
                segment.range.start.get() as i64,
                segment.range.end.get() as i64,
                segment.file_offset as i64,
                segment_kind_id(segment.kind),
                perm_id(segment.perm),
            ],
        )
        .map_err(command::db_err)?;
    }
    Ok(())
}

fn segment_kind_id(kind: segments::SegmentKind) -> i64 {
    match kind {
        segments::SegmentKind::Headers => 0,
        segments::SegmentKind::Code => 1,
        segments::SegmentKind::Data => 2,
        segments::SegmentKind::Bss => 3,
    }
}

fn perm_id(perm: segments::Perm) -> i64 {
    match perm {
        segments::Perm::None => 0,
        segments::Perm::Read => 1,
        segments::Perm::ReadWrite => 2,
        segments::Perm::ReadExecute => 3,
        segments::Perm::ReadWriteExecute => 4,
    }
}

/// The loader name the entry point gets. IDA calls an executable's entry `start` and a
/// DLL's entry `DllEntryPoint`; the label tells the reader which kind of image it is before
/// any of it has been read.
fn entry_name(image: &Image) -> &'static str {
    if image.is_dll {
        "DllEntryPoint"
    } else {
        "start"
    }
}

fn install_initial_names(conn: &Connection, image: &Image) -> Result<()> {
    let mut statement = conn
        .prepare("INSERT OR IGNORE INTO name(addr, text, kind, flags) VALUES (?1, ?2, ?3, 0)")
        .map_err(command::db_err)?;
    // Names the container carries itself (ELF `.symtab`/`.dynsym`). They go in first so
    // a real symbol at the entry point wins over the synthetic entry label; PE leaves
    // `symbols` empty, so its naming order is unchanged.
    for symbol in &image.symbols {
        if symbol.name.is_empty() || symbol.address.get() == 0 {
            continue;
        }
        let display = recraft_common::demangle(&symbol.name).unwrap_or_else(|| symbol.name.clone());
        statement
            .execute(params![
                symbol.address.get() as i64,
                display,
                NAME_KIND_LOADER
            ])
            .map_err(command::db_err)?;
    }
    statement
        .execute(params![
            image.entry_point.get() as i64,
            entry_name(image),
            NAME_KIND_LOADER
        ])
        .map_err(command::db_err)?;
    for export in &image.exports {
        let Some(name) = export.name.as_deref() else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let display = recraft_common::demangle(name).unwrap_or_else(|| name.to_owned());
        let va = image.image_base.get().saturating_add(u64::from(export.rva));
        statement
            .execute(params![va as i64, display, NAME_KIND_LOADER])
            .map_err(command::db_err)?;
    }
    // Name IAT slots `MODULE.dll!Api` so disassembly and xrefs resolve imports.
    for module in &image.imports {
        for function in &module.functions {
            if function.iat_va.get() == 0 {
                continue;
            }
            let text = match (&function.name, function.ordinal) {
                (Some(name), _) if !name.is_empty() => {
                    let api = recraft_common::demangle(name).unwrap_or_else(|| name.clone());
                    format!("{}!{api}", module.name)
                }
                (_, Some(ordinal)) => format!("{}!#{ordinal}", module.name),
                _ => continue,
            };
            statement
                .execute(params![
                    function.iat_va.get() as i64,
                    text,
                    NAME_KIND_LOADER
                ])
                .map_err(command::db_err)?;
        }
    }
    Ok(())
}

/// Whether the stored image carries the COFF DLL flag.
///
/// Only projects imported before [`Image::is_dll`] was stored in the metadata need this, so
/// the two PE header words are read instead of the image: the DOS `e_lfanew`, then the COFF
/// `Characteristics` field. Anything that is not a PE is not a DLL.
fn stored_image_is_dll(project: &Project) -> Result<bool> {
    let lfanew = project.read_image(0x3c, 4)?;
    let Ok(lfanew) = <[u8; 4]>::try_from(lfanew.as_slice()) else {
        return Ok(false);
    };
    let pe_offset = u64::from(u32::from_le_bytes(lfanew));
    let header = project.read_image(pe_offset, 24)?;
    if header.len() < 24 || &header[..4] != b"PE\0\0" {
        return Ok(false);
    }
    Ok(u16::from_le_bytes([header[22], header[23]]) & recraft_format::IMAGE_FILE_DLL != 0)
}

/// Re-parse the stored image for its `.pdata` entries (projects imported before the entry
/// addresses were kept). `None` when the image has none or cannot be re-parsed.
fn reload_pdata_entries(project: &Project) -> Option<Vec<PdataEntry>> {
    let len = project.image_len().ok()?;
    let bytes = project.read_image(0, usize::try_from(len).ok()?).ok()?;
    let loaded = recraft_format::load(&bytes).ok()?;
    (!loaded.image.pdata_entries.is_empty()).then_some(loaded.image.pdata_entries)
}

/// Re-label the entry point of a project imported before DLLs were named the way IDA names
/// them. Only the old synthetic loader label is touched: a real symbol, a user rename or an
/// analysis name at the entry point always wins.
fn refresh_entry_name(conn: &Connection, image: &Image) -> Result<()> {
    if !image.is_dll {
        return Ok(());
    }
    let current: Option<(String, i64)> = conn
        .query_row(
            "SELECT text, kind FROM name WHERE addr = ?1",
            [image.entry_point.get() as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(command::db_err)?;
    let Some((text, kind)) = current else {
        return Ok(());
    };
    if kind != NAME_KIND_LOADER || text != "start" {
        return Ok(());
    }
    conn.execute(
        "UPDATE name SET text = ?1 WHERE addr = ?2",
        params![entry_name(image), image.entry_point.get() as i64],
    )
    .map_err(command::db_err)?;
    Ok(())
}

impl Session {
    /// A read-only snapshot of everything rendering reads from this project.
    ///
    /// Like `Session` itself the snapshot answers `SessionView`, but it owns all the data
    /// it needs and is therefore `Sync`: function-level work can run on several threads at
    /// once without a `&mut Session` each.
    pub fn snapshot(&self) -> Result<SessionSnapshot> {
        SessionSnapshot::capture(self)
    }
}

/// Render an optional previous value for a conflict message (`<none>` = field is unset).
fn describe_value(value: &Option<String>) -> String {
    match value {
        Some(value) => format!("{value:?}"),
        None => "<none>".to_owned(),
    }
}

/// Bytes a NUL-terminated ASCII literal accepts: printable ASCII plus IDA's
/// default `StrlitChars` controls (`\a \b \t \n \v \f \r ESC`).
fn is_string_text_byte(byte: u8) -> bool {
    matches!(byte, 0x20..=0x7e | 0x07..=0x0d | 0x1b)
}

impl SessionView for Session {
    fn image(&self) -> &Image {
        &self.image
    }

    fn listing_formatter(&self) -> Result<Formatter> {
        Session::listing_formatter(self)
    }

    fn segments(&self) -> &[Segment] {
        &self.segments
    }

    fn mode(&self) -> Mode {
        self.mode
    }

    fn arch(&self) -> Arch {
        self.arch
    }

    fn format(&self) -> Format {
        self.format
    }

    fn entry_point(&self) -> Address {
        self.image.entry_point
    }

    fn functions(&self) -> Result<Vec<FunctionInfo>> {
        Session::functions(self)
    }

    fn name_at(&self, addr: Address) -> Result<Option<String>> {
        Session::name_at(self, addr)
    }

    fn prototype_at(&self, addr: Address) -> Result<Option<String>> {
        Session::prototype_at(self, addr)
    }

    fn struct_for_arg(&self, func: Address, slot: u8) -> Result<Option<StructDef>> {
        Session::struct_for_arg(self, func, slot)
    }

    fn insn_at(&self, addr: Address) -> Result<Option<Insn>> {
        Session::insn_at(self, addr)
    }

    fn decoded_at(&self, addr: Address) -> Result<Option<recraft_decode::DecodedInsn>> {
        Session::decoded_at(self, addr)
    }

    fn read_at(&self, addr: Address, out: &mut [u8]) -> Result<usize> {
        Session::read_at(self, addr, out)
    }

    fn string_meta_at(&self, addr: Address) -> Result<Option<(u32, i64)>> {
        Session::string_meta_at(self, addr)
    }

    fn var_names(&self, func: Address) -> BTreeMap<i64, String> {
        Session::var_names(self, func).unwrap_or_default()
    }

    fn local_var_names(&self, func: Address) -> BTreeMap<String, String> {
        Session::local_var_names(self, func).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flags::CodeData;
    use tempfile::TempDir;

    /// Use a system PE if present (Windows dev/CI); skip the test otherwise.
    fn sample_pe() -> Option<Vec<u8>> {
        for path in [
            "C:/Windows/System32/notepad.exe",
            "C:/Windows/System32/kernel32.dll",
        ] {
            if let Ok(bytes) = std::fs::read(path)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
        None
    }

    /// A small system DLL for the tests that need the DLL flag. Skips like [`sample_pe`].
    fn sample_dll() -> Option<Vec<u8>> {
        for path in [
            "C:/Windows/System32/version.dll",
            "C:/Windows/System32/winmm.dll",
            "C:/Windows/System32/kernel32.dll",
        ] {
            if let Ok(bytes) = std::fs::read(path)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
        None
    }

    fn fixture(dir: &TempDir) -> Option<Session> {
        let bytes = sample_pe()?;
        let path = dir.path().join("test.rcraft");
        Some(Session::create(&path, &bytes, &mut |_, _| {}, &|| false).expect("create session"))
    }

    /// First mapped NUL-terminated ASCII run with at least `min_body` characters.
    fn find_ascii_run(session: &Session, min_body: usize) -> Option<(Address, usize)> {
        for segment in session.segments() {
            let len = usize::try_from(segment.range.len().min(16 * 1024 * 1024)).ok()?;
            let bytes = session.read_bytes(segment.range.start, len).ok()?;
            let mut index = 0usize;
            while index < bytes.len() {
                if !is_string_text_byte(bytes[index]) {
                    index += 1;
                    continue;
                }
                let start = index;
                while index < bytes.len() && is_string_text_byte(bytes[index]) {
                    index += 1;
                }
                let body_len = index - start;
                if body_len >= min_body && bytes.get(index) == Some(&0) {
                    return Some((
                        Address::new(segment.range.start.get() + start as u64),
                        body_len,
                    ));
                }
            }
        }
        None
    }

    fn find_mapped_byte(session: &Session, needle: u8) -> Option<Address> {
        for segment in session.segments() {
            let len = usize::try_from(segment.range.len().min(16 * 1024 * 1024)).ok()?;
            let bytes = session.read_bytes(segment.range.start, len).ok()?;
            if let Some(offset) = bytes.iter().position(|byte| *byte == needle) {
                return Some(Address::new(segment.range.start.get() + offset as u64));
            }
        }
        None
    }

    fn mark_undefined(session: &mut Session, start: Address, len: u64) {
        session
            .execute(Command::SetCodeData {
                range: AddressRange::new(start, Address::new(start.get() + len)),
                kind: CodeData::Undefined,
            })
            .unwrap();
    }

    fn listing_strings(session: &Session) -> Vec<crate::ListingString> {
        session
            .strings()
            .unwrap()
            .into_iter()
            .filter_map(|entry| {
                let text = session.string_at(entry.addr).ok().flatten()?;
                Some(crate::ListingString {
                    addr: entry.addr,
                    len: entry.len,
                    enc: entry.enc,
                    text,
                })
            })
            .collect()
    }

    /// The loader label the entry point gets: IDA names an executable's entry `start` and a
    /// DLL's entry `DllEntryPoint`. The fixture prefers notepad.exe but falls back to
    /// kernel32.dll, so the expected label depends on the sample.
    fn entry_label(session: &Session) -> &'static str {
        if session.image().is_dll {
            "DllEntryPoint"
        } else {
            "start"
        }
    }

    #[test]
    fn create_opens_with_entry_name_and_disassembly() {
        let dir = TempDir::new().unwrap();
        let Some(session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        assert_ne!(entry.get(), 0);
        assert_eq!(session.mode(), Mode::X64);
        assert!(!session.segments().is_empty());
        assert_eq!(
            session.name_at(entry).unwrap().as_deref(),
            Some(entry_label(&session))
        );

        let path = session.path().to_path_buf();
        drop(session);

        let mut reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.entry_point(), entry);
        let lines = reopened.disasm(entry, 8).unwrap();
        assert!(!lines.is_empty());
        assert_eq!(lines[0].addr, entry);
        assert!(!lines[0].mnemonic.is_empty());
        assert_ne!(lines[0].len, 0);
    }

    #[test]
    fn kuna_x86_listing_rows_match_iced_boundaries_and_lengths() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let iced = session.disasm(entry, 16).unwrap();
        let kuna = session.disasm_x86_kuna(entry, 16).unwrap();
        assert!(!kuna.is_empty());
        assert_eq!(kuna.len(), iced.len());
        for (kuna, iced) in kuna.iter().zip(&iced) {
            assert_eq!(kuna.addr, iced.addr);
            assert_eq!(kuna.len, iced.len);
            assert!(!kuna.mnemonic.is_empty());
        }
        let decoded = session.decoded_x86_with_kuna_at(entry).unwrap().unwrap();
        assert_eq!(decoded.len, kuna[0].len);
    }

    #[test]
    fn a_dll_entry_point_is_named_like_ida() {
        let Some(bytes) = sample_dll() else {
            return;
        };
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("dll.rcraft");
        let session = Session::create(&path, &bytes, &mut |_, _| {}, &|| false).unwrap();
        assert!(session.image().is_dll);
        let entry = session.entry_point();
        assert_eq!(
            session.name_at(entry).unwrap().as_deref(),
            Some("DllEntryPoint")
        );

        // A project imported before this naming existed still carries `start`; opening it
        // refreshes the derived loader label (a user rename would be left alone).
        session
            .project()
            .conn()
            .execute(
                "UPDATE name SET text = 'start' WHERE addr = ?1",
                [entry.get() as i64],
            )
            .unwrap();
        drop(session);

        let reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened.name_at(entry).unwrap().as_deref(),
            Some("DllEntryPoint")
        );
        drop(reopened);

        // A project imported before the flag was stored has no `is_dll` key in its metadata:
        // the PE header in the stored image still answers it.
        {
            let project = Project::open(&path).unwrap();
            let json = project.meta_string(IMAGE_META_KEY).unwrap().unwrap();
            let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
            value.as_object_mut().unwrap().remove("is_dll");
            project
                .set_meta_string(IMAGE_META_KEY, &value.to_string())
                .unwrap();
        }
        let reopened = Session::open(&path).unwrap();
        assert!(reopened.image().is_dll);
        assert_eq!(
            reopened.name_at(entry).unwrap().as_deref(),
            Some("DllEntryPoint")
        );
    }

    #[test]
    fn rewind_and_advance_stay_on_instruction_boundaries() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let rows = session.disasm(entry, 40).unwrap();
        assert!(rows.len() >= 20, "fixture needs a few instructions");
        let addresses: Vec<Address> = rows.iter().map(|row| row.addr).collect();

        // Every row is `rows` instructions after the entry, even though instruction lengths
        // differ (subtracting a byte count used to land inside an instruction).
        for (index, expected) in addresses.iter().enumerate().take(17).skip(1) {
            assert_eq!(
                session.advance(entry, index).unwrap(),
                *expected,
                "advance({index}) is not instruction aligned"
            );
            assert_eq!(
                session.rewind(*expected, index).unwrap(),
                entry,
                "rewind({index}) is not instruction aligned"
            );
        }
        // Walking further back leaves the function and crosses the `int3` padding; the walk
        // must stay byte-exact instead of stalling on a mid-instruction decode.
        let padding = session.rewind(entry, 1).unwrap();
        assert_eq!(padding.get(), entry.get() - 1);
        assert_ne!(session.rewind(entry, 40).unwrap(), entry);
    }

    #[test]
    fn rewind_stops_at_the_segment_start() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let first_code = session
            .segments()
            .iter()
            .filter(|segment| segment.perm.is_executable())
            .map(|segment| segment.range.start)
            .min()
            .unwrap();
        // No image bytes exist before the segment: rewinding saturates instead of walking out
        // of the image (which used to blank the disassembly view).
        assert_eq!(session.rewind(first_code, 50).unwrap(), first_code);
        assert!(session.prev_insn(first_code).unwrap().is_none());
    }

    /// Projects with analysis data have function starts, and the entry itself is usually one of
    /// them: rewinding from a function start must still find earlier instructions instead of
    /// falling back to a byte scan.
    #[test]
    fn rewind_works_from_a_function_start() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let rows = session.disasm(entry, 8).unwrap();
        // The entry function, plus a function that ends right before the entry's padding.
        session
            .execute(Command::DefineFunc {
                start: entry,
                end: rows.last().unwrap().addr,
            })
            .unwrap();

        // 20 instructions before the entry are inside the padding that precedes it, and the
        // rows after them must still decode into the entry when swept forward.
        let back = session.rewind(entry, 1).unwrap();
        assert_eq!(
            back.get(),
            entry.get() - 1,
            "should step into the int3 padding"
        );
        let anchor = session.rewind(entry, 16).unwrap();
        let resumed = session.advance(anchor, 16).unwrap();
        assert_eq!(
            resumed, entry,
            "rewind/advance disagree across the function start"
        );
    }

    #[test]
    fn batch_is_one_journal_group_and_one_undo() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let rows = session.disasm(entry, 4).unwrap();
        assert!(rows.len() >= 2, "fixture needs a few instructions");
        let (first, second) = (entry, rows[1].addr);
        let before: Vec<_> = [first, second]
            .iter()
            .map(|addr| session.name_at(*addr).unwrap())
            .collect();

        session.set_origin("mcp");
        let commands = [
            Command::Rename {
                addr: first,
                name: Some("batch_one".to_owned()),
            },
            Command::Rename {
                addr: second,
                name: Some("batch_two".to_owned()),
            },
        ];
        let effects = session.execute_batch(&commands).unwrap();
        assert_eq!(effects.len(), 2);
        assert_eq!(
            session.name_at(first).unwrap().as_deref(),
            Some("batch_one")
        );
        assert_eq!(
            session.name_at(second).unwrap().as_deref(),
            Some("batch_two")
        );

        // Both records carry the batch id and the caller's provenance.
        let preview = session.undo_preview().unwrap().unwrap();
        assert_eq!(preview.len(), 2, "a batch is undone as a unit");
        assert!(preview.iter().all(|record| record.origin == "mcp"));
        assert!(preview.iter().all(|record| record.batch.is_some()));
        let batch = preview[0].batch;
        assert!(preview.iter().all(|record| record.batch == batch));

        // One undo reverts the whole call.
        let report = session.undo_report().unwrap().unwrap();
        assert_eq!(report.records.len(), 2);
        assert_eq!(report.records[0].cmd, "rename");
        assert_eq!(session.name_at(first).unwrap(), before[0]);
        assert_eq!(session.name_at(second).unwrap(), before[1]);

        // A stale record cannot be undone out of order.
        session.set_origin("gui");
        session
            .execute(Command::Rename {
                addr: first,
                name: Some("later".to_owned()),
            })
            .unwrap();
        let older = preview[0].seq;
        let error = session.undo_seq(older).unwrap_err();
        assert!(
            error.to_string().contains("applied later"),
            "unexpected error: {error}"
        );
        let newest = session.last_journal_seq().unwrap();
        let report = session.undo_seq(newest).unwrap();
        assert_eq!(report.records.len(), 1);
        assert_eq!(report.records[0].origin, "gui");
    }

    #[test]
    fn functions_named_matches_functions_and_carries_names() {
        let dir = TempDir::new().unwrap();
        let Some(session) = fixture(&dir) else {
            return;
        };
        let plain = session.functions().unwrap();
        let named = session.functions_named().unwrap();
        assert_eq!(plain.len(), named.len());
        for (index, (function, name)) in named.iter().enumerate() {
            assert_eq!(function.start, plain[index].start);
            assert_eq!(function.end, plain[index].end);
            assert_eq!(*name, session.name_at(function.start).unwrap());
        }
    }

    #[test]
    fn pseudocode_cache_hits_and_invalidates_on_write() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let fingerprint = session.pseudocode_fingerprint(entry, "l2", "test").unwrap();
        assert!(
            session
                .cached_pseudocode(entry, &fingerprint)
                .unwrap()
                .is_none()
        );
        session
            .store_pseudocode(entry, &fingerprint, "int f(void) {}\n")
            .unwrap();
        assert_eq!(
            session.cached_pseudocode(entry, &fingerprint).unwrap(),
            Some("int f(void) {}\n".to_owned())
        );

        // Renaming changes the fingerprint, and any command drops the cached text.
        session
            .execute(Command::Rename {
                addr: entry,
                name: Some("renamed_entry".to_owned()),
            })
            .unwrap();
        let after = session.pseudocode_fingerprint(entry, "l2", "test").unwrap();
        assert_ne!(fingerprint, after, "the name is part of the fingerprint");
        assert!(session.cached_pseudocode(entry, &after).unwrap().is_none());

        // A different level or engine also misses.
        session
            .store_pseudocode(entry, &after, "int f(void) {}\n")
            .unwrap();
        assert!(
            session
                .cached_pseudocode(entry, "recraft-decompile 999|")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rename_comment_undo_redo_and_persistence() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let loader_label = entry_label(&session);

        session
            .execute(Command::Rename {
                addr: entry,
                name: Some("my_main".to_owned()),
            })
            .unwrap();
        assert_eq!(session.name_at(entry).unwrap().as_deref(), Some("my_main"));
        assert!(session.can_undo().unwrap());

        session
            .execute(Command::SetComment {
                addr: entry,
                kind: CommentKind::Regular,
                text: Some("网络回调初始化".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session
                .comment_at(entry, CommentKind::Regular)
                .unwrap()
                .as_deref(),
            Some("网络回调初始化")
        );

        session.undo().unwrap();
        assert!(
            session
                .comment_at(entry, CommentKind::Regular)
                .unwrap()
                .is_none()
        );
        session.undo().unwrap();
        assert_eq!(
            session.name_at(entry).unwrap().as_deref(),
            Some(loader_label)
        );
        assert!(session.can_redo().unwrap());

        session.redo().unwrap();
        assert_eq!(session.name_at(entry).unwrap().as_deref(), Some("my_main"));

        let path = session.path().to_path_buf();
        drop(session);

        let mut reopened = Session::open(&path).unwrap();
        assert_eq!(reopened.name_at(entry).unwrap().as_deref(), Some("my_main"));
        // The journal survives reopening: undo still works on the loaded project.
        assert!(reopened.can_undo().unwrap());
        reopened.undo().unwrap();
        assert_eq!(
            reopened.name_at(entry).unwrap().as_deref(),
            Some(loader_label)
        );
        assert!(reopened.can_redo().unwrap());

        // A new command after undo discards the redo stack.
        reopened
            .execute(Command::Rename {
                addr: entry,
                name: Some("final_name".to_owned()),
            })
            .unwrap();
        assert!(!reopened.can_redo().unwrap());
    }

    #[test]
    fn guarded_rename_rejects_a_stale_previous_value() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let loader_label = entry_label(&session);

        // The guard matches the loader name, so the write lands.
        session
            .execute_guarded(
                Command::Rename {
                    addr: entry,
                    name: Some("first".to_owned()),
                },
                Some(Some(loader_label.to_owned())),
            )
            .unwrap();
        assert_eq!(session.name_at(entry).unwrap().as_deref(), Some("first"));

        // Same guard again: the previous value is no longer the loader name, so nothing
        // changes.
        let error = session
            .execute_guarded(
                Command::Rename {
                    addr: entry,
                    name: Some("second".to_owned()),
                },
                Some(Some(loader_label.to_owned())),
            )
            .unwrap_err();
        assert!(error.to_string().contains("stale write"), "{error}");
        assert_eq!(session.name_at(entry).unwrap().as_deref(), Some("first"));

        // `Some(None)` means "expect no value"; the name must be cleared first.
        session
            .execute_guarded(
                Command::Rename {
                    addr: entry,
                    name: None,
                },
                Some(Some("first".to_owned())),
            )
            .unwrap();
        assert!(session.name_at(entry).unwrap().is_none());
        session
            .execute_guarded(
                Command::Rename {
                    addr: entry,
                    name: Some("third".to_owned()),
                },
                Some(None),
            )
            .unwrap();
        assert_eq!(session.name_at(entry).unwrap().as_deref(), Some("third"));
    }

    #[test]
    fn data_version_sees_only_other_connections() {
        let dir = TempDir::new().unwrap();
        let Some(mut first) = fixture(&dir) else {
            return;
        };
        let entry = first.entry_point();
        let path = first.path().to_path_buf();
        let before = first.data_version().unwrap();

        // A write through this connection does not move `PRAGMA data_version`; that is what
        // keeps the GUI from reloading after its own commands.
        first
            .execute(Command::Rename {
                addr: entry,
                name: Some("own_edit".to_owned()),
            })
            .unwrap();
        assert_eq!(first.data_version().unwrap(), before);

        // A second connection (an MCP server, another GUI) committing does move it.
        let mut second = Session::open(&path).unwrap();
        second
            .execute(Command::SetComment {
                addr: entry,
                kind: CommentKind::Regular,
                text: Some("from the other process".to_owned()),
            })
            .unwrap();
        assert_ne!(first.data_version().unwrap(), before);
    }

    /// The Decompile view keeps its indented comments in their own slot: editing one must
    /// not touch the disassembly comment at the same address, and a range query returns
    /// exactly the pseudo comments the listing will render.
    #[test]
    fn pseudo_comments_live_in_their_own_slot_and_are_listed_by_range() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let next = session
            .disasm(entry, 2)
            .unwrap()
            .get(1)
            .map(|line| line.addr)
            .unwrap_or(Address::new(entry.get() + 1));

        for (addr, kind, text) in [
            (entry, CommentKind::Regular, "disassembly note"),
            (entry, CommentKind::Pseudo, "pseudo note"),
            (next, CommentKind::Pseudo, "second line"),
        ] {
            session
                .execute(Command::SetComment {
                    addr,
                    kind,
                    text: Some(text.to_owned()),
                })
                .unwrap();
        }

        assert_eq!(
            session
                .comment_at(entry, CommentKind::Regular)
                .unwrap()
                .as_deref(),
            Some("disassembly note")
        );
        assert_eq!(
            session
                .comment_at(entry, CommentKind::Pseudo)
                .unwrap()
                .as_deref(),
            Some("pseudo note")
        );
        assert_eq!(CommentKind::from_i64(3), CommentKind::Pseudo);

        let listed = session
            .comments_in(
                AddressRange::new(entry, Address::new(next.get() + 1)),
                CommentKind::Pseudo,
            )
            .unwrap();
        assert_eq!(
            listed,
            vec![
                (entry, "pseudo note".to_owned()),
                (next, "second line".to_owned())
            ]
        );
        // A range that excludes both addresses sees nothing.
        assert!(
            session
                .comments_in(
                    AddressRange::new(
                        Address::new(next.get() + 1),
                        Address::new(next.get() + 0x100)
                    ),
                    CommentKind::Pseudo,
                )
                .unwrap()
                .is_empty()
        );

        // Undo restores only the pseudo slot; the disassembly comment stays.
        session.undo().unwrap();
        session.undo().unwrap();
        assert_eq!(
            session.comment_at(entry, CommentKind::Pseudo).unwrap(),
            None
        );
        assert_eq!(
            session
                .comment_at(entry, CommentKind::Regular)
                .unwrap()
                .as_deref(),
            Some("disassembly note")
        );
    }

    /// A rename must be emittable C and must not make two addresses share one symbol:
    /// AI proposals and `rename`/`apply` take free text, so this is the last line of
    /// defence before the listing becomes ambiguous.
    #[test]
    fn rename_rejects_invalid_reserved_and_duplicate_names() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        // Any other address can own a name; no second function record is needed.
        let other = Address::new(entry.get() + 0x100);

        for (name, expected) in [
            ("", "must not be empty"),
            ("1st_name", "not a C identifier"),
            ("has space", "not a C identifier"),
            ("dash-name", "not a C identifier"),
            ("while", "reserved word"),
            ("struct", "reserved word"),
        ] {
            let error = session
                .execute(Command::Rename {
                    addr: entry,
                    name: Some(name.to_owned()),
                })
                .expect_err(name);
            assert!(
                error.to_string().contains(expected),
                "{name:?}: {error} (want {expected:?})"
            );
        }

        // A name another address already owns is refused; its own name is not a conflict.
        session
            .execute(Command::Rename {
                addr: entry,
                name: Some("owned_name".to_owned()),
            })
            .unwrap();
        let error = session
            .execute(Command::Rename {
                addr: other,
                name: Some("owned_name".to_owned()),
            })
            .expect_err("duplicate must be refused");
        assert!(error.to_string().contains("already used"), "{error}");
        session
            .execute(Command::Rename {
                addr: entry,
                name: Some("owned_name".to_owned()),
            })
            .expect("re-applying a function's own name is a no-op");
    }

    #[test]
    fn search_bytes_finds_known_patterns() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let pattern = session.read_bytes(entry, 4).unwrap();
        let hits = session.search_bytes(&pattern, 8).unwrap();
        assert!(hits.contains(&entry), "entry not in {hits:?}");
        assert!(session.search_bytes(&[], 8).is_err());
        // A pattern that cannot occur in the image returns no hits.
        let impossible = vec![0xde, 0xad, 0xbe, 0xef, 0xde, 0xad, 0xbe, 0xef];
        assert!(session.search_bytes(&impossible, 8).unwrap().is_empty());
    }

    #[test]
    fn struct_layouts_and_arg_type_bindings_undo_redo() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();

        let def = StructDef {
            name: "Probe".to_owned(),
            size: 0x18,
            fields: vec![
                StructField {
                    offset: 0x10,
                    name: "value".to_owned(),
                    kind: "i32".to_owned(),
                },
                StructField {
                    offset: 0,
                    name: "tag".to_owned(),
                    kind: "u32".to_owned(),
                },
            ],
        };
        session.execute(Command::DefineStruct { def }).unwrap();
        let stored = session.struct_def("Probe").unwrap().expect("struct stored");
        // Field order is normalised by offset.
        assert_eq!(stored.fields[0].name, "tag");
        assert_eq!(stored.fields[1].name, "value");

        session
            .execute(Command::ApplyType {
                func: entry,
                slot: 0,
                struct_name: Some("Probe".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session.arg_type(entry, 0).unwrap().as_deref(),
            Some("Probe")
        );
        assert_eq!(
            session
                .struct_for_arg(entry, 0)
                .unwrap()
                .map(|def| def.name),
            Some("Probe".to_owned())
        );

        // Unknown struct is rejected before touching the database.
        assert!(
            session
                .execute(Command::ApplyType {
                    func: entry,
                    slot: 1,
                    struct_name: Some("Missing".to_owned()),
                })
                .is_err()
        );

        // Undo the binding, then the struct; redo restores both.
        session.undo().unwrap();
        assert!(session.arg_type(entry, 0).unwrap().is_none());
        session.undo().unwrap();
        assert!(session.struct_def("Probe").unwrap().is_none());
        session.redo().unwrap();
        assert!(session.struct_def("Probe").unwrap().is_some());
        session.redo().unwrap();
        assert_eq!(
            session.arg_type(entry, 0).unwrap().as_deref(),
            Some("Probe")
        );

        let path = session.path().to_path_buf();
        drop(session);
        let reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened
                .struct_for_arg(entry, 0)
                .unwrap()
                .expect("binding survives reopen")
                .fields
                .len(),
            2
        );
    }

    #[test]
    fn prototype_undo_redo_and_persistence() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        assert!(session.prototype_at(entry).unwrap().is_none());

        session
            .execute(Command::SetPrototype {
                addr: entry,
                text: Some("int __stdcall my_main(int code)".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session.prototype_at(entry).unwrap().as_deref(),
            Some("int __stdcall my_main(int code)")
        );

        session.undo().unwrap();
        assert!(session.prototype_at(entry).unwrap().is_none());
        session.redo().unwrap();
        assert!(session.prototype_at(entry).unwrap().is_some());

        // Clearing is also a command; undo restores the previous text.
        session
            .execute(Command::SetPrototype {
                addr: entry,
                text: None,
            })
            .unwrap();
        assert!(session.prototype_at(entry).unwrap().is_none());
        session.undo().unwrap();
        assert!(session.prototype_at(entry).unwrap().is_some());

        let path = session.path().to_path_buf();
        drop(session);
        let mut reopened = Session::open(&path).unwrap();
        assert!(reopened.prototype_at(entry).unwrap().is_some());
        reopened.undo().unwrap();
        assert!(reopened.prototype_at(entry).unwrap().is_none());
    }

    #[test]
    fn string_overrides_edit_hide_and_undo() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let start = session.entry_point();
        let second = Address::new(start.get() + 0x10);
        session
            .replace_auto_strings(&[
                // `enc` 1 = printable ASCII (the constants live in `recraft-analysis`).
                (start, 6, 1, 0),
                (second, 4, 1, 0),
            ])
            .unwrap();
        assert_eq!(session.strings().unwrap().len(), 2);

        // Editing replaces the display text but keeps the extracted row: the decompiler
        // still reads the bytes, only the list and the read tools see the override.
        session
            .execute(Command::SetString {
                addr: start,
                text: Some("====".to_owned()),
                hidden: false,
            })
            .unwrap();
        assert_eq!(
            session
                .string_override_at(start)
                .unwrap()
                .and_then(|entry| entry.text)
                .as_deref(),
            Some("====")
        );
        assert_eq!(session.strings().unwrap().len(), 2);
        assert!(session.string_meta_at(second).unwrap().is_some());

        // Deleting drops the row from the list, not from the derived table.
        session
            .execute(Command::SetString {
                addr: second,
                text: None,
                hidden: true,
            })
            .unwrap();
        assert_eq!(session.strings().unwrap().len(), 1);
        assert!(session.string_meta_at(second).unwrap().is_some());

        // Undo restores the deletion, then the edit; redo re-applies the edit.
        session.undo().unwrap();
        assert_eq!(session.strings().unwrap().len(), 2);
        session.undo().unwrap();
        assert!(session.string_override_at(start).unwrap().is_none());
        session.redo().unwrap();
        assert!(session.string_override_at(start).unwrap().is_some());

        // Overrides are user data and survive a reopen; clearing restores the bytes.
        let path = session.path().to_path_buf();
        drop(session);
        let mut reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened
                .string_override_at(start)
                .unwrap()
                .and_then(|entry| entry.text)
                .as_deref(),
            Some("====")
        );
        reopened
            .execute(Command::SetString {
                addr: start,
                text: None,
                hidden: false,
            })
            .unwrap();
        assert!(reopened.string_override_at(start).unwrap().is_none());
        assert_eq!(reopened.strings().unwrap().len(), 2);
    }

    /// The listing walk every front end draws from: a stored literal, then the same bytes
    /// after `U` (one-byte items with IDA's `unk_` name, type comment and character note).
    #[test]
    fn listing_rows_follow_the_string_and_item_model() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let Some(segment) = session
            .segments()
            .iter()
            .find(|segment| !segment.perm.is_executable() && segment.range.len() > 0x40)
            .cloned()
        else {
            return;
        };
        let addr = Address::new(segment.range.start.get() + 8);
        session.replace_auto_strings(&[(addr, 4, 1, 0)]).unwrap();
        session.replace_auto_xrefs(&[(entry, addr, 3)]).unwrap();
        let strings = [crate::ListingString {
            addr,
            len: 4,
            enc: 1,
            text: "====".to_owned(),
        }];
        let hints = crate::ListingHints {
            strings: &strings,
            literals: &[],
        };
        let rows = session.listing_rows(addr, 1, hints).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].mnemonic, "db");
        assert_eq!(rows[0].operands, "'====',0");
        assert_eq!(
            rows[0].name.as_deref(),
            Some(format!("asc_{:x}", addr.get()).as_str())
        );
        // The row covers the text and its terminator.
        assert_eq!(
            session.next_listing_row(addr, hints).unwrap(),
            Some(Address::new(addr.get() + 5))
        );

        // `U` removes the item: the bytes become IDA's undefined `unk_` items.
        session
            .execute(Command::SetCodeData {
                range: AddressRange::new(addr, Address::new(addr.get() + 5)),
                kind: CodeData::Undefined,
            })
            .unwrap();
        let rows = session.listing_rows(addr, 2, hints).unwrap();
        assert_eq!(rows[0].len, 1);
        assert_eq!(
            rows[0].name.as_deref(),
            Some(format!("unk_{:x}", addr.get()).as_str())
        );
        assert_eq!(
            rows[0].type_comment(),
            Some(format!("; const char unk_{:x}[]", addr.get()))
        );
        let byte = rows[0].raw[0];
        assert_eq!(
            rows[0].byte_char(),
            byte.is_ascii_graphic().then_some(byte as char)
        );
        assert_eq!(rows[1].addr, Address::new(addr.get() + 1));
    }

    /// `U` removes every byte of every selected item, keeps separate user data, and is
    /// one undo step. A second press on the same already-undefined item is a no-op.
    #[test]
    fn u_undefines_whole_items_keeps_functions_and_is_one_undo() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let hints = crate::ListingHints::default();
        let entry = session.entry_point();
        let rows = session.listing_rows(entry, 2, hints).unwrap();
        assert!(
            rows.len() >= 2,
            "the fixture entry must have at least two instructions"
        );
        let first = rows[0].addr;
        let first_len = u64::from(rows[0].len);
        let second = rows[1].addr;
        assert_eq!(first, entry);
        assert!(first_len > 0);
        assert!(second > first);

        session
            .execute(Command::DefineFunc {
                start: first,
                end: Address::new(second.get() + u64::from(rows[1].len)),
            })
            .unwrap();
        session
            .execute(Command::Rename {
                addr: first,
                name: Some("u_keeps_this_name".to_owned()),
            })
            .unwrap();
        session
            .execute(Command::SetComment {
                addr: first,
                kind: CommentKind::Regular,
                text: Some("u keeps this comment".to_owned()),
            })
            .unwrap();

        // Select both rows by passing the last row's start: its real end comes from the
        // listing walk, and the first instruction is removed in full too.
        assert!(
            session
                .undefine_listing_items(first, second, hints)
                .unwrap()
        );
        for addr in [
            first,
            Address::new(first.get() + first_len - 1),
            second,
            Address::new(second.get() + u64::from(rows[1].len) - 1),
        ] {
            assert!(session.flags_at(addr).unwrap().is_undefined(), "{addr}");
        }
        assert_eq!(
            session.name_at(first).unwrap().as_deref(),
            Some("u_keeps_this_name")
        );
        assert_eq!(
            session
                .comment_at(first, CommentKind::Regular)
                .unwrap()
                .as_deref(),
            Some("u keeps this comment")
        );
        assert!(session.func_at(first).unwrap().is_some());

        assert!(
            !session
                .undefine_listing_items(first, second, hints)
                .unwrap(),
            "an already undefined selection must not add an empty undo step"
        );

        session.undo().unwrap();
        for addr in [first, Address::new(first.get() + first_len - 1), second] {
            assert!(!session.flags_at(addr).unwrap().is_undefined(), "{addr}");
        }
        assert!(session.func_at(first).unwrap().is_some());
        assert_eq!(
            session.name_at(first).unwrap().as_deref(),
            Some("u_keeps_this_name")
        );
        session.redo().unwrap();
        assert!(session.flags_at(first).unwrap().is_undefined());
    }

    /// The string case: Hide takes the row out of both the Strings list and the listing,
    /// while undo restores the full string item and the user's replacement text together.
    #[test]
    fn u_hides_strings_and_undo_restores_the_item_and_override() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let Some(segment) = session
            .segments()
            .iter()
            .find(|segment| !segment.perm.is_executable() && segment.range.len() > 0x40)
            .cloned()
        else {
            return;
        };
        let addr = Address::new(segment.range.start.get() + 8);
        session.replace_auto_strings(&[(addr, 4, 1, 0)]).unwrap();
        session
            .execute(Command::SetString {
                addr,
                text: Some("u keeps this text".to_owned()),
                hidden: false,
            })
            .unwrap();
        let hints = [crate::ListingString {
            addr,
            len: 4,
            enc: 1,
            text: "u keeps this text".to_owned(),
        }];
        let hints = crate::ListingHints {
            strings: &hints,
            literals: &[],
        };
        let row = session.listing_rows(addr, 1, hints).unwrap();
        assert_eq!(row.len(), 1);
        assert_eq!(row[0].addr, addr);
        assert!(row[0].mnemonic == "db");

        assert!(session.undefine_listing_items(addr, addr, hints).unwrap());
        assert!(session.strings().unwrap().is_empty());
        let edit = session.string_override_at(addr).unwrap().unwrap();
        assert!(edit.hidden);
        assert_eq!(edit.text.as_deref(), Some("u keeps this text"));
        for offset in 0..5 {
            let byte = Address::new(addr.get() + offset);
            assert!(session.flags_at(byte).unwrap().is_undefined());
        }
        let rows = session.listing_rows(addr, 1, hints).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len, 1, "undefined bytes are one-byte rows");
        assert!(rows[0].flags.is_undefined());
        assert!(!session.undefine_listing_items(addr, addr, hints).unwrap());

        session.undo().unwrap();
        assert_eq!(session.strings().unwrap().len(), 1);
        let edit = session.string_override_at(addr).unwrap().unwrap();
        assert!(!edit.hidden);
        assert_eq!(edit.text.as_deref(), Some("u keeps this text"));
        for offset in 0..5 {
            let byte = Address::new(addr.get() + offset);
            assert!(!session.flags_at(byte).unwrap().is_undefined());
        }
        assert_eq!(session.listing_rows(addr, 1, hints).unwrap().len(), 1);

        session.redo().unwrap();
        assert!(session.strings().unwrap().is_empty());
        assert!(session.flags_at(addr).unwrap().is_undefined());
    }

    /// `A` keeps a user string as `kind & STRING_KIND_USER`; `U` must remove that row
    /// too, and undo must return the user's creation rather than only a derived row.
    #[test]
    fn u_hides_user_created_strings_and_undo_restores_their_kind() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let Some(segment) = session
            .segments()
            .iter()
            .find(|segment| !segment.perm.is_executable() && segment.range.len() > 0x40)
            .cloned()
        else {
            return;
        };
        let addr = Address::new(segment.range.start.get() + 0x20);
        let range = AddressRange::new(addr, Address::new(addr.get() + 5));
        session
            .execute_batch(&[
                Command::DefineString {
                    addr,
                    len: 4,
                    enc: 1,
                },
                Command::SetCodeData {
                    range,
                    kind: CodeData::Data,
                },
            ])
            .unwrap();
        assert_eq!(session.strings().unwrap()[0].kind, STRING_KIND_USER);
        let hints = crate::ListingHints::default();

        assert!(session.undefine_listing_items(addr, addr, hints).unwrap());
        assert!(session.strings().unwrap().is_empty());
        assert!(session.flags_at(addr).unwrap().is_undefined());

        session.undo().unwrap();
        let strings = session.strings().unwrap();
        assert_eq!(strings.len(), 1);
        assert_eq!(strings[0].kind, STRING_KIND_USER);
        assert_eq!(session.flags_at(addr).unwrap().kind, CodeData::Data);
    }

    /// IDA's `A`: the user's own string item. It is user data — a re-analysis rewrite keeps
    /// it — it refuses to replace an extracted row, and one undo removes it.
    #[test]
    fn user_created_strings_survive_the_rewrite_and_undo() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let start = Address::new(session.entry_point().get() + 0x40);
        session
            .execute(Command::DefineString {
                addr: start,
                len: 4,
                enc: 1,
            })
            .unwrap();
        assert_eq!(session.strings().unwrap().len(), 1);
        assert_eq!(session.string_meta_at(start).unwrap(), Some((4, 1)));
        session.undo().unwrap();
        assert!(session.string_meta_at(start).unwrap().is_none());
        session.redo().unwrap();
        assert_eq!(session.string_meta_at(start).unwrap(), Some((4, 1)));

        // A deletion marker is cleared: the user asked for the item to be there.
        session
            .execute(Command::SetString {
                addr: start,
                text: None,
                hidden: true,
            })
            .unwrap();
        assert!(session.strings().unwrap().is_empty());

        // The analysis rewrite replaces derived rows only.
        session
            .replace_auto_strings(&[
                (start, 9, 1, 0),
                (Address::new(start.get() + 0x20), 6, 1, 0),
            ])
            .unwrap();
        assert_eq!(session.string_meta_at(start).unwrap(), Some((4, 1)));
        assert_eq!(session.strings().unwrap().len(), 1);

        // An extracted row is not the user's to replace: `A` restores it instead.
        let extracted = Address::new(start.get() + 0x20);
        let error = session
            .execute(Command::DefineString {
                addr: extracted,
                len: 2,
                enc: 1,
            })
            .unwrap_err();
        assert!(format!("{error}").contains("already defined"), "{error}");
    }

    /// `A` scans allowed bytes only on undefined input and the new item plus its
    /// byte classification undo as one step. Listing resolves the new row and name.
    #[test]
    fn make_string_item_scans_undefined_text_and_shares_one_undo_batch() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let Some((addr, body_len)) = find_ascii_run(&session, 4) else {
            return;
        };
        let hints = ListingHints::default();

        // Raw image bytes start as Unknown, not U's undefined state.
        assert_eq!(
            session.make_string_item(addr, None, hints).unwrap(),
            MakeStringOutcome::NotUndefined { addr }
        );
        assert!(session.strings().unwrap().is_empty());
        assert!(
            session.undo().unwrap().is_none(),
            "refusal adds no undo step"
        );

        let item_len = body_len as u64 + 1;
        mark_undefined(&mut session, addr, item_len);
        assert_eq!(
            session.make_string_item(addr, None, hints).unwrap(),
            MakeStringOutcome::Created {
                addr,
                len: body_len as u32,
            }
        );
        assert_eq!(
            session.string_meta_at(addr).unwrap(),
            Some((body_len as u32, 1))
        );
        assert_eq!(
            session.strings().unwrap()[0].kind,
            STRING_KIND_USER,
            "A creates a user item that re-analysis keeps"
        );
        for offset in 0..item_len {
            assert_eq!(
                session
                    .flags_at(Address::new(addr.get() + offset))
                    .unwrap()
                    .kind,
                CodeData::Data
            );
        }

        let strings = listing_strings(&session);
        let hints = ListingHints {
            strings: &strings,
            literals: &[],
        };
        let row = session.listing_rows(addr, 1, hints).unwrap();
        assert_eq!(row.len(), 1);
        assert_eq!(row[0].addr, addr);
        assert_eq!(row[0].mnemonic, "db");
        assert_eq!(row[0].flags.kind, CodeData::Data);
        assert!(row[0].operands.ends_with(",0"), "{:?}", row[0].operands);
        let name = row[0].name.as_deref().expect("A generates an auto name");
        assert!(name.starts_with('a') || name.starts_with("asc_"), "{name}");

        session.undo().unwrap();
        assert!(session.string_meta_at(addr).unwrap().is_none());
        assert!(session.flags_at(addr).unwrap().is_undefined());
        session.redo().unwrap();
        assert_eq!(
            session.string_meta_at(addr).unwrap(),
            Some((body_len as u32, 1))
        );
        assert_eq!(session.flags_at(addr).unwrap().kind, CodeData::Data);
    }

    /// A multi-row selection is the explicit extent. Selecting only the body is
    /// valid when the next byte is NUL; selecting through NUL is valid too, while
    /// a selection that stops before NUL or swallows it into the body is refused.
    #[test]
    fn make_string_item_selection_needs_an_undefined_nul_boundary() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let Some((addr, body_len)) = find_ascii_run(&session, 5) else {
            return;
        };
        let hints = ListingHints::default();
        mark_undefined(&mut session, addr, body_len as u64 + 1);

        let early_last = Address::new(addr.get() + 2);
        assert_eq!(
            session
                .make_string_item(addr, Some(early_last), hints)
                .unwrap(),
            MakeStringOutcome::NoTerminatedText { addr }
        );
        assert!(session.string_meta_at(addr).unwrap().is_none());

        let body_last = Address::new(addr.get() + body_len as u64 - 1);
        assert_eq!(
            session
                .make_string_item(addr, Some(body_last), hints)
                .unwrap(),
            MakeStringOutcome::Created {
                addr,
                len: body_len as u32,
            }
        );
        session.undo().unwrap();

        let terminator = Address::new(addr.get() + body_len as u64);
        assert_eq!(
            session
                .make_string_item(addr, Some(terminator), hints)
                .unwrap(),
            MakeStringOutcome::Created {
                addr,
                len: body_len as u32,
            }
        );
        session.undo().unwrap();

        // The first non-selected byte must also be Undefined: the terminator is
        // part of the item, even when it is outside the explicit body selection.
        session
            .execute(Command::SetCodeData {
                range: AddressRange::new(terminator, Address::new(terminator.get() + 1)),
                kind: CodeData::Unknown,
            })
            .unwrap();
        assert_eq!(
            session
                .make_string_item(addr, Some(body_last), hints)
                .unwrap(),
            MakeStringOutcome::NotUndefined { addr: terminator }
        );

        // Selecting past the NUL puts it inside the body, which no C string accepts.
        let after = Address::new(terminator.get() + 1);
        if session
            .read_bytes(after, 1)
            .is_ok_and(|bytes| bytes.len() == 1)
        {
            mark_undefined(&mut session, terminator, 1);
            mark_undefined(&mut session, after, 1);
            assert_eq!(
                session.make_string_item(addr, Some(after), hints).unwrap(),
                MakeStringOutcome::NoTerminatedText { addr }
            );
        }
    }

    /// Existing strings are not duplicated: visible ones are reported, hidden ones
    /// restored with their text override; interior or hidden overlaps are refused.
    #[test]
    fn make_string_item_restores_hidden_strings_and_refuses_overlap() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let Some((addr, body_len)) = find_ascii_run(&session, 4) else {
            return;
        };
        mark_undefined(&mut session, addr, body_len as u64 + 1);
        let hints = ListingHints::default();
        assert!(matches!(
            session.make_string_item(addr, None, hints).unwrap(),
            MakeStringOutcome::Created { .. }
        ));
        assert_eq!(
            session.make_string_item(addr, None, hints).unwrap(),
            MakeStringOutcome::AlreadyPresent { addr }
        );

        session
            .execute(Command::SetString {
                addr,
                text: Some("kept override".to_owned()),
                hidden: false,
            })
            .unwrap();
        let strings = listing_strings(&session);
        let hints = ListingHints {
            strings: &strings,
            literals: &[],
        };
        assert!(session.undefine_listing_items(addr, addr, hints).unwrap());
        assert!(session.strings().unwrap().is_empty());
        assert!(session.flags_at(addr).unwrap().is_undefined());

        // Pointing inside a U-hidden row must not create an overlapping user item.
        assert_eq!(
            session
                .make_string_item(Address::new(addr.get() + 1), None, hints)
                .unwrap(),
            MakeStringOutcome::OverlapsString { addr }
        );
        assert!(session.strings().unwrap().is_empty());

        assert_eq!(
            session.make_string_item(addr, None, hints).unwrap(),
            MakeStringOutcome::Restored { addr }
        );
        assert_eq!(
            session.string_override_at(addr).unwrap(),
            Some(StringOverride {
                text: Some("kept override".to_owned()),
                hidden: false,
            })
        );
        assert_eq!(session.flags_at(addr).unwrap().kind, CodeData::Data);

        // Undo restores the hidden row and the Undefined bytes as one batch.
        session.undo().unwrap();
        assert!(session.strings().unwrap().is_empty());
        assert!(session.flags_at(addr).unwrap().is_undefined());
        session.redo().unwrap();
        assert_eq!(session.strings().unwrap().len(), 1);
        assert_eq!(session.flags_at(addr).unwrap().kind, CodeData::Data);
    }

    /// A zero or an unclosed allowed run is not a C string and changes nothing.
    #[test]
    fn make_string_item_refuses_non_strings_without_editing() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let Some(nul) = find_mapped_byte(&session, 0) else {
            return;
        };
        mark_undefined(&mut session, nul, 1);
        assert_eq!(
            session
                .make_string_item(nul, None, ListingHints::default())
                .unwrap(),
            MakeStringOutcome::NoTerminatedText { addr: nul }
        );
        assert!(session.strings().unwrap().is_empty());
        assert!(session.string_meta_at(nul).unwrap().is_none());
    }

    #[test]
    fn stack_variable_names_roundtrip_undo_and_persist() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        session
            .execute(Command::DefineFunc {
                start: entry,
                end: Address::new(entry.get() + 0x20),
            })
            .unwrap();
        assert!(session.var_name(entry, -8).unwrap().is_none());

        session
            .execute(Command::RenameVar {
                func: entry,
                offset: -8,
                name: Some("buffer".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session.var_name(entry, -8).unwrap().as_deref(),
            Some("buffer")
        );
        assert_eq!(
            session
                .var_names(entry)
                .unwrap()
                .get(&-8)
                .map(String::as_str),
            Some("buffer")
        );

        // A generated-looking name would collide with the listing's own syntax.
        assert!(
            session
                .execute(Command::RenameVar {
                    func: entry,
                    offset: -8,
                    name: Some("var_8".to_owned()),
                })
                .is_err()
        );

        session.undo().unwrap();
        assert!(session.var_name(entry, -8).unwrap().is_none());
        session.redo().unwrap();
        assert_eq!(
            session.var_name(entry, -8).unwrap().as_deref(),
            Some("buffer")
        );

        let path = session.path().to_path_buf();
        drop(session);
        let mut reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened
                .var_names(entry)
                .unwrap()
                .get(&-8)
                .map(String::as_str),
            Some("buffer"),
            "the name is user data and survives a reopen"
        );

        reopened
            .execute(Command::RenameVar {
                func: entry,
                offset: -8,
                name: None,
            })
            .unwrap();
        assert!(reopened.var_name(entry, -8).unwrap().is_none());
    }

    #[test]
    fn local_variable_names_roundtrip_undo_and_persist() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        session
            .execute(Command::DefineFunc {
                start: entry,
                end: Address::new(entry.get() + 0x20),
            })
            .unwrap();
        assert!(session.local_var_name(entry, "v1").unwrap().is_none());

        session
            .execute(Command::RenameLocalVar {
                func: entry,
                original: "v1".to_owned(),
                name: Some("count".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session.local_var_name(entry, "v1").unwrap().as_deref(),
            Some("count")
        );
        assert_eq!(
            session
                .local_var_names(entry)
                .unwrap()
                .get("v1")
                .map(String::as_str),
            Some("count")
        );

        // New names follow the variable rules and must stay unique in the function.
        for bad in ["", "var_8", "arg2", "v2", "return"] {
            assert!(
                session
                    .execute(Command::RenameLocalVar {
                        func: entry,
                        original: "v2".to_owned(),
                        name: Some(bad.to_owned()),
                    })
                    .is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert!(
            session
                .execute(Command::RenameLocalVar {
                    func: entry,
                    original: "v2".to_owned(),
                    name: Some("count".to_owned()),
                })
                .is_err(),
            "two locals may not share one displayed name"
        );
        // Stack-slot names share the same namespace as recovered locals.
        session
            .execute(Command::RenameVar {
                func: entry,
                offset: 0x30,
                name: Some("buffer".to_owned()),
            })
            .unwrap();
        assert!(
            session
                .execute(Command::RenameLocalVar {
                    func: entry,
                    original: "v2".to_owned(),
                    name: Some("buffer".to_owned()),
                })
                .is_err()
        );
        assert!(
            session
                .execute(Command::RenameVar {
                    func: entry,
                    offset: 0x30,
                    name: Some("count".to_owned()),
                })
                .is_err()
        );

        // A second alias replaces the first on the same generated identifier.
        session
            .execute(Command::RenameLocalVar {
                func: entry,
                original: "v1".to_owned(),
                name: Some("total".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session
                .local_var_names(entry)
                .unwrap()
                .get("v1")
                .map(String::as_str),
            Some("total")
        );

        session.undo().unwrap();
        assert_eq!(
            session.local_var_name(entry, "v1").unwrap().as_deref(),
            Some("count")
        );
        session.undo().unwrap();
        assert_eq!(
            session.var_name(entry, 0x30).unwrap(),
            None,
            "the intervening stack rename is undone in order"
        );
        session.undo().unwrap();
        assert!(session.local_var_name(entry, "v1").unwrap().is_none());
        session.redo().unwrap();
        assert_eq!(
            session.local_var_name(entry, "v1").unwrap().as_deref(),
            Some("count")
        );

        let path = session.path().to_path_buf();
        drop(session);
        let mut reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened
                .local_var_names(entry)
                .unwrap()
                .get("v1")
                .map(String::as_str),
            Some("count"),
            "the alias is user data and survives a reopen"
        );
        reopened
            .execute(Command::RenameLocalVar {
                func: entry,
                original: "v1".to_owned(),
                name: None,
            })
            .unwrap();
        assert!(reopened.local_var_name(entry, "v1").unwrap().is_none());
    }

    #[test]
    fn chinese_variable_names_are_accepted_for_locals_and_stack_slots() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        session
            .execute(Command::DefineFunc {
                start: entry,
                end: Address::new(entry.get() + 0x20),
            })
            .unwrap();

        for name in ["计数", "总数2", "缓冲区_1", "参数"] {
            let original = if name == "总数2" { "v2" } else { "v1" };
            session
                .execute(Command::RenameLocalVar {
                    func: entry,
                    original: original.to_owned(),
                    name: Some(name.to_owned()),
                })
                .unwrap();
            assert_eq!(
                session.local_var_name(entry, original).unwrap().as_deref(),
                Some(name)
            );
        }
        // Unicode names share the same uniqueness namespace and still reject
        // invalid leading characters, whitespace, punctuation and reserved words.
        for bad in ["2计数", "计数 器", "计数-器", "计/数", "return", "var_缓冲"] {
            assert!(
                session
                    .execute(Command::RenameLocalVar {
                        func: entry,
                        original: "v3".to_owned(),
                        name: Some(bad.to_owned()),
                    })
                    .is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert!(
            session
                .execute(Command::RenameLocalVar {
                    func: entry,
                    original: "v3".to_owned(),
                    name: Some("总数2".to_owned()),
                })
                .is_err(),
            "another local already has that Unicode name"
        );

        session
            .execute(Command::RenameVar {
                func: entry,
                offset: 0x30,
                name: Some("缓冲区".to_owned()),
            })
            .unwrap();
        assert_eq!(
            session.var_name(entry, 0x30).unwrap().as_deref(),
            Some("缓冲区")
        );
        assert!(
            session
                .execute(Command::RenameLocalVar {
                    func: entry,
                    original: "v3".to_owned(),
                    name: Some("缓冲区".to_owned()),
                })
                .is_err(),
            "a local may not collide with a Unicode stack-slot name"
        );

        let path = session.path().to_path_buf();
        drop(session);
        let reopened = Session::open(&path).unwrap();
        assert_eq!(
            reopened.local_var_name(entry, "v1").unwrap().as_deref(),
            Some("参数")
        );
        assert_eq!(
            reopened.var_name(entry, 0x30).unwrap().as_deref(),
            Some("缓冲区")
        );
    }

    #[test]
    fn code_data_flags_roundtrip_with_undo() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        assert_eq!(session.flags_at(entry).unwrap(), Flags::UNKNOWN);

        let range = AddressRange::new(entry, Address::new(entry.get() + 4));
        session
            .execute(Command::SetCodeData {
                range,
                kind: CodeData::Code,
            })
            .unwrap();
        let flags = session.flags_at(entry).unwrap();
        assert!(flags.is_code() && flags.head);
        let tail = session.flags_at(Address::new(entry.get() + 1)).unwrap();
        assert!(tail.is_code() && !tail.head);

        session.undo().unwrap();
        assert_eq!(session.flags_at(entry).unwrap(), Flags::UNKNOWN);
        session.redo().unwrap();
        assert!(session.flags_at(entry).unwrap().is_code());
    }

    #[test]
    fn define_and_undefine_function() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        let end = Address::new(entry.get() + 0x10);
        session
            .execute(Command::DefineFunc { start: entry, end })
            .unwrap();
        assert_eq!(session.func_at(entry).unwrap(), Some(end));
        session.undo().unwrap();
        assert_eq!(session.func_at(entry).unwrap(), None);
        session.redo().unwrap();
        assert_eq!(session.func_at(entry).unwrap(), Some(end));
    }

    #[test]
    fn disasm_reflects_rename_and_comment() {
        let dir = TempDir::new().unwrap();
        let Some(mut session) = fixture(&dir) else {
            return;
        };
        let entry = session.entry_point();
        session
            .execute(Command::Rename {
                addr: entry,
                name: Some("entry_renamed".to_owned()),
            })
            .unwrap();
        session
            .execute(Command::SetComment {
                addr: entry,
                kind: CommentKind::Regular,
                text: Some("hello".to_owned()),
            })
            .unwrap();
        let lines = session.disasm(entry, 1).unwrap();
        assert_eq!(lines[0].name.as_deref(), Some("entry_renamed"));
        assert_eq!(lines[0].comment.as_deref(), Some("hello"));
    }

    #[test]
    fn cpp_export_names_are_demangled() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/build/cpp/corpus-cpp.dll");
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let dir = TempDir::new().unwrap();
        let project = dir.path().join("cpp.rcraft");
        let session = Session::create(&project, &bytes, &mut |_, _| {}, &|| false).unwrap();

        let mut demangled = Vec::new();
        for export in &session.image().exports {
            let Some(name) = export.name.as_deref() else {
                continue;
            };
            let va = Address::new(session.image().image_base.get() + u64::from(export.rva));
            if let Some(stored) = session.name_at(va).unwrap() {
                assert!(
                    !stored.starts_with('?'),
                    "export {name} was not demangled: {stored}"
                );
                demangled.push(stored);
            }
        }
        assert!(!demangled.is_empty(), "no export names were demangled");
        assert!(
            demangled
                .iter()
                .any(|name| name.contains("DemoTarget::get")),
            "DemoTarget::get missing: {demangled:?}"
        );
        // Overloads include parameter types so they stay distinguishable.
        let overloads: Vec<&String> = demangled
            .iter()
            .filter(|name| name.contains("overloaded"))
            .collect();
        assert!(overloads.len() >= 2, "{demangled:?}");
        assert_ne!(overloads[0], overloads[1]);
    }
}
