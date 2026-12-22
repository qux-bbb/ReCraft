# ReCraft

<img src="assets/recraft.png" width="96" align="right" alt="ReCraft application icon: a letter R above a cyan scan line">

[简体中文](README.md) | **English**

ReCraft is a binary reverse-engineering tool: disassemble and decompile PE32/PE32+,
ELF32/ELF64 and ARM64 (AArch64), with a built-in MCP server and AI assistant.


## Screenshots

Screenshots are from the current GPUI build, using the crackme sample from this repository.

| Disassembly | Decompiler |
| --- | --- |
| [![Disassembly view](docs/images/readme/en/disassembly.png)](docs/images/readme/en/disassembly.png) | [![Decompiler view](docs/images/readme/en/decompile.png)](docs/images/readme/en/decompile.png) |

| Graph overview | Strings |
| --- | --- |
| [![Graph overview](docs/images/readme/en/graph.png)](docs/images/readme/en/graph.png) | [![Strings view](docs/images/readme/en/strings.png)](docs/images/readme/en/strings.png) |


## Installing (from a Release)

The release page ships two packages (Windows x64, unsigned preview) plus a checksum file:
**setup.exe installer** (recommended) and **portable zip**. (Releases up to 0.3.0 shipped an
MSI; uninstall that first before installing the setup.exe described here.)

**Open [Releases](https://github.com/qux-bbb/ReCraft/releases/latest)** and go to the latest
release's Assets list.

**Download what you need** (both packages contain the GUI and `recraft-cli.exe`; there is no
standalone exe asset):
   - `recraft-v*-windows-x64-setup.exe` — Inno Setup installer, installs to
     `%ProgramFiles%\ReCraft`; the install folder is selectable
   - `recraft-v*-windows-x64.zip` — unzip and run

## Documents

[`docs/README.md`](docs/README.md) indexes all design/milestone docs; start with
[`docs/DESIGN.md`](docs/DESIGN.md), then [`docs/FAQ.md`](docs/FAQ.md) and
[`docs/ROADMAP.md`](docs/ROADMAP.md). The icon concept and usage rules are documented in
[`docs/ICON.md`](docs/ICON.md).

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
    app --> ui[recraft-ui<br/>gpui-kit]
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

Requires Rust **1.90+** (stable, the floor gpui-kit needs). No other toolchain is needed on
Windows.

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

### UI (gpui-kit)

There is exactly one UI line: [gpui-kit](https://gpui-kit.com/), pinned at `=0.11.0`. The
egui build is retired; the migration record lives in
[ADR-016](docs/adr/ADR-016-gpui-kit-migration.md),
[ADR-017](docs/adr/ADR-017-gpui-parity-checklist.md) and
[ADR-018](docs/adr/ADR-018-gpui-presentation-parity.md), with the closing decision in
[ADR-019](docs/adr/ADR-019-retire-egui.md).

What the UI has: the disassembly listing (virtualized variable-height rows, per-token
colouring, drag selection and `Ctrl+C`, `Shift+wheel` horizontal scroll), pseudo-C,
functions/strings/names/segments/imports/exports/output panes, the xref window (`X` /
`Ctrl+J`), `G`/`N`/`;` quick input, the `Ctrl+P` command palette, a graph view (layered
layout, wheel pan, `Ctrl+wheel` zoom), hex, the AI sidebar and the MCP panel. It also
accepts dropped executables and projects, re-analyses from the Options menu (disabled
without a project; right-clicking the analysis indicator at the bottom-left of the status
bar also re-analyses or cancels analysis), edits/hides/marks strings, toggles listing and
pseudocode with Tab, and zooms the whole UI with `Ctrl+=`/`Ctrl+-`/`Ctrl+0`. Window size,
zoom, language, theme, the dock layout and each project's last-viewed function persist in
`%LOCALAPPDATA%\ReCraft\gpui-state.json`. Reopening a project brings the Functions,
Disassembly and Decompiler views back to that function.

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
#   → dist/recraft-v0.4.0-windows-x64.zip, dist/ReCraft-0.4.0/, dist/SHA256SUMS.txt

# also builds setup.exe when Inno Setup 6.3+ is found
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/package.ps1
#   → dist/recraft-v0.4.0-windows-x64-setup.exe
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

Installation (which package to grab, verification, wizard options and uninstall) is
described in [Installing (from a Release)](#installing-from-a-release) above.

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
