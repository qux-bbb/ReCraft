# NOTICE

ReCraft is licensed under **AGPL-3.0-only** (see [LICENSE](LICENSE)); there is no commercial
license. Contributions are accepted under the same license (inbound = outbound, DCO
sign-off). Documentation and the design documents in `docs/` are distributed under the same
license. "ReCraft" and the ReCraft logo are trademarks of the project authors (see
[TRADEMARK.md](TRADEMARK.md)).

ReCraft links the following third-party components. Their licenses are compatible with
AGPL-3.0-only (no GPL-2.0-only / GPL-3.0 code is used). Direct dependencies:

| Component | Purpose | License |
|---|---|---|
| gpui-kit / gpui-pre / gpui-base / gpui-component | native UI, dock, table, text editor | Apache-2.0 |
| gpui-kit-assets | dock/工具条图标（SVG） | Apache-2.0 |
| iced-x86 | x86/x64 decoder | MIT |
| kuna-base / kuna-num / kuna-sleigh (`vendor/kuna`) | SLEIGH 解码运行时 | Apache-2.0 |
| Ghidra SLEIGH specifications (`vendor/kuna/specs`) | AArch64 指令规格与语义；试验分支另含 x86-64 规格 | Apache-2.0 |
| rusqlite (bundled) | project storage | MIT; bundled SQLite is public domain |
| goblin / pelite | PE parsing helpers | MIT |
| rustc-demangle | Rust symbol demangling | MIT OR Apache-2.0 |
| msvc-demangler | MSVC C++ demangling | MIT/NCSA |
| cpp_demangle | Itanium C++ demangling (ELF) | MIT OR Apache-2.0 |
| rayon | parallel analysis | MIT OR Apache-2.0 |
| serde / serde_json | serialization | MIT OR Apache-2.0 |
| clap | CLI parsing | MIT OR Apache-2.0 |
| tracing | diagnostics | MIT |
| ureq + rustls | HTTPS transport for LLM providers | MIT OR Apache-2.0 |
| webpki-roots (via ureq/rustls) | bundled CA roots | CDLA-Permissive-2.0 |
| arboard → clipboard-win / error-code | desktop clipboard | BSL-1.0 (Boost) |
| tempfile | tests and temporary projects | MIT OR Apache-2.0 |

`BSL-1.0`、`CDLA-Permissive-2.0` 与 `0BSD` 都不是互斥型 copyleft，与 AGPL-3.0-only 兼容。

`vendor/kuna` 是 [Noelo-Lab/kuna](https://github.com/Noelo-Lab/kuna) 在提交
`5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`（v1.1025）的 SLEIGH 解码运行时
（`kuna-base`、`kuna-num`、`kuna-sleigh`，Apache-2.0）及其从 Ghidra 12.1.2 引入的
AArch64 SLEIGH 规格（Apache-2.0）；`AARCH64.sla` 由 Kuna v1.1025 的 Rust `slacomp`
编译。`x86-kuna-spike` 试验分支还加入了同来源的 x86 SLEIGH 规格与编译出的
`x86-64.sla`、`x86.sla`，用于通过 `RECRAFT_X86_BACKEND=kuna` opt-in 的 x86 Kuna
后端（默认仍是 iced-x86）。它们保留上游 `LICENSE`
与 `NOTICE`，见 `vendor/kuna/`。本地只调整了 Cargo 清单的独立 workspace 组织并处理
两处编译警告；ReCraft 其余代码仍全部是 AGPL-3.0-only。

Fonts: the UI renders with the Windows system fonts (code views ask for `Consolas`, the rest
for the system UI face), so no font binaries are redistributed beyond what the operating
system already provides. Malware samples, signatures and analysis outputs are never
included in the repository or in release artifacts.

Installer: the Windows `setup.exe` is built with **Inno Setup 6**, Copyright (C) 1997-2026
Jordan Russell and Martijn Laan, distributed under the Inno Setup License
(<https://jrsoftware.org/isinfo.php>); Inno Setup permits royalty-free distribution of the
installers it produces. `packaging/inno/languages/ChineseSimplified.isl` is the Simplified
Chinese translation maintained by Zhenghan Yang (Kira)
(<https://github.com/kira-96/Inno-Setup-Chinese-Simplified-Translation>), MIT-licensed and
bundled unmodified; it is not covered by the AGPL-3.0-only terms of the rest of the repository.
Its license text follows:

```
MIT License

Copyright (c) 2019 - 2020 kirakira

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

Dependency license/ban/source policy is enforced by `cargo-deny` (see `deny.toml`, CI
`licenses` job) and the repository header/notice check (`scripts/check-license.ps1`).
