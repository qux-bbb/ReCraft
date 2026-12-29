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
| kuna-base / kuna-num / kuna-sleigh (`vendor/kuna`) | SLEIGH 解码运行时 | Apache-2.0 |
| kuna-decomp / kuna-analysis / kuna-console (`vendor/kuna-decompiler`) | Kuna 反编译器与加载/分析层 | Apache-2.0 |
| Ghidra SLEIGH specifications (`vendor/kuna/specs`) | AArch64 与 x86/x86-64 指令规格与语义 | Apache-2.0 |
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
编译；同来源的 x86 SLEIGH 规格与编译出的 `x86-64.sla`、`x86.sla` 用于生产 x86/x64
Kuna 后端。它们保留上游 `LICENSE`
与 `NOTICE`，见 `vendor/kuna/`。本地只调整了 Cargo 清单的独立 workspace 组织并处理
两处编译警告；ReCraft 其余代码仍全部是 AGPL-3.0-only。

`vendor/kuna-decompiler` 是同一上游提交（v1.1025，`5e8f99d69ea16ba9064c5769cb9459dafd8e8de0`）的 Kuna 反编译子集，包含 `kuna-decomp`、`kuna-analysis`、`kuna-console`（Apache-2.0），复用 `vendor/kuna` 的三个解码 crate；本地只做了裁剪与打包调整（移除测试目标、CLI/托管/编译器 crate，固定源码指纹），详见 `vendor/kuna-decompiler/README.md`。这些文件保留上游 `LICENSE` 与 `NOTICE`。Kuna 的完整上游 NOTICE 见本文件末尾（`vendor/kuna-decompiler/NOTICE` 与 `vendor/kuna/NOTICE` 相同）。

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
## Kuna upstream NOTICE (Noelo-Lab/kuna v1.1025)

kuna
Copyright 2026 The kuna Authors

The Android JNI declarations in decompiler/crates/kuna-analysis/data/android-jni
are derived from jni.h in the Android NDK, copyright (C) 2006 The Android Open
Source Project, licensed under the Apache License, Version 2.0 (see LICENSE).

kuna is derived from Ghidra (https://github.com/NationalSecurityAgency/ghidra),
released under the Apache License, Version 2.0. The decompiler engine and the
SLEIGH compiler are a Rust port of Ghidra's C++ decompiler and SLEIGH compiler
(sleigh_opt); the SLEIGH processor specifications (specs/Ghidra/Processors/)
and the decompiler regression corpus (tests/datatests/) are vendored from
Ghidra. The pinned upstream commit is recorded in docs/UPSTREAM.md.

The BSim XML weight data in
decompiler/crates/kuna-analysis/src/analyzers/bsim/weights/ is copied unchanged
from the Ghidra_12.1.2_build tag under the Apache License, Version 2.0:
Ghidra/Features/BSim/data/lshweights_32.xml, lshweights_64.xml,
lshweights_64_32.xml, lshweights_cpool.xml, and lshweights_nosize.xml.
Source: https://github.com/NationalSecurityAgency/ghidra/tree/Ghidra_12.1.2_build/Ghidra/Features/BSim/data

The C runtime fingerprint tables in
decompiler/crates/kuna-analysis/data/crtnames/ are distilled by
scripts/gen_crtnames.py from the vs*_x86.fidbf and vs*_x64.fidbf FunctionID
databases of the Ghidra 12.1.2 release (Ghidra/Features/FunctionID/data/),
under the Apache License, Version 2.0. The tables are modified: they keep the
C runtime's functions under their C names and the other functions' hashes
without names, in a format of kuna's own. The inputs and their SHA-256
digests are listed in decompiler/crates/kuna-analysis/data/crtnames/README.md.
Source: https://github.com/NationalSecurityAgency/ghidra/releases/tag/Ghidra_12.1.2_build
(the databases are kept upstream in https://github.com/NationalSecurityAgency/ghidra-data/tree/master/FunctionID)

The following attribution is reproduced from Ghidra's NOTICE file:

    Ghidra

    This product includes software developed at National Security Agency
    (https://www.nsa.gov)

    Portions of this product were created by the U.S. Government and not
    subject to U.S. copyright protections under 17 U.S.C.

    The remaining portions are copyright their respective authors and have
    been contributed under the terms of one or more open source licenses,
    and made available to you under the terms of those licenses. (See
    LICENSE)

Portions of the structuring and region-recovery code are ported from angr
(https://github.com/angr/angr), released under the BSD 2-Clause License;
ported algorithms are tagged with their source decompiler in
decompiler/crates/kuna-decomp/phases.toml and docs/spec/.

The JVM engine (decompiler/managed/kuna-jvm) is a Rust port of Vineflower
1.12.0 (https://github.com/Vineflower/vineflower), released under the Apache
License, Version 2.0. Vineflower is a fork of JetBrains' Fernflower,
MinecraftForge's ForgeFlower and FabricMC's fork of Fernflower, and a
continuation of Quiltflower; its ported source files carry these notices:

    Copyright 2000-2022 JetBrains s.r.o.
    Copyright 2000-2022 JetBrains s.r.o. and ForgeFlower contributors
    Copyright 2019 FabricMC project
    Use of this source code is governed by the Apache 2.0 license.

with the remaining portions copyright the Vineflower contributors. The engine
also ports the three plugins Vineflower 1.12.0 bundles (plugins/kotlin,
plugins/variable-renaming and plugins/idea-not-null in its repository, Apache
License, Version 2.0, copyright the Vineflower contributors), whose ported
source files also carry these notices:

    Copyright 2000-2017 JetBrains s.r.o.
    Copyright 2000-2021 JetBrains s.r.o.
    Copyright 2000-2018 JetBrains s.r.o. and Kotlin Programming Language
    contributors.
    Use of this source code is governed by the Apache 2.0 license.

The Kotlin plugin decodes Kotlin class metadata with the metadata schema of
JetBrains' Kotlin project (https://github.com/JetBrains/kotlin; the ProtoBuf
and JvmProtoBuf messages of its metadata.proto and jvm_metadata.proto, and its
metadata Flags), copyright JetBrains s.r.o. and Kotlin Programming Language
contributors, released under the Apache License, Version 2.0, which the plugin
ships shaded in plugins/kotlin/libs/metadata.jar together with the Protocol
Buffers lite runtime it runs on. kuna-jvm's decoder
(decompiler/managed/kuna-jvm/src/kotlin/kt_proto.rs and kt_flags.rs) is a
port of that schema and runtime. Protocol Buffers
(https://github.com/protocolbuffers/protobuf) is released under the BSD
3-Clause License:

    Copyright 2008 Google Inc.  All rights reserved.

    Redistribution and use in source and binary forms, with or without
    modification, are permitted provided that the following conditions are
    met:

        * Redistributions of source code must retain the above copyright
    notice, this list of conditions and the following disclaimer.
        * Redistributions in binary form must reproduce the above
    copyright notice, this list of conditions and the following disclaimer
    in the documentation and/or other materials provided with the
    distribution.
        * Neither the name of Google Inc. nor the names of its
    contributors may be used to endorse or promote products derived from
    this software without specific prior written permission.

    THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
    "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
    LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
    A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
    OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
    SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
    LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
    DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
    THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
    (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
    OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

The JVM regression corpus (decompiler/managed/kuna-jvm/corpus/) is derived from Vineflower's test data
and its plugins' test data (copyright JetBrains s.r.o. and the Vineflower
contributors, Apache License, Version 2.0): class files compiled or assembled
from their testData sources (the Kotlin ones with kotlinc 2.0.0 against
kotlin-stdlib, copyright JetBrains s.r.o. and Kotlin Programming Language
contributors, Apache License, Version 2.0, whose inline functions the compiler
copies into them) and the class files they ship there; its provenance is
recorded in decompiler/managed/kuna-jvm/corpus/README.md. A few listings in the engine's own test data
(decompiler/managed/kuna-jvm/tests/data/) were recorded from the released
vineflower-1.12.0.jar. The Kotlin fixture of the CLI tests
(decompiler/managed/kuna-jvm/fixtures/kotlin/) is compiled the same way, from kuna's own sources.

The PKLITE unpacker (decompiler/crates/kuna-analysis/src/pklite) is ported
from deark (https://github.com/jsummers/deark), released under the MIT
License:

    Copyright (C) 2016-2026 Jason Summers

    Permission is hereby granted, free of charge, to any person obtaining a
    copy of this software and associated documentation files (the
    "Software"), to deal in the Software without restriction, including
    without limitation the rights to use, copy, modify, merge, publish,
    distribute, sublicense, and/or sell copies of the Software, and to permit
    persons to whom the Software is furnished to do so, subject to the
    following conditions:

    The above copyright notice and this permission notice shall be included
    in all copies or substantial portions of the Software.

    THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
    OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
    MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN
    NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
    DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
    OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
    USE OR OTHER DEALINGS IN THE SOFTWARE.

The Swift symbol demangler
(decompiler/crates/kuna-analysis/src/analyzers/demangle/kuna_swift) follows
the Swift project's reference demangler
(https://github.com/apple/swift, swift/lib/Demangling/Demangler.cpp and
NodePrinter.cpp, with the node vocabulary of DemangleNodes.def and the
mangling grammar of docs/ABI/Mangling.rst). It is a fresh Rust
implementation of that design, not a line-for-line translation. The Swift
project is released under the Apache License, Version 2.0, with the Runtime
Library Exception:

    Copyright (c) 2014 - 2026 Apple Inc. and the Swift project authors
    Licensed under Apache License v2.0 with Runtime Library Exception

    See https://swift.org/LICENSE.txt for license information
    See https://swift.org/CONTRIBUTORS.txt for the list of Swift project
    authors

The LZFSE decoder (decompiler/crates/kuna-analysis/src/loader/kuna_kernelcache/lzfse.rs)
follows Apple's lzfse reference implementation (https://github.com/lzfse/lzfse),
released under the BSD 3-Clause License:

    Copyright (c) 2015-2016, Apple Inc. All rights reserved.

    Redistribution and use in source and binary forms, with or without modification,
    are permitted provided that the following conditions are met:

    1.  Redistributions of source code must retain the above copyright notice,
        this list of conditions and the following disclaimer.

    2.  Redistributions in binary form must reproduce the above copyright notice,
        this list of conditions and the following disclaimer in the documentation
        and/or other materials provided with the distribution.

    3.  Neither the name of the copyright holder(s) nor the names of any contributors
        may be used to endorse or promote products derived from this software without
        specific prior written permission.

    THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY
    EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
    OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT
    SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
    INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
    TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR
    BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
    CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING
    IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY
    OF SUCH DAMAGE.

The Windows API table (decompiler/crates/kuna-analysis/data/win32api) is
generated by scripts/win32api/gen.py from the Windows metadata files
Windows.Win32.winmd and Windows.Wdk.winmd of the windows-bindgen crate 0.66.0
(https://github.com/microsoft/windows-rs), which Microsoft releases under the
MIT or the Apache License, Version 2.0. The MIT License applies here:

    MIT License

        Copyright (c) Microsoft Corporation.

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
        SOFTWARE

The typedef names in that table (DWORD, LPCSTR, WPARAM) are those the headers
of mingw-w64 13.0.0 (https://www.mingw-w64.org) declare each function and
structure with, which constant names those headers define, and which of those
names a header defines as another (MB_ICONERROR as MB_ICONHAND): the table
keeps a constant's name only where they define it, and of several names of one
value only names that are defined as one another. Nothing else is taken from a
header. Headers under the LGPL and headers generated by WIDL are not read. Of
the rest, those marked as placed in the public domain carry no copyright, and
the others (winbase.h, winuser.h and winnt.h among them, which refer to the
mingw-w64 DISCLAIMER file) are under the Zope Public License (ZPL) Version 2.1:

    Copyright (c) 2009 - 2013 by the mingw-w64 project

    Redistribution and use in source and binary forms, with or without
    modification, are permitted provided that the following conditions are met:

       1. Redistributions in source code must retain the accompanying copyright
          notice, this list of conditions, and the following disclaimer.
       2. Redistributions in binary form must reproduce the accompanying
          copyright notice, this list of conditions, and the following disclaimer
          in the documentation and/or other materials provided with the
          distribution.
       3. Names of the copyright holders must not be used to endorse or promote
          products derived from this software without prior written permission
          from the copyright holders.
       4. The right to distribute this software or to use it for any purpose does
          not give you the right to use Servicemarks (sm) or Trademarks (tm) of
          the copyright holders.  Use of them is covered by separate agreement
          with the copyright holders.
       5. If any files are modified, you must cause the modified files to carry
          prominent notices stating that you changed the files and the date of
          any change.

    Disclaimer

    THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS ``AS IS'' AND ANY EXPRESSED
    OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
    OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO
    EVENT SHALL THE COPYRIGHT HOLDERS BE LIABLE FOR ANY DIRECT, INDIRECT,
    INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
    LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA,
    OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
    LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
    NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE,
    EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

The member names and offsets of the msvcrt.dll stream record that libctypes
gives a PE (decompiler/crates/kuna-analysis/src/analyzers/protos/
kuna_libctypes/msvcrt.rs: struct _iobuf, _ptr through _tmpfname) are those of
the non-UCRT struct _iobuf in the stdio.h of mingw-w64 13.0.0, a header placed
in the public domain. Nothing else is taken from it.

