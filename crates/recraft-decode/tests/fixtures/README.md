# x86 Kuna spike fixtures

`x86-corpus-text.bin` is the `.text` section of ReCraft's own
`corpus/build/x64/corpus.exe` (built from `corpus/c/` with the Windows x64
toolchain), truncated to `Misc_VirtualSize`:

- original file SHA-256: `02a74b13fa30ddf6f7f7f56acc29ea7fcaf549cea626b3ead584cf20db235f6a`
- `.text` virtual address: `0x140001000`
- `.text` length: 1503 bytes
- extracted bytes SHA-256: `9248b5aec07e3fdb7921e0ba090a3e13eead675aed257a5c95bf737e35d2505b`

This binary is retained as provenance for the Kuna migration measurements. The
original spike probe compared iced-x86 and Kuna instruction lengths over the
decodable prefix (iced-x86 reported invalid bytes at offset `+0x580`, the section
tail padding/data); the production probe now uses small inline instruction
samples instead, and iced-x86 is no longer a dependency.
