// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

use std::path::Path;

#[test]
fn decompiles_the_aarch64_fixture_through_the_kuna_library() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/aarch64/tiny.elf");
    let function = recraft_kuna_decomp::decompile_function(&fixture, 0x1000)
        .expect("Kuna library decompilation");
    assert_eq!(function.error, None);
    assert_eq!(function.name, "fixture_00");
    let code = function.code.as_deref().expect("pseudo-C");
    assert!(code.contains("fixture_00(int8 a0)"), "{code}");
    assert!(code.contains("return a0 + 1;"), "{code}");
    assert!(!function.line_mappings.is_empty());
    assert!(function.tokens_error.is_none());
    assert!(
        function
            .tokens
            .iter()
            .any(|token| token.address == Some(0x1000))
    );
}

#[test]
fn applies_recraft_style_directives_before_decompiling() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/aarch64/tiny.elf");
    let image = std::fs::read(&fixture).expect("read fixture");
    let directives = vec![
        "prototype 0x1000 int8 fixture_00(int8 a0)".to_owned(),
        "comment 0x1000 injected note".to_owned(),
        "typedef struct Probe { int count; int value; } Probe;".to_owned(),
    ];
    let function = recraft_kuna_decomp::decompile_image_bytes_with_directives(
        &image,
        0x1000,
        Some(0x1008),
        Some("fixture_00"),
        &directives,
    )
    .expect("Kuna library decompilation with directives");
    assert_eq!(function.error, None);
    assert_eq!(function.injection.requested, 3);
    assert_eq!(
        function.injection.applied, 3,
        "rejected directives: {:?}",
        function.injection.rejected
    );
    let code = function.code.as_deref().expect("pseudo-C");
    assert!(code.contains("injected note"), "{code}");
    assert!(code.contains("fixture_00"), "{code}");
}
