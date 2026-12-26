# x86 Kuna spike fixtures

`x86-corpus-text.bin` is the `.text` section of ReCraft's own
`corpus/build/x64/corpus.exe` (built from `corpus/c/` with the Windows x64
toolchain), truncated to `Misc_VirtualSize`:

- original file SHA-256: `02a74b13fa30ddf6f7f7f56acc29ea7fcaf549cea626b3ead584cf20db235f6a`
- `.text` virtual address: `0x140001000`
- `.text` length: 1503 bytes
- extracted bytes SHA-256: `9248b5aec07e3fdb7921e0ba090a3e13eead675aed257a5c95bf737e35d2505b`

`tests/x86_kuna_probe.rs` sweeps this section linearly with iced-x86 (the current
production decoder) and Kuna SLEIGH, requiring equal instruction lengths and
successful p-code generation at each boundary. iced-x86 reports invalid bytes at
offset `+0x580` (the section tail is padding/data), so the comparison is over the
decodable prefix from the section start.
