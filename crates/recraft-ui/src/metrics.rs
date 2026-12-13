// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! UI scale for the gpui build (ADR-017 D3).
//!
//! egui zooms the whole GUI with `Ctrl+=` / `Ctrl+-` / `Ctrl+0`; gpui's own
//! `Window::set_scale_factor` is test-only and `set_rem_size` only moves rem
//! units, while this UI is written in `px()` everywhere. So every size the UI
//! asks for goes through [`px`] here, which multiplies by the current scale.
//!
//! The value is thread-local because gpui renders on the window's UI thread:
//! parallel tests each get their own scale, and a price is not paid on the
//! background threads that never build elements. `Shell::render` publishes the
//! window's scale once per frame (see `set_scale`).

use std::cell::Cell;

/// IDA/egui range for the code view zoom; the shell uses the same bounds.
pub const MIN: f32 = 0.75;
pub const MAX: f32 = 2.0;
/// One `Ctrl+=` / `Ctrl+-` step (egui's `ZOOM_STEP`).
pub const STEP: f32 = 0.1;

thread_local! {
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
}

/// Current UI scale (1.0 = 100%).
pub fn scale() -> f32 {
    SCALE.with(Cell::get)
}

/// Publish the scale for this thread's next render. Clamped to [`MIN`]..=[`MAX`].
pub fn set_scale(value: f32) {
    SCALE.with(|scale| scale.set(clamp(value)));
}

/// Clamp a zoom value into the supported range.
pub fn clamp(value: f32) -> f32 {
    value.clamp(MIN, MAX)
}

/// A scaled pixel size: the single entry point for every fixed dimension and font size.
pub fn px(value: f32) -> gpui_kit::Pixels {
    gpui_kit::px(value * scale())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_is_clamped_and_defaults_to_one() {
        assert_eq!(clamp(0.1), MIN);
        assert_eq!(clamp(9.0), MAX);
        assert_eq!(clamp(1.25), 1.25);
        set_scale(1.5);
        assert_eq!(scale(), 1.5);
        assert_eq!(px(100.0), gpui_kit::px(150.0));
        set_scale(1.0);
        assert_eq!(px(34.0), gpui_kit::px(34.0));
    }
}
