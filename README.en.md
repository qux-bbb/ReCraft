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

Open [Releases](https://github.com/qux-bbb/ReCraft/releases/latest) and download a Windows x64
package from the latest release's **Assets**:

- `recraft-v*-windows-x64-setup.exe` (recommended) — installer, installs to
  `%ProgramFiles%\ReCraft`.
- `recraft-v*-windows-x64.zip` — portable build; unzip and run.

Both packages include the GUI and the `recraft-cli.exe` command line. Preview builds are unsigned,
so SmartScreen may warn about an unknown publisher; uninstall an MSI from 0.3.0 or earlier first.

## Documents

- [Design and architecture](docs/DESIGN.md)
- [Development and building](docs/DEVELOPMENT.md) — build from source, UI capabilities, CLI examples, corpus and packaging
- [MCP server](docs/MCP.md) · [AI assistant](docs/AI.md)
- [Quality and performance](docs/QUALITY.md) · [FAQ](docs/FAQ.md) · [Roadmap](docs/ROADMAP.md)
- [All documents](docs/README.md)


## Contributing

Contributions are welcome. Everything is accepted under **AGPL-3.0-only** (inbound =
outbound): certify the [DCO](https://developercertificate.org/) with `git commit -s` —
there is no CLA and no copyright assignment. See [`CONTRIBUTING.md`](CONTRIBUTING.md).

Never commit malware samples or binaries — use local, uncommitted test data only.

## License

- **AGPL-3.0-only** (see [`LICENSE`](LICENSE)): distributing the binaries, or exposing them
  over a network, requires offering the corresponding source. The project does not sell a
  commercial license.
- The "ReCraft" name and logo are governed by [`TRADEMARK.md`](TRADEMARK.md).
