// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Input-method (IME) support for the hand-drawn inline editors.
//!
//! GPUI delivers committed text and composition updates (Windows `WM_CHAR`,
//! `WM_IME_COMPOSITION`, macOS/Linux IME protocols) to the [`InputHandler`]
//! installed for the focused control through `Window::handle_input`. The
//! panes paint their own text fields and therefore had no handler: Chinese
//! typed through an IME never reached them. Views implementing
//! [`EntityInputHandler`] keep the committed text in their model and the
//! uncommitted preedit (`marked`) text next to it; the helpers below splice
//! UTF-16 ranges (the platform protocol's unit) into `committed + marked`.
//!
//! [`InputHandler`]: gpui_kit::InputHandler

use std::ops::Range;

use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ElementInputHandler, Entity, EntityInputHandler, FocusHandle, UTF16Selection,
    canvas,
};

/// The full text a control currently shows: committed text plus the uncommitted
/// composition at its tail.
pub fn combined(base: &str, marked: Option<&str>) -> String {
    let mut text = String::with_capacity(base.len() + marked.map_or(0, str::len));
    text.push_str(base);
    if let Some(marked) = marked {
        text.push_str(marked);
    }
    text
}

/// Lines shown by the hand-drawn multiline editors: the committed text plus
/// the IME preview, split at newlines, with the caret at the tail. A trailing
/// newline leaves an empty last line so the caret is visible on it.
pub fn editor_lines(base: &str, marked: Option<&str>, caret: &str) -> Vec<String> {
    let shown = combined(base, marked);
    let mut lines: Vec<String> = shown.split('\n').map(str::to_owned).collect();
    if let Some(last) = lines.last_mut() {
        last.push_str(caret);
    }
    lines
}

fn utf16_to_byte(text: &str, target: usize) -> usize {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= target {
            return index;
        }
        units += ch.len_utf16();
    }
    text.len()
}

/// Extract the UTF-16 range `range` from `text`, the way `EntityInputHandler::text_for_range` asks.
pub fn text_for_range(
    text: &str,
    range: Range<usize>,
    adjusted: &mut Option<Range<usize>>,
) -> Option<String> {
    if range.start > range.end {
        return None;
    }
    let start = utf16_to_byte(text, range.start);
    let end = utf16_to_byte(text, range.end);
    *adjusted = Some(range);
    Some(text[start..end].to_owned())
}

/// The UTF-16 range occupied by a non-empty composition preview at the tail.
pub fn marked_range(base: &str, marked: Option<&str>) -> Option<Range<usize>> {
    let marked = marked.filter(|text| !text.is_empty())?;
    let start = base.encode_utf16().count();
    Some(start..start + marked.encode_utf16().count())
}

/// A collapsed caret at the end of `base + marked`: the inline editors only append.
pub fn selection_at_end(base: &str, marked: Option<&str>) -> UTF16Selection {
    let end = base.encode_utf16().count() + marked.map_or(0, |text| text.encode_utf16().count());
    UTF16Selection {
        range: end..end,
        reversed: false,
    }
}

/// The total length in UTF-16 code units, the unit native text services use for ranges.
pub fn utf16_len(base: &str, marked: Option<&str>) -> usize {
    base.encode_utf16().count() + marked.map_or(0, |text| text.encode_utf16().count())
}

/// Apply one platform text edit to `base` + `marked`, returning the new committed text.
///
/// `range` is in UTF-16 units over the combined buffer; `None` replaces the
/// current composition (or inserts at the end when there is none). With
/// `composing`, the inserted text becomes the new composition preview at the
/// tail; otherwise it is committed and the preview is cleared. Inline editors
/// only put their caret at the end, so a composition that does not reach the
/// tail is committed as plain text rather than kept in an unrepresentable spot.
pub fn apply(
    base: &str,
    marked: &mut Option<String>,
    range: Option<Range<usize>>,
    new_text: &str,
    composing: bool,
) -> String {
    let mut text = combined(base, marked.as_deref());
    let old_len = text.len();
    let tail_start = base.len();
    let (start_utf16, end_utf16) = match range {
        Some(range) => (range.start.min(range.end), range.start.max(range.end)),
        None => match marked {
            Some(preview) if !preview.is_empty() => {
                let start = base.encode_utf16().count();
                (start, utf16_len(base, Some(preview)))
            }
            _ => {
                let end = text.encode_utf16().count();
                (end, end)
            }
        },
    };
    let start = utf16_to_byte(&text, start_utf16);
    let end = utf16_to_byte(&text, end_utf16);
    text.replace_range(start..end, new_text);

    if composing && !new_text.is_empty() && end == old_len {
        if start >= tail_start {
            *marked = Some(new_text.to_owned());
            return text[..start].to_owned();
        }
    } else if composing && new_text.is_empty() {
        *marked = None;
        return text;
    }
    *marked = None;
    text
}

/// Registers `view` as the IME input handler for whichever of `focuses` owns
/// keyboard focus.
///
/// Put the returned element inside the `relative` input box it belongs to. The
/// canvas takes that box's own bounds, so `bounds_for_range` hands native text
/// services the caret-side rectangle of the field being edited instead of the
/// whole view. The candidate window is placed from those bounds. The canvas
/// paints nothing and does not take pointer input.
pub fn input_overlay<V: EntityInputHandler + 'static>(
    focuses: Vec<FocusHandle>,
    view: Entity<V>,
) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            for focus in &focuses {
                if focus.is_focused(window) {
                    window.handle_input(focus, ElementInputHandler::new(bounds, view.clone()), cx);
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        AppContext, Bounds, Context, FocusHandle, IntoElement, Pixels, Point, Render,
        TestAppContext, TestSupportExt, Window, WindowBounds, WindowHandle, WindowOptions, div,
        point, px, rgb, size,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn composing_then_committing_replaces_the_preview() {
        let mut marked = None;
        let base = apply("ab", &mut marked, None, "ni", true);
        assert_eq!(base, "ab");
        assert_eq!(marked.as_deref(), Some("ni"));
        let base = apply(&base, &mut marked, None, "nih", true);
        assert_eq!(base, "ab");
        assert_eq!(marked.as_deref(), Some("nih"));
        let base = apply(&base, &mut marked, None, "你好", false);
        assert_eq!(base, "ab你好");
        assert_eq!(marked, None);
    }

    #[test]
    fn cancelling_composition_drops_only_the_preview() {
        let mut marked = None;
        let base = apply("ab", &mut marked, None, "ni", true);
        let base = apply(&base, &mut marked, None, "", false);
        assert_eq!(base, "ab");
        assert_eq!(marked, None);
    }

    #[test]
    fn composition_ranges_and_utf16_offsets_count_surrogate_pairs() {
        let mut marked = None;
        let base = apply("a😀", &mut marked, None, "ni", true);
        assert_eq!(marked_range(&base, marked.as_deref()), Some(3..5));
        let combined = combined(&base, marked.as_deref());
        let mut adjusted = None;
        assert_eq!(
            text_for_range(&combined, 3..5, &mut adjusted).as_deref(),
            Some("ni")
        );
        assert_eq!(adjusted, Some(3..5));
        assert_eq!(selection_at_end(&base, marked.as_deref()).range, 5..5);
        let base = apply(&base, &mut marked, Some(3..5), "你", false);
        assert_eq!(base, "a😀你");
    }

    #[test]
    fn a_selection_commit_replaces_the_utf16_range() {
        let mut marked = None;
        let base = apply("hello", &mut marked, Some(1..4), "i", false);
        assert_eq!(base, "hio");
        let base = apply(&base, &mut marked, None, "!", false);
        assert_eq!(base, "hio!");
        assert_eq!(base.encode_utf16().count(), utf16_len(&base, None));
    }

    #[test]
    fn editor_lines_keep_blank_lines_and_put_the_caret_at_the_tail() {
        assert_eq!(editor_lines("", None, "|"), vec!["|"]);
        assert_eq!(editor_lines("a\nb", None, "|"), vec!["a", "b|"]);
        assert_eq!(editor_lines("a\n", Some("ni"), "|"), vec!["a", "ni|"]);
        assert_eq!(editor_lines("a", Some("ni"), "|"), vec!["ani|"]);
    }

    type SeenBounds = Rc<Cell<Option<Bounds<Pixels>>>>;

    struct ProbeView {
        first_focus: FocusHandle,
        second_focus: FocusHandle,
        seen: SeenBounds,
    }

    impl Render for ProbeView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .p_4()
                .flex()
                .gap_4()
                .bg(rgb(0x202020))
                .child(
                    div()
                        .id("first-input")
                        .test_support()
                        .relative()
                        .w(px(180.0))
                        .h(px(24.0))
                        .track_focus(&self.first_focus)
                        .child("first")
                        .child(input_overlay(vec![self.first_focus.clone()], cx.entity())),
                )
                .child(
                    div()
                        .id("second-input")
                        .test_support()
                        .relative()
                        .w(px(120.0))
                        .h(px(20.0))
                        .track_focus(&self.second_focus)
                        .child("second")
                        .child(input_overlay(vec![self.second_focus.clone()], cx.entity())),
                )
        }
    }

    impl EntityInputHandler for ProbeView {
        fn text_for_range(
            &mut self,
            _range: Range<usize>,
            _adjusted_range: &mut Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<String> {
            None
        }

        fn selected_text_range(
            &mut self,
            _ignore_disabled_input: bool,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<UTF16Selection> {
            Some(UTF16Selection {
                range: 0..0,
                reversed: false,
            })
        }

        fn marked_text_range(
            &self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Range<usize>> {
            None
        }

        fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

        fn replace_text_in_range(
            &mut self,
            _range: Option<Range<usize>>,
            _text: &str,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _range: Option<Range<usize>>,
            _new_text: &str,
            _new_selected_range: Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }

        fn bounds_for_range(
            &mut self,
            _range_utf16: Range<usize>,
            element_bounds: Bounds<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Bounds<Pixels>> {
            self.seen.set(Some(element_bounds));
            Some(element_bounds)
        }

        fn character_index_for_point(
            &mut self,
            _point: Point<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<usize> {
            None
        }
    }

    fn open_probe(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<ProbeView>, SeenBounds) {
        let seen = Rc::new(Cell::new(None));
        let seen_for_view = seen.clone();
        let (handle, view) = cx.update(|cx| {
            let bounds = Bounds {
                origin: Default::default(),
                size: size(px(520.0), px(300.0)),
            };
            let (window, view) = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                cx,
                move |_window, cx| {
                    cx.new(|cx| ProbeView {
                        first_focus: cx.focus_handle(),
                        second_focus: cx.focus_handle(),
                        seen: seen_for_view,
                    })
                },
            )
            .expect("open probe window");
            (window.downcast::<Root>().expect("Root"), view)
        });
        (handle, view, seen)
    }

    /// Candidate bounds come from the focused input box, not the full view:
    /// each overlay passes its own field's rectangle to the installed handler.
    #[gpui_kit::test]
    fn candidate_bounds_follow_the_focused_input_box(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (handle, view, seen) = open_probe(cx);
        let first_focus = cx.update(|cx| view.read(cx).first_focus.clone());
        let second_focus = cx.update(|cx| view.read(cx).second_focus.clone());
        cx.update_window(handle.into(), |_, window, cx| {
            window.focus(&first_focus, cx);
            window.render_frame(cx);
            let first_bounds = window.find("first-input").bounds();
            window.invalidate_character_coordinates();
            assert_eq!(window.simulate_next_frame(cx), 1);
            assert_eq!(
                seen.get(),
                Some(first_bounds),
                "the first field's box anchors the candidate window"
            );
            assert_ne!(
                first_bounds.origin,
                point(px(0.0), px(0.0)),
                "the probe field is inset from the view, so the view box is different"
            );

            window.focus(&second_focus, cx);
            window.render_frame(cx);
            let second_bounds = window.find("second-input").bounds();
            window.invalidate_character_coordinates();
            assert_eq!(window.simulate_next_frame(cx), 1);
            assert_eq!(
                seen.get(),
                Some(second_bounds),
                "moving focus moves the candidate anchor to the second field"
            );
        })
        .unwrap();
    }
}
