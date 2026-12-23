// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! User commands: the only way to mutate the program database.
//!
//! Every command is applied in one SQL transaction together with a journal record
//! that stores both the command and its inverse. Undo/redo replay those records, so
//! the journal is also the crash-recovery log for user edits.

use recraft_common::{Address, AddressRange, Error, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::flags::{CodeData, Flags, FlagsStore};
use crate::segments::Segment;
use crate::session::Session;
use crate::view::STRING_KIND_USER;

/// Name records created by the loader (entry point, exports, imports, ...) — not user edits.
pub const NAME_KIND_LOADER: i64 = 0;
/// Name records created by the user through [`Command::Rename`].
pub const NAME_KIND_USER: i64 = 1;
/// Name records produced by automatic analysis (e.g. `sub_140001000`); derived data.
pub const NAME_KIND_AUTO: i64 = 2;

/// Reserved words that can never be a symbol name: emitting one would make the
/// pseudo-code unparsable. C11/C17 keywords plus the C++ spellings the corpus and
/// real C++ samples can produce.
const RESERVED_NAMES: &[&str] = &[
    "auto",
    "break",
    "case",
    "char",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extern",
    "float",
    "for",
    "goto",
    "if",
    "inline",
    "int",
    "long",
    "register",
    "restrict",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "struct",
    "switch",
    "typedef",
    "union",
    "unsigned",
    "void",
    "volatile",
    "while",
    "_Alignas",
    "_Alignof",
    "_Atomic",
    "_Bool",
    "_Complex",
    "_Generic",
    "_Imaginary",
    "_Noreturn",
    "_Static_assert",
    "_Thread_local",
    "alignas",
    "alignof",
    "and",
    "and_eq",
    "asm",
    "bitand",
    "bitor",
    "bool",
    "catch",
    "class",
    "compl",
    "concept",
    "constexpr",
    "const_cast",
    "co_await",
    "co_return",
    "co_yield",
    "decltype",
    "delete",
    "dynamic_cast",
    "explicit",
    "export",
    "false",
    "friend",
    "mutable",
    "namespace",
    "new",
    "noexcept",
    "not",
    "not_eq",
    "nullptr",
    "operator",
    "or",
    "or_eq",
    "private",
    "protected",
    "public",
    "reinterpret_cast",
    "requires",
    "static_assert",
    "static_cast",
    "template",
    "this",
    "thread_local",
    "throw",
    "true",
    "try",
    "typeid",
    "typename",
    "using",
    "virtual",
    "wchar_t",
    "xor",
    "xor_eq",
];

/// Reject names that cannot be emitted as a C identifier.
fn validate_identifier(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::internal("symbol name must not be empty"));
    }
    if name.len() > 64 {
        return Err(Error::internal(format!(
            "symbol name is {} bytes; the limit is 64",
            name.len()
        )));
    }
    let mut chars = name.chars();
    let first = chars.next().expect("name checked non-empty");
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    {
        return Err(Error::internal(format!(
            "{name:?} is not a C identifier (use ASCII letters, digits and underscore)"
        )));
    }
    if RESERVED_NAMES.contains(&name) {
        return Err(Error::internal(format!(
            "{name:?} is a reserved word and cannot be a symbol name"
        )));
    }
    Ok(())
}

/// Validate a variable (stack slot or recovered local/parameter) name.
///
/// Unlike symbol names, which must stay portable ASCII C identifiers for the listing and
/// cross-references, pseudocode variables may use Unicode letters and digits: IDA-style
/// local renames arrive through the UI's IME input. The name still has to look like one
/// identifier (letters/underscore then letters/digits/underscore), must not be a C reserved
/// word, and must not shadow the generated slot/local syntax (`var_20`, `arg1`, `v1`).
fn validate_var_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::internal("variable name must not be empty"));
    }
    let count = name.chars().count();
    if count > 64 {
        return Err(Error::internal(format!(
            "variable name has {count} characters; the limit is 64"
        )));
    }
    let mut chars = name.chars();
    let first = chars.next().expect("name checked non-empty");
    if !(first.is_alphabetic() || first == '_')
        || !chars.all(|ch| ch.is_alphanumeric() || ch == '_')
    {
        return Err(Error::internal(format!(
            "{name:?} is not a valid variable name (use letters, digits and underscore; Unicode letters are allowed)"
        )));
    }
    if RESERVED_NAMES.contains(&name) {
        return Err(Error::internal(format!(
            "{name:?} is a reserved word and cannot be a variable name"
        )));
    }
    if ["var_", "sub_", "loc_", "arg"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        return Err(Error::internal(format!(
            "{name:?} looks like a generated symbol; use a plain C identifier"
        )));
    }
    // Recovered locals are named `v1`, `v2`, … by the decompiler. A user name with
    // the same shape would silently collide with a generated local on the next render.
    if let Some(digits) = name.strip_prefix('v')
        && !digits.is_empty()
        && digits.chars().all(|ch| ch.is_ascii_digit())
    {
        return Err(Error::internal(format!(
            "{name:?} looks like a generated local; use a plain C identifier"
        )));
    }
    Ok(())
}

/// Refuse a variable name already carried by another local of the same function.
///
/// Stack-slot names (`var`) and recovered-local aliases (`local_var`) share one
/// namespace in the pseudo-C body, so a name from one table must not shadow a
/// different variable in the other.
fn validate_var_name_unused(
    conn: &Connection,
    func: Address,
    name: &str,
    stack_offset: Option<i64>,
    local_original: Option<&str>,
) -> Result<()> {
    let stack_owner: Option<i64> = conn
        .query_row(
            "SELECT v.stack_off FROM var AS v JOIN func AS f ON f.id = v.func_id
             WHERE f.start = ?1 AND v.name = ?2",
            params![func.get() as i64, name],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    if let Some(owner) = stack_owner
        && stack_offset != Some(owner)
    {
        return Err(Error::internal(format!(
            "variable name {name:?} is already used by this function"
        )));
    }
    let local_owner: Option<String> = conn
        .query_row(
            "SELECT l.original FROM local_var AS l JOIN func AS f ON f.id = l.func_id
             WHERE f.start = ?1 AND l.name = ?2",
            params![func.get() as i64, name],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    if let Some(owner) = local_owner
        && local_original != Some(owner.as_str())
    {
        return Err(Error::internal(format!(
            "variable name {name:?} is already used by this function"
        )));
    }
    Ok(())
}

/// Validate a rename and refuse a name another address already owns.
///
/// Uniqueness is enforced in the database, not only in the AI reply parser: `ai apply`
/// reads proposals from JSON and the CLI `rename` command takes free text, so a
/// duplicate would otherwise reach the listing and make the disassembly ambiguous.
fn validate_rename(conn: &Connection, addr: Address, name: &str) -> Result<()> {
    validate_identifier(name)?;
    let owner: Option<i64> = conn
        .query_row(
            "SELECT addr FROM name WHERE text = ?1 AND addr <> ?2 LIMIT 1",
            params![name, addr.get() as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    if let Some(owner) = owner {
        return Err(Error::internal(format!(
            "name {name:?} is already used at {owner:#x}"
        )));
    }
    Ok(())
}

/// Which comment slot to address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommentKind {
    /// Shown on the instruction line.
    Regular = 0,
    /// Shown on every reference.
    Repeatable = 1,
    /// Shown above the instruction.
    Anterior = 2,
    /// Shown at the end of its line in the Decompile view. The pseudocode comment slot is
    /// kept apart from the disassembly comments, exactly like IDA keeps its two stores
    /// separate.
    Pseudo = 3,
}

impl CommentKind {
    #[inline]
    pub const fn as_i64(self) -> i64 {
        self as i64
    }

    #[inline]
    pub const fn from_i64(value: i64) -> Self {
        match value {
            1 => CommentKind::Repeatable,
            2 => CommentKind::Anterior,
            3 => CommentKind::Pseudo,
            _ => CommentKind::Regular,
        }
    }
}

/// One field of a user-defined struct layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructField {
    /// Byte offset from the start of the struct.
    pub offset: u64,
    pub name: String,
    /// C-ish field type: `u8`/`i8`/`u16`/`i16`/`u32`/`i32`/`u64`/`i64`/`f32`/`f64`/
    /// `ptr`/`char`/`wchar`.
    pub kind: String,
}

/// A user-defined struct layout (`Command::DefineStruct`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructDef {
    pub name: String,
    pub size: u64,
    /// Sorted by offset, unique.
    pub fields: Vec<StructField>,
}

impl StructDef {
    /// Validate identifier, size and field list; normalises field order.
    pub fn validate(mut self) -> Result<Self> {
        if self.name.is_empty()
            || !self.name.chars().enumerate().all(|(index, ch)| {
                ch == '_' || ch.is_ascii_alphanumeric() && (index > 0 || !ch.is_ascii_digit())
            })
        {
            return Err(Error::internal(format!(
                "invalid struct name: {:?}",
                self.name
            )));
        }
        if self.size == 0 {
            return Err(Error::internal("struct size must be positive"));
        }
        self.fields.sort_by_key(|field| field.offset);
        for pair in self.fields.windows(2) {
            if pair[0].offset == pair[1].offset {
                return Err(Error::internal(format!(
                    "duplicate field offset {:#x}",
                    pair[0].offset
                )));
            }
        }
        for field in &self.fields {
            if field.offset >= self.size {
                return Err(Error::internal(format!(
                    "field {:?} offset {:#x} outside struct size {:#x}",
                    field.name, field.offset, self.size
                )));
            }
            if field.name.is_empty() {
                return Err(Error::internal("empty struct field name"));
            }
            if !matches!(
                field.kind.as_str(),
                "u8" | "i8"
                    | "u16"
                    | "i16"
                    | "u32"
                    | "i32"
                    | "u64"
                    | "i64"
                    | "f32"
                    | "f64"
                    | "ptr"
                    | "char"
                    | "wchar"
            ) {
                return Err(Error::internal(format!(
                    "unsupported field type {:?} (use u8/i8/u16/i16/u32/i32/u64/i64/f32/f64/ptr/char/wchar)",
                    field.kind
                )));
            }
        }
        Ok(self)
    }

    pub fn field_at(&self, offset: u64) -> Option<&StructField> {
        self.fields.iter().find(|field| field.offset == offset)
    }
}

/// A mutation of the program database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    /// Set (`Some`) or delete (`None`) the name at `addr`.
    Rename { addr: Address, name: Option<String> },
    /// Set (`Some`) or delete (`None`) a comment.
    SetComment {
        addr: Address,
        kind: CommentKind,
        text: Option<String>,
    },
    /// Mark a range as code, data or undefined (IDA's `U`), or clear back to unknown so
    /// analysis decides again.
    SetCodeData { range: AddressRange, kind: CodeData },
    /// Internal: restore a previously captured set of per-byte flags (undo support).
    RestoreFlags { start: Address, flags: Vec<Flags> },
    /// Define a function at `start`.
    DefineFunc { start: Address, end: Address },
    /// Remove the function starting at `start`.
    UndefineFunc { start: Address },
    /// Set (`Some`) or delete (`None`) a user prototype (C declaration) for a function.
    SetPrototype { addr: Address, text: Option<String> },
    /// Define or replace a user struct layout.
    DefineStruct { def: StructDef },
    /// Internal: delete a user struct layout (undo support).
    DeleteStruct { name: String },
    /// Set (`Some`) or clear (`None`) the user's text for the extracted string at `addr`;
    /// `hidden` deletes it from the list instead. Clearing both restores the decoded text.
    SetString {
        addr: Address,
        text: Option<String>,
        hidden: bool,
    },
    /// Create a string item the user defined at `addr` (IDA's `A`). `len` is the text
    /// length in bytes without the terminator, `enc` the stored encoding. The row is marked
    /// as user data, so a re-analysis keeps it.
    DefineString { addr: Address, len: u32, enc: i64 },
    /// Internal: delete the user-created string at `addr` (undo support).
    DeleteString { addr: Address },
    /// Name (or clear) the stack variable at `offset` in the function at `func`. The L2 view
    /// prints the name instead of `var_<offset>`; clearing restores the generated slot name.
    RenameVar {
        func: Address,
        offset: i64,
        name: Option<String>,
    },
    /// Name (or clear) a recovered local / parameter (`v1`, `arg1`, …) in the function at
    /// `func`. `original` is the generated identifier the decompiler prints before any
    /// user alias; clearing restores it. L2 prints `name` instead of `original`.
    RenameLocalVar {
        func: Address,
        original: String,
        name: Option<String>,
    },
    /// Bind a struct layout to a function argument slot (`0` = first argument).
    ApplyType {
        func: Address,
        slot: u8,
        struct_name: Option<String>,
    },
}

impl Command {
    pub const fn name(&self) -> &'static str {
        match self {
            Command::Rename { .. } => "rename",
            Command::SetComment { .. } => "comment",
            Command::SetCodeData { .. } => "code_data",
            Command::RestoreFlags { .. } => "restore_flags",
            Command::DefineFunc { .. } => "define_func",
            Command::UndefineFunc { .. } => "undefine_func",
            Command::SetPrototype { .. } => "prototype",
            Command::SetString { .. } => "string",
            Command::DefineString { .. } => "define_string",
            Command::DeleteString { .. } => "delete_string",
            Command::RenameVar { .. } => "var",
            Command::RenameLocalVar { .. } => "local_var",
            Command::DefineStruct { .. } => "define_struct",
            Command::DeleteStruct { .. } => "delete_struct",
            Command::ApplyType { .. } => "apply_type",
        }
    }

    /// Ranges the UI should refresh after this command (or its inverse) is applied.
    pub fn effect(&self) -> Effect {
        let dirty = match self {
            Command::Rename { addr, .. }
            | Command::UndefineFunc { start: addr }
            | Command::SetPrototype { addr, .. }
            | Command::SetString { addr, .. }
            | Command::RenameVar { func: addr, .. }
            | Command::RenameLocalVar { func: addr, .. }
            | Command::ApplyType { func: addr, .. } => {
                vec![AddressRange::new(*addr, Address::new(addr.get() + 1))]
            }
            Command::SetComment { addr, .. } => {
                vec![AddressRange::new(*addr, Address::new(addr.get() + 1))]
            }
            Command::DefineString { addr, len, .. } => {
                // The item is the text plus its terminator; the extra byte covers UTF-16's
                // two-byte NUL without pulling the encoding vocabulary into this module.
                vec![AddressRange::new(
                    *addr,
                    Address::new(addr.get() + u64::from(*len) + 2),
                )]
            }
            Command::DeleteString { addr } => {
                vec![AddressRange::new(*addr, Address::new(addr.get() + 1))]
            }
            Command::SetCodeData { range, .. } => vec![*range],
            Command::RestoreFlags { start, flags } => vec![AddressRange::new(
                *start,
                Address::new(start.get() + flags.len() as u64),
            )],
            Command::DefineFunc { start, end } => vec![AddressRange::new(*start, *end)],
            Command::DefineStruct { .. } | Command::DeleteStruct { .. } => Vec::new(),
        };
        Effect { dirty }
    }

    /// Build the command that undoes `self`, based on the current database state.
    pub fn inverse(&self, session: &mut Session) -> Result<Command> {
        match self {
            Command::Rename { addr, .. } => Ok(Command::Rename {
                addr: *addr,
                name: session.name_at(*addr)?,
            }),
            Command::SetComment { addr, kind, .. } => Ok(Command::SetComment {
                addr: *addr,
                kind: *kind,
                text: session.comment_at(*addr, *kind)?,
            }),
            Command::SetPrototype { addr, .. } => Ok(Command::SetPrototype {
                addr: *addr,
                text: session.prototype_at(*addr)?,
            }),
            Command::SetString { addr, .. } => {
                let previous = session.string_override_at(*addr)?;
                Ok(Command::SetString {
                    addr: *addr,
                    text: previous.as_ref().and_then(|entry| entry.text.clone()),
                    hidden: previous.is_some_and(|entry| entry.hidden),
                })
            }
            Command::DefineString { addr, .. } => Ok(Command::DeleteString { addr: *addr }),
            Command::DeleteString { addr } => match session.string_meta_at(*addr)? {
                Some((len, enc)) => Ok(Command::DefineString {
                    addr: *addr,
                    len,
                    enc,
                }),
                None => Ok(Command::DeleteString { addr: *addr }),
            },
            Command::RenameVar { func, offset, .. } => Ok(Command::RenameVar {
                func: *func,
                offset: *offset,
                name: session.var_name(*func, *offset)?,
            }),
            Command::RenameLocalVar { func, original, .. } => Ok(Command::RenameLocalVar {
                func: *func,
                original: original.clone(),
                name: session.local_var_name(*func, original)?,
            }),
            Command::DefineStruct { def } => match session.struct_def(&def.name)? {
                Some(previous) => Ok(Command::DefineStruct { def: previous }),
                None => Ok(Command::DeleteStruct {
                    name: def.name.clone(),
                }),
            },
            Command::DeleteStruct { name } => match session.struct_def(name)? {
                Some(previous) => Ok(Command::DefineStruct { def: previous }),
                None => Ok(Command::DeleteStruct { name: name.clone() }),
            },
            Command::ApplyType { func, slot, .. } => Ok(Command::ApplyType {
                func: *func,
                slot: *slot,
                struct_name: session.arg_type(*func, *slot)?,
            }),
            Command::SetCodeData { range, .. } => {
                // One page max keeps the inverse small; UI commands are per-selection.
                if range.len() > crate::flags::PAGE_BYTES {
                    return Err(Error::internal(format!(
                        "code/data command range too large: {:#x} bytes",
                        range.len()
                    )));
                }
                Ok(Command::RestoreFlags {
                    start: range.start,
                    flags: session.snapshot_flags(*range)?,
                })
            }
            Command::RestoreFlags { start, flags } => Ok(Command::RestoreFlags {
                start: *start,
                flags: session.snapshot_flags(AddressRange::new(
                    *start,
                    Address::new(start.get() + flags.len() as u64),
                ))?,
            }),
            Command::DefineFunc { start, .. } => Ok(Command::UndefineFunc { start: *start }),
            Command::UndefineFunc { start } => match session.func_at(*start)? {
                Some(end) => Ok(Command::DefineFunc { start: *start, end }),
                None => Ok(Command::UndefineFunc { start: *start }),
            },
        }
    }
}

/// Ranges invalidated by a command.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Effect {
    pub dirty: Vec<AddressRange>,
}

/// What is stored in the journal for one command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalRecord {
    pub command: Command,
    pub inverse: Command,
}

/// Current value a command would overwrite, for optimistic concurrency checks.
///
/// The comparison runs inside the write transaction (see `Session::execute_guarded`), so a
/// concurrent editor cannot slip between the check and the change. Only user-visible fields
/// that the MCP write tools expose are covered; internal commands return an error.
pub(crate) fn current_value(conn: &Connection, command: &Command) -> Result<Option<String>> {
    match command {
        Command::Rename { addr, .. } => conn
            .query_row(
                "SELECT text FROM name WHERE addr = ?1",
                [addr.get() as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err),
        Command::SetComment { addr, kind, .. } => conn
            .query_row(
                "SELECT text FROM comment WHERE addr = ?1 AND kind = ?2",
                params![addr.get() as i64, kind.as_i64()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err),
        Command::SetPrototype { addr, .. } => conn
            .query_row(
                "SELECT text FROM prototype WHERE addr = ?1",
                [addr.get() as i64],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err),
        Command::ApplyType { func, slot, .. } => conn
            .query_row(
                "SELECT struct_name FROM func_arg_type WHERE func_addr = ?1 AND slot = ?2",
                params![func.get() as i64, i64::from(*slot)],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err),
        Command::DefineFunc { start, .. } => {
            let end: Option<i64> = conn
                .query_row(
                    "SELECT end FROM func WHERE start = ?1",
                    [start.get() as i64],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            Ok(end.map(|end| Address::new(end as u64).to_string()))
        }
        other => Err(Error::unsupported(format!(
            "{} has no conflict check",
            other.name()
        ))),
    }
}

/// Apply a command to the database. Must run inside the command's transaction.
pub(crate) fn apply(
    conn: &Connection,
    _segments: &[Segment],
    flags: &mut FlagsStore,
    command: &Command,
) -> Result<()> {
    match command {
        Command::Rename { addr, name } => match name {
            Some(name) => {
                validate_rename(conn, *addr, name)?;
                conn.execute(
                    "INSERT INTO name(addr, text, kind, flags) VALUES (?1, ?2, ?3, 0)
                     ON CONFLICT(addr) DO UPDATE SET text = excluded.text,
                                                    kind = excluded.kind",
                    params![addr.get() as i64, name, NAME_KIND_USER],
                )
                .map_err(db_err)?;
            }
            None => {
                conn.execute("DELETE FROM name WHERE addr = ?1", [addr.get() as i64])
                    .map_err(db_err)?;
            }
        },
        Command::SetComment { addr, kind, text } => match text {
            Some(text) => {
                conn.execute(
                    "INSERT INTO comment(addr, kind, text) VALUES (?1, ?2, ?3)
                     ON CONFLICT(addr, kind) DO UPDATE SET text = excluded.text",
                    params![addr.get() as i64, kind.as_i64(), text],
                )
                .map_err(db_err)?;
            }
            None => {
                conn.execute(
                    "DELETE FROM comment WHERE addr = ?1 AND kind = ?2",
                    params![addr.get() as i64, kind.as_i64()],
                )
                .map_err(db_err)?;
            }
        },
        Command::SetCodeData { range, kind } => {
            flags.fill(conn, range.start, range.len(), *kind)?;
        }
        Command::RestoreFlags {
            start,
            flags: values,
        } => {
            flags.write(conn, *start, values)?;
        }
        Command::DefineFunc { start, end } => {
            if end <= start {
                return Err(Error::internal("function end must be after start"));
            }
            conn.execute(
                "INSERT INTO func(start, end, flags, cc) VALUES (?1, ?2, 0, 0)
                 ON CONFLICT(start) DO UPDATE SET end = excluded.end",
                params![start.get() as i64, end.get() as i64],
            )
            .map_err(db_err)?;
        }
        Command::UndefineFunc { start } => {
            conn.execute("DELETE FROM func WHERE start = ?1", [start.get() as i64])
                .map_err(db_err)?;
        }
        Command::SetPrototype { addr, text } => match text {
            Some(text) => {
                conn.execute(
                    "INSERT INTO prototype(addr, text) VALUES (?1, ?2)
                     ON CONFLICT(addr) DO UPDATE SET text = excluded.text",
                    params![addr.get() as i64, text],
                )
                .map_err(db_err)?;
            }
            None => {
                conn.execute("DELETE FROM prototype WHERE addr = ?1", [addr.get() as i64])
                    .map_err(db_err)?;
            }
        },
        Command::DefineStruct { def } => {
            let def = def.clone().validate()?;
            conn.execute(
                "INSERT INTO user_struct(name, size) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET size = excluded.size",
                params![def.name, def.size as i64],
            )
            .map_err(db_err)?;
            conn.execute(
                "DELETE FROM user_struct_field WHERE struct_name = ?1",
                [def.name.as_str()],
            )
            .map_err(db_err)?;
            for field in &def.fields {
                conn.execute(
                    "INSERT INTO user_struct_field(struct_name, off, name, kind)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![def.name, field.offset as i64, field.name, field.kind],
                )
                .map_err(db_err)?;
            }
        }
        Command::DeleteStruct { name } => {
            conn.execute("DELETE FROM user_struct WHERE name = ?1", [name.as_str()])
                .map_err(db_err)?;
            conn.execute(
                "DELETE FROM user_struct_field WHERE struct_name = ?1",
                [name.as_str()],
            )
            .map_err(db_err)?;
            conn.execute(
                "DELETE FROM func_arg_type WHERE struct_name = ?1",
                [name.as_str()],
            )
            .map_err(db_err)?;
        }
        Command::SetString { addr, text, hidden } => {
            if text.as_ref().is_some_and(|text| text.len() > 64 * 1024) {
                return Err(Error::internal("string override is too long (64 KiB max)"));
            }
            if text.is_none() && !hidden {
                conn.execute(
                    "DELETE FROM string_override WHERE addr = ?1",
                    [addr.get() as i64],
                )
                .map_err(db_err)?;
            } else {
                conn.execute(
                    "INSERT INTO string_override(addr, text, hidden) VALUES (?1, ?2, ?3)
                     ON CONFLICT(addr) DO UPDATE SET text = excluded.text,
                                                    hidden = excluded.hidden",
                    params![addr.get() as i64, text, i64::from(*hidden)],
                )
                .map_err(db_err)?;
            }
        }
        Command::DefineString { addr, len, enc } => {
            let size = i64::from(*len);
            if size <= 0 || size > 64 * 1024 {
                return Err(Error::internal(format!(
                    "string length {size} is out of range"
                )));
            }
            // An extracted row belongs to analysis; `A` restores it (by clearing the
            // deletion marker) instead of replacing it with a user copy.
            let existing: Option<i64> = conn
                .query_row(
                    "SELECT kind FROM string WHERE addr = ?1",
                    [addr.get() as i64],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            if existing.is_some_and(|kind| kind & STRING_KIND_USER == 0) {
                return Err(Error::internal(format!(
                    "a string is already defined at {:#x}",
                    addr.get()
                )));
            }
            conn.execute(
                "INSERT INTO string(addr, len, enc, kind) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(addr) DO UPDATE SET len = excluded.len, enc = excluded.enc,
                                                kind = excluded.kind",
                params![addr.get() as i64, size, *enc, STRING_KIND_USER],
            )
            .map_err(db_err)?;
            // A deletion marker would keep the new item out of every list.
            conn.execute(
                "UPDATE string_override SET hidden = 0 WHERE addr = ?1",
                [addr.get() as i64],
            )
            .map_err(db_err)?;
        }
        Command::DeleteString { addr } => {
            conn.execute(
                "DELETE FROM string WHERE addr = ?1 AND (kind & ?2) != 0",
                params![addr.get() as i64, STRING_KIND_USER],
            )
            .map_err(db_err)?;
        }
        Command::RenameVar { func, offset, name } => {
            let function_id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM func WHERE start = ?1",
                    [func.get() as i64],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            let Some(function_id) = function_id else {
                return Err(Error::internal(format!(
                    "no function starts at {:#x}",
                    func.get()
                )));
            };
            match name {
                Some(name) => {
                    validate_var_name(name)?;
                    validate_var_name_unused(conn, *func, name, Some(*offset), None)?;
                    conn.execute(
                        "INSERT INTO var(func_id, stack_off, name, type_id, kind)
                         VALUES (?1, ?2, ?3, 0, 0)
                         ON CONFLICT(func_id, stack_off) DO UPDATE SET name = excluded.name",
                        params![function_id, offset, name],
                    )
                    .map_err(db_err)?;
                }
                None => {
                    conn.execute(
                        "DELETE FROM var WHERE func_id = ?1 AND stack_off = ?2",
                        params![function_id, offset],
                    )
                    .map_err(db_err)?;
                }
            }
        }
        Command::RenameLocalVar {
            func,
            original,
            name,
        } => {
            let function_id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM func WHERE start = ?1",
                    [func.get() as i64],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            let Some(function_id) = function_id else {
                return Err(Error::internal(format!(
                    "no function starts at {:#x}",
                    func.get()
                )));
            };
            match name {
                Some(name) => {
                    validate_var_name(name)?;
                    validate_var_name_unused(conn, *func, name, None, Some(original))?;
                    conn.execute(
                        "INSERT INTO local_var(func_id, original, name)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(func_id, original) DO UPDATE SET name = excluded.name",
                        params![function_id, original, name],
                    )
                    .map_err(db_err)?;
                }
                None => {
                    conn.execute(
                        "DELETE FROM local_var WHERE func_id = ?1 AND original = ?2",
                        params![function_id, original],
                    )
                    .map_err(db_err)?;
                }
            }
        }
        Command::ApplyType {
            func,
            slot,
            struct_name,
        } => match struct_name {
            Some(struct_name) => {
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM user_struct WHERE name = ?1)",
                        [struct_name.as_str()],
                        |row| row.get(0),
                    )
                    .map_err(db_err)?;
                if !exists {
                    return Err(Error::internal(format!(
                        "unknown struct type {struct_name:?}; define it first"
                    )));
                }
                conn.execute(
                    "INSERT INTO func_arg_type(func_addr, slot, struct_name)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(func_addr, slot) DO UPDATE SET struct_name = excluded.struct_name",
                    params![func.get() as i64, *slot as i64, struct_name],
                )
                .map_err(db_err)?;
            }
            None => {
                conn.execute(
                    "DELETE FROM func_arg_type WHERE func_addr = ?1 AND slot = ?2",
                    params![func.get() as i64, *slot as i64],
                )
                .map_err(db_err)?;
            }
        },
    }
    Ok(())
}

/// Sequence, batch and payload of the oldest undone journal record.
type FirstUndoneRecord = (i64, Option<i64>, Vec<u8>);

/// Read the oldest undone journal record for redo.
pub(crate) fn first_undone_record(conn: &Connection) -> Result<Option<FirstUndoneRecord>> {
    conn.query_row(
        "SELECT seq, batch, payload FROM journal WHERE undone = 1 ORDER BY seq ASC LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(db_err)
}

/// Every still-undone record of one batch in original application order.
pub(crate) fn undone_batch_records(conn: &Connection, batch: i64) -> Result<Vec<(i64, Vec<u8>)>> {
    let mut statement = conn
        .prepare("SELECT seq, payload FROM journal WHERE batch = ?1 AND undone = 1 ORDER BY seq")
        .map_err(db_err)?;
    let rows = statement
        .query_map([batch], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(db_err)?;
    rows.map(|row| row.map_err(db_err)).collect()
}

pub(crate) fn db_err(error: rusqlite::Error) -> Error {
    Error::storage(error.to_string())
}
