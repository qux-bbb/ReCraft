# ReCraft

<img src="assets/recraft.png" width="96" align="right" alt="ReCraft application icon: a letter R above a cyan scan line">

[简体中文](README.md) | **English**

> **Status: 0.3.0 (technical preview) is out** — everything after 0.2.0 (IDA-style lists,
> graph and data views, row building moved into the core so the CLI and MCP print the same
> listing, variable position comments, the shell context-menu verb) is in one release; build
> artifacts are on [Releases](https://github.com/qux-bbb/ReCraft/releases). Import/analyze PE32/PE32+ and
> ELF32/ELF64 (x64 + Win32 + i386 + x86-64), structured pseudo-C with signatures/ABI/types, rename/comment/prototype/
> struct-type/stack-variable/string writes through a journaled command bus with undo, an MCP server
> (read-only by default, `--write` enables the write tools), and provider-backed AI (one
> read-only analysis agent shared by the GUI sidebar and `ai ask`, plus selection-aware
> questions), 43 built-in CRT signatures and editable English/Chinese system prompts.
> Quality gates: corpus semantic coverage **97.4%**, structured rate **100%**; notepad
> **99.6%** coverage and **97.6%** structured (494/506); crackme **92.9%** (460/495),
> Go **91.9%** (2,998/3,261); 1 GiB
> sample: import ~4 s, analyze ~0.3 s, peak 5.6 MiB (debug). The builds are not code-signed
> (SmartScreen will warn) — verify them against `SHA256SUMS.txt`. See
> [`docs/M4.md`](docs/M4.md) for the preview checklist and [`docs/FAQ.md`](docs/FAQ.md).

ReCraft is an AI-native reverse-engineering platform: a native desktop app that disassembles
and decompiles PE32/PE32+, ELF32/ELF64 and ARM64 (AArch64) binaries, with an MCP server and
LLM assistance built in from day one.

It is an independent, clean-room implementation. It is **not** affiliated with Hex-Rays or
IDA Pro, and does not use IDA's SDK, database format, or signature libraries.

## Why ReCraft

- **Native, not Electron**: Rust + egui desktop app; no webview, no Python runtime.
- **Decompiler in the open**: LIR → SSA-lite → structured pseudo-C; every token maps back
  to an instruction address; golden snapshots guard every change.
- **AI that reads, never silently writes**: the agent only has read-only tools; the names and
  comments it suggests are prose, and writes go through the same journaled command bus as
  manual edits (undoable).
- **AI needs a configured provider**: the analysis agent calls the model you configure, with
  prompts redacted + budgeted and no result cache.
- **MCP-native**: OpenCode and other agents can query functions, pseudocode, xrefs,
  strings, imports and call graphs through an MCP server; `--write` also renames, comments
  and sets prototypes, each step undoable.
- **Honest engineering**: documented limitations, measured quality gates, reproducible
  corpus (MSVC, no CRT, linker map as ground truth).

| | ReCraft | IDA Pro | Ghidra |
|---|---|---|---|
| Price / license | AGPL-3.0-only | commercial | Apache-2.0 |
| UI | native Rust/egui | native | Java/Swing |
| Decompiler | self-built (readable, not compilable) | Hex-Rays (mature) | mature |
| MCP / AI assist | built in (provider-backed) | plugins/add-ons | plugins |
| 1 GiB sample gate | ✅ automated | ✅ | ✅ |
| IDA plugin ecosystem | ❌ | ✅ | ❌ |

## Installing (from a Release)

The release page ships two packages (Windows x64, unsigned preview) plus a checksum file:
**setup.exe installer** (recommended) and **portable zip**. (Releases up to 0.3.0 still ship the
MSI; the setup.exe described here is produced by the next packaging/release. See "Packaging"
below.)

1. **Open [Releases](https://github.com/qux-bbb/ReCraft/releases/latest)** and pick the newest
   version (currently `v0.3.0`) from the Assets list.
2. **Download what you need** (both packages contain the GUI and `recraft-cli.exe`; there is no
   standalone exe asset):
   - `recraft-v0.3.0-windows-x64-setup.exe` (~14.9 MiB) — Inno Setup installer for
     `%ProgramFiles%\ReCraft`; one setup carries both the Simplified Chinese and English wizards and
     lets you choose the install folder, PATH, desktop shortcut and context-menu entry;
   - `recraft-v0.3.0-windows-x64.zip` (~17.9 MiB) — unzip and run; no registry writes, no admin;
   - `SHA256SUMS.txt` — SHA-256 for both packages; verify before running anything.
3. **Verify the download**:
   ```powershell
   Get-FileHash .\recraft-v0.3.0-windows-x64-setup.exe -Algorithm SHA256
   # compare with the matching line in SHA256SUMS.txt; if it differs, do not run it
   ```
4. **Install** (pick one):
   - **setup.exe**: double-click → on the SmartScreen prompt **More info → Run anyway** → accept the
     one UAC prompt → **Select Language** (preselected from the system UI language) → Welcome →
     **Select Destination Location** (default `%ProgramFiles%\ReCraft`) → **Select Additional
     Tasks** (PATH / desktop shortcut / context menu, all checked) → install → the finish page can
     launch it.
   - **zip**: unzip anywhere (e.g. `D:\Tools\ReCraft`) and run `recraft.exe`; the CLI is the
     `recraft-cli.exe` next to it — add that folder to PATH yourself if you want it everywhere.
5. **Verify the install**: the Start menu shows a **ReCraft** folder with **ReCraft** and
   **ReCraft CLI**; check the version in a terminal:
   ```powershell
   recraft-cli --version   # only on PATH if you kept that option; otherwise use the full path
   ```
   The zip build just runs `recraft.exe` from the unzipped folder. Both accept a PE/ELF sample
   dragged onto the window (the context menu only comes with the installer).
6. **Uninstall**: Settings → Apps → Installed apps → ReCraft → Uninstall (silent:
   `"%ProgramFiles%\ReCraft\unins000.exe" /VERYSILENT`; for the zip, delete the folder). Uninstall
   removes the install folder, Start-menu/desktop shortcuts, the PATH entry and the HKLM
   registrations, but **leaves** `%LOCALAPPDATA%\ReCraft` (`layout.json` layout/theme and
   `recent.txt`); delete that folder by hand for a clean slate.

> **Upgrading from the old MSI**: releases up to 0.3.0 shipped a WiX MSI. Uninstall it from
> Installed apps before running this setup; the two use separate uninstall registrations and setup
> does not take over the old MSI. Uninstalling first avoids two overlapping registrations.

The wizard's **Select Additional Tasks** page has three check boxes, all optional:

- **Add recraft-cli to the system PATH** (checked by default) — makes `recraft-cli` runnable in any
  terminal; clear it to leave the machine PATH alone. For silent installs use
  `/TASKS="addtopath,desktopicon,contextmenu"` to select tasks, `/TASKS=""` for none, or
  `/MERGETASKS="!addtopath"` to clear just PATH.
- **Create a desktop shortcut** (checked by default) — puts a ReCraft icon on the desktop; clear it
  to skip it. The Start-menu shortcuts are always created.
- **Add "Open with ReCraft" to the file context menu** (checked by default) — right-clicking any
  file in Explorer adds **Open with ReCraft**, which opens the PE/ELF sample or `.rcraft` project
  straight away; clear it to skip the entry. On Windows 11 the classic entry is under **Show more
  options** (Shift+F10).

Without the PATH option the CLI is still reachable: the Start menu's **ReCraft CLI** entry opens a
prompt in the install folder, and `recraft-cli.exe` is registered under App Paths like the GUI, so
`Win+R` → `recraft-cli` works. The installer also registers ReCraft in Settings → Default apps
(Capabilities/RegisteredApplications); the final `.rcraft` default is still the user's choice.

Preview builds are **not code-signed** (a deliberate decision; see
[`docs/RELEASE.md`](docs/RELEASE.md)), so SmartScreen shows "Unknown publisher" — bypass it as in
step 4; `SHA256SUMS.txt` is the integrity reference.

The installer is **multilingual**: it opens with a language selection (Simplified Chinese / English,
preselected from the system UI language) and one `setup.exe` carries both; silent installs pin one
with `/LANG=chinesesimplified` or `/LANG=english`. The wizard strings and language files live in
`packaging/inno/` (the Chinese translation is
`packaging/inno/languages/ChineseSimplified.isl`), and packaging no longer needs a per-language
rebuild.

## Documents

[`docs/README.md`](docs/README.md) indexes all design/milestone docs; start with
[`docs/DESIGN.md`](docs/DESIGN.md), then [`docs/FAQ.md`](docs/FAQ.md) and
[`docs/ROADMAP.md`](docs/ROADMAP.md). The icon concept and usage rules are documented in
[`docs/ICON.md`](docs/ICON.md).

## Goals (v1)

- **PE x64 + Win32 x86 + ELF32/ELF64 (i386 / x86-64)** static analysis. ARM64 / firmware later.
- **Self-built decompiler** (LIR → SSA → structured C-like pseudocode). Readable output,
  not guaranteed compilable — every token maps back to its instruction address.
- **Scales to 1 GB samples**, stays interactive (paged storage, background analysis).
- **Malware-triage first**: strings, imports, cross-references, API behaviour tagging,
  "find `main`", "follow the network callback".
- **MCP-native AI**: one read-only **analysis agent** (the same implementation in the GUI
  sidebar and `recraft-cli ai ask`); the model calls 13 query tools itself and answers. It never
  writes — renames/comments still go through manual edits or the MCP write tools.
- **Native egui UI**, dense IDA-like layout, modern look, Simplified Chinese by default
  (switchable to English)
  (Fluent `.ftl` resources under `crates/recraft-ui/locales/`).

## Architecture

Headless core + command bus + MCP server + native UI client. See
[`docs/DESIGN.md`](docs/DESIGN.md) for the full design.

```mermaid
flowchart TB
    subgraph storage
        fmt[recraft-format<br/>PE32/PE32+] --> st[recraft-storage<br/>SQLite + journal]
        dec[recraft-decode<br/>iced-x86] --> ir[recraft-ir<br/>LIR lift]
    end
    st --> core[recraft-core<br/>Session / Command bus / undo]
    ir --> core
    core --> ana[recraft-analysis<br/>CFG / xrefs / strings / symbols]
    core --> dc[recraft-decompile<br/>L1 structure / L2 types]
    ana --> dc
    dc --> app[recraft-app]
    core --> app
    core --> q[recraft-query<br/>shared read tools]
    dc --> q
    app --> cli[recraft-cli]
    app --> ui[recraft-ui<br/>egui/Glow]
    app --> mcp[recraft-mcp<br/>stdio JSON-RPC]
    app --> ai[recraft-ai<br/>explain / proposals / providers]
    q --> mcp
    q --> ai
    ai --> cli
    ai --> ui
```

All writes (rename/comment/prototype/apply_type) go through `recraft-core`'s journaled
command bus; analysis output lives in derived tables and can be rebuilt at any time. The
`recraft-app` node in the diagram is the planned orchestration layer (currently a skeleton);
the CLI and UI use `recraft-core`, `recraft-analysis` and `recraft-decompile` directly.

## Building

Requires Rust **1.85+** (stable). No other toolchain is needed on Windows.

```powershell
cargo build --workspace
cargo test --workspace
```

Run the desktop app against a project (or drag a PE file onto its window):

```powershell
cargo run -p recraft-ui -- path\to\sample.rcraft
```

The build produces `target\debug\recraft.exe` (desktop GUI) and
`target\debug\recraft-cli.exe` (command line; the cargo package names stay
`recraft-ui` / `recraft-cli`).

### gpui-kit preview (experimental, ADR-016)

The UI is being ported from egui to [gpui-kit](https://gpui-kit.com/). Both
builds coexist: `recraft.exe` is still the egui product, and the migration
progress lives in
[`docs/adr/ADR-016-gpui-kit-migration.md`](docs/adr/ADR-016-gpui-kit-migration.md).
The preview is a separate workspace and stays out of the product workspace and
CI:

```powershell
cargo build --manifest-path crates/recraft-ui-gpui/Cargo.toml
.\crates\recraft-ui-gpui\target\debug\recraft-gpui.exe path\to\sample.rcraft
```

It already has: the disassembly listing (virtualized variable-height rows,
per-token colouring, drag selection and `Ctrl+C`, `Shift+wheel` horizontal
scroll), pseudo-C, functions/strings/names/segments/imports/exports/output
panes, the xref window (`X` / `Ctrl+J`), `G`/`N`/`;` quick input, the `Ctrl+P`
command palette, a graph view (layered layout, wheel pan, `Ctrl+wheel` zoom),
hex, the AI sidebar and the MCP panel. It also accepts dropped executables and
projects, re-analyses from the Options menu, edits/hides/marks strings, toggles
listing and pseudocode with Tab, and zooms the whole UI with
`Ctrl+=`/`Ctrl+-`/`Ctrl+0`. Window size, zoom, language and the dock layout all
persist in `%LOCALAPPDATA%\ReCraft\gpui-state.json`. Feature parity is tracked in
[ADR-017](docs/adr/ADR-017-gpui-parity-checklist.md) and presentation in
[ADR-018](docs/adr/ADR-018-gpui-presentation-parity.md); `recraft.exe` (egui) is
still the default and switching needs a separate decision.

Package the preview separately from the product installer (its own AppId, install
folder and registry root, so both can coexist):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package-gpui.ps1
#   → dist/recraft-gpui-v0.3.0-windows-x64.zip
#   → dist/recraft-gpui-v0.3.0-windows-x64-setup.exe
#   → dist/SHA256SUMS-gpui.txt
```

The preview installer is also Inno Setup: it selects Simplified Chinese/English on
startup, lets you choose the install folder, and offers an optional desktop shortcut
and `.rcraft` context-menu verb. The preview is GUI-only (no `recraft-cli`), so there
is no PATH option; it registers itself as an "Open with" handler (OpenWithProgids /
Default apps capability) without taking over the product's `.rcraft` default handler.
Inno Setup 6.3+ is detected the same way as for the product installer;
`-NoInstaller` produces the zip only, CI uses `-RequireInstaller`, and
`scripts/verify-gpui-setup.ps1` checks install/uninstall.


First import a binary from the command line (read-only commands such as `strings`,
`funcs`, `decompile`, `search` or `callgraph` also accept a PE path directly and
auto-analyze it into a temporary project):

```powershell
cargo run -p recraft-cli -- analyze C:\Windows\System32\notepad.exe --out notepad.rcraft
cargo run -p recraft-cli -- import C:\Windows\System32\notepad.exe -o notepad.rcraft
cargo run -p recraft-cli -- disasm notepad.rcraft --count 40
cargo run -p recraft-cli -- decompile notepad.rcraft --addr entry
cargo run -p recraft-cli -- decompile notepad.rcraft --addr entry --structured
cargo run -p recraft-cli -- decompile notepad.rcraft --addr entry --l2
cargo run -p recraft-cli -- analyze notepad.rcraft
cargo run -p recraft-cli -- strings notepad.rcraft
cargo run -p recraft-cli -- xrefs notepad.rcraft --addr entry
cargo run -p recraft-cli -- imports notepad.rcraft
cargo run -p recraft-cli -- search notepad.rcraft --bytes "4d5a" --limit 5
cargo run -p recraft-cli -- search notepad.rcraft --string "This program"
cargo run -p recraft-cli -- callgraph notepad.rcraft --json
cargo run -p recraft-cli -- batch notepad.rcraft --script batch.json --dry-run
cargo run -p recraft-cli -- eval C:\Windows\System32\kernel32.dll
cargo run -p recraft-cli -- metrics notepad.rcraft --list
cargo run -p recraft-cli -- lint notepad.rcraft --level l1
cargo run -p recraft-cli -- golden notepad.rcraft --dir golden-out --check
cargo run -p recraft-cli -- export-pseudo notepad.rcraft --dir pseudo-out --only-unstructured
```

The analysis corpus is built with MSVC (no CRT) and doubles as a regression benchmark
where exports + `.pdata` are ground truth:

```powershell
.\corpus\build.ps1
cargo run -p recraft-cli -- eval .\corpus\build\x64\corpus.exe
# Linker map: ground truth for every function, including non-exported helpers.
cargo run -p recraft-cli -- eval .\corpus\build\x64\corpus.exe --map .\corpus\build\x64\corpus.map
```

A Go sample validates runtime symbol recovery (kept `pclntab`):

```powershell
.\corpus\build-go.ps1
cargo run -p recraft-cli -- import .\corpus\build\go\corpus-go.exe -o go.rcraft
cargo run -p recraft-cli -- analyze go.rcraft
cargo run -p recraft-cli -- funcs go.rcraft    # main.main, runtime.*, ...
```

A C++ sample validates symbol demangling:

```powershell
.\corpus\build-cpp.ps1
cargo run -p recraft-cli -- import .\corpus\build\cpp\corpus-cpp.dll -o cpp.rcraft
cargo run -p recraft-cli -- analyze cpp.rcraft
cargo run -p recraft-cli -- funcs cpp.rcraft   # recraft::DemoTarget::get(void) const, ...
cargo run -p recraft-cli -- demangle "?overloaded@recraft@@YAHH@Z"
```

A Rust sample covers the shapes only a Rust binary has (panic/unwind, vtable dispatch,
closure environments, the `core::fmt` monomorphizations behind `format!`, one generic
instantiated twice) and legacy-name demangling:

```powershell
.\corpus\build-rust.ps1
cargo run -p recraft-cli -- import .\corpus\build\rust\corpus-rust.dll -o rust.rcraft
cargo run -p recraft-cli -- analyze rust.rcraft
cargo run -p recraft-cli -- funcs rust.rcraft   # rust_add_leaf, rust_entry, rust_shapes, ...
```

The Windows build is a `cdylib` (a PE image can only take names from its export table);
`bash corpus/build-linux.sh` additionally emits `libcorpus-rust.so` with `.symtab`, so
legacy `corpus_rust::…` names go through `rustc_demangle` (hash suffix dropped), guarded
by `the_rust_elf_corpus_demangles_legacy_names`.

The real-world CTF crackme lives in `corpus\real\crackme\` as source plus build scripts:
`build.ps1` reproduces the case binary (same SHA-256 as `docs\cases\crackme_win_x64.md`) with
MSVC, and `build-linux.sh` compiles the same source into a Linux ELF PIE for the ELF front
end. Binaries, maps and `.rcraft` projects stay build products and are never committed.

The fixture's tests are `cargo test -p recraft-decompile --lib real_crackme`: the PE build
gets the 160-function lint (L1+L2) plus its snapshots, the ELF build the full lint and
structured/coverage floors (plus local `tests/golden/crackme-elf/` snapshots when present).
Both **skip when the build product is missing** — a clean checkout, and Windows CI, skip
them silently; add `-- --nocapture` to see the `skipping: … not found` hint and the build
command that would run it.

### Packaging

```powershell
# release build + green zip + SHA256SUMS (no installer)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1 -NoInstaller
#   → dist/recraft-v0.3.0-windows-x64.zip, dist/ReCraft-0.3.0/, dist/SHA256SUMS.txt

# also builds setup.exe when Inno Setup 6.3+ is found
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
#   → dist/recraft-v0.3.0-windows-x64-setup.exe
#     (Inno Setup 6, per-machine to %ProgramFiles%\ReCraft, one UAC prompt)

# installer: static structure + payload + install/uninstall (elevated)
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/verify-setup.ps1
```

The installer is built with Inno Setup 6.3+; `scripts/package.ps1` finds `ISCC.exe` on PATH, through
`INNO_SETUP_HOME`, or in the normal install folder (install it with
`winget install JRSoftware.InnoSetup` or from https://jrsoftware.org/isdl.php). Machines without
Inno Setup pass `-NoInstaller` and get the zip only; CI uses `-RequireInstaller`. See
[`docs/RELEASE.md`](docs/RELEASE.md) for the release checklist; CI uploads the zip (package job),
setup.exe (installer job) and checksums as artifacts.

### Installing

Which package to grab, verification, wizard options and uninstall are in
[Installing (from a Release)](#installing-from-a-release) above.

### Demo

```powershell
# 9-step CLI walkthrough, then open the GUI
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/demo.ps1 -Keep
```

The full 10-minute script (CLI + GUI + MCP client + local LLM) is in
[`docs/DEMO.md`](docs/DEMO.md).

The UI binary renders with OpenGL (Glow); wgpu/DX12 crashed on an Intel UHD driver
during the spike, see [`docs/adr/ADR-002-ui-framework.md`](docs/adr/ADR-002-ui-framework.md).

### MCP server

Model Context Protocol tools over stdio (read-only by default; `--write` adds the
journaled write tools): `list_functions`, `get_disassembly`, `get_pseudocode` (L0/L1/L2),
`xrefs_to/from`, `list_strings`, `list_imports`, `list_exports`, `get_metadata`,
`callgraph`, `search_bytes`, `function_summary`, `find_api_callers`, plus project
resources; `--write` adds `rename`/`set_comment`/`set_prototype`/`apply_type`/
`define_function`/`define_struct`/`batch`/`undo`. The server is not tied to one project:
`open_program` imports a PE/ELF on the spot (the database defaults to
`%LOCALAPPDATA%\ReCraft\projects`), `list_instances`/`use_instance` switch between open
samples, and `save_project` writes a copy of the project file.

```powershell
cargo run -p recraft-cli -- serve-mcp notepad.rcraft   # open one project up front
cargo run -p recraft-cli -- serve-mcp                  # empty registry; open_program fills it
# newline-delimited JSON-RPC 2.0 on stdin/stdout; see docs/MCP.md
```

### AI assist

One feature only: the **analysis agent**. The model calls read-only tools itself — functions,
pseudo-C, xrefs, strings, API callers — and answers. The GUI sidebar and the CLI run the same
implementation, tools and budget:

```powershell
cargo run -p recraft-cli -- ai ask notepad.rcraft "which functions touch the registry?"
cargo run -p recraft-cli -- ai ask notepad.rcraft "who parses the command line?" --json
cargo run -p recraft-cli -- ai provider        # resolved provider settings, never secrets
```

Configure a provider once in the sidebar's ⚙ (endpoint / model / API-key, persisted to
`%LOCALAPPDATA%\ReCraft\ai-settings.json`). The agent is read-only; renames/comments still go
through manual edits or the MCP write tools.

## Contributing

Contributions are welcome. Everything is accepted under **AGPL-3.0-only** (inbound =
outbound): certify the [DCO](https://developercertificate.org/) with `git commit -s` —
there is no CLA and no copyright assignment.

See [`CONTRIBUTING.md`](CONTRIBUTING.md).

Never commit malware samples or binaries — use local, uncommitted test data only.

## License

- **AGPL-3.0-only** (see [`LICENSE`](LICENSE)): distributing the binaries, or exposing them
  over a network, requires offering the corresponding source. The project does not sell a
  commercial license.
- The "ReCraft" name and logo are governed by [`TRADEMARK.md`](TRADEMARK.md).
