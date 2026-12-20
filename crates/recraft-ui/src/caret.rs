// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Blink timing shared by the hand-drawn text editors.
//!
//! Stock GPUI text inputs reveal the caret on focus or edit and then alternate
//! between visible and hidden every 500 ms while focused in an active window.
//! ReCraft's editors paint their own caret bars (`piece_span`), so they keep the
//! same cadence here and let each owner decide which field is focused and edited.

use std::time::Duration;

use gpui_kit::{Context, Task, Window};

/// Half of a caret's blink cycle (visible phase, then hidden phase), matching
/// the caret cadence of the stock GPUI text inputs.
pub(crate) const CARET_BLINK_INTERVAL: Duration = Duration::from_millis(500);

/// The visible/hidden phase of one focused caret and the timer that flips it.
pub(crate) struct CaretBlink {
    visible: bool,
    /// The running blink loop; replacing it cancels the previous one.
    task: Task<()>,
    /// Identifies the latest loop so a tick queued before a restart is ignored.
    epoch: u64,
}

impl CaretBlink {
    pub(crate) fn new() -> Self {
        Self {
            visible: true,
            task: Task::ready(()),
            epoch: 0,
        }
    }

    /// Whether the caret is in the visible half of the blink cycle.
    pub(crate) fn visible(&self) -> bool {
        self.visible
    }

    /// Show the caret at once and restart its half-second cycle. `tick` runs on
    /// every timer wake with the loop's `epoch` and returns whether the owning
    /// field still wants to blink (focused, editable, window active). Returning
    /// `false` stops the loop and leaves the caret ready for the next wake.
    pub(crate) fn wake<T: 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<T>,
        tick: fn(&mut T, u64, &mut Window, &mut Context<T>) -> bool,
    ) {
        self.visible = true;
        self.epoch = self.epoch.wrapping_add(1);
        let epoch = self.epoch;
        self.task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(CARET_BLINK_INTERVAL).await;
                let keep_blinking = this
                    .update_in(cx, |owner, window, cx| tick(owner, epoch, window, cx))
                    .unwrap_or(false);
                if !keep_blinking {
                    break;
                }
            }
        });
        cx.notify();
    }

    /// Stop the loop and leave the caret visible so the next focus starts with a
    /// lit caret. The caller repaints.
    pub(crate) fn reset(&mut self) {
        self.visible = true;
        self.epoch = self.epoch.wrapping_add(1);
        self.task = Task::ready(());
    }

    /// One timer tick of the loop identified by `epoch`. A stale loop ends
    /// without repainting; a live loop flips the phase while `keep_blinking`, or
    /// shows the caret and stops when the field no longer wants to blink.
    pub(crate) fn tick<T: 'static>(
        &mut self,
        epoch: u64,
        keep_blinking: bool,
        cx: &mut Context<T>,
    ) -> bool {
        if epoch != self.epoch {
            return false;
        }
        if !keep_blinking {
            self.visible = true;
            cx.notify();
            return false;
        }
        self.visible = !self.visible;
        cx.notify();
        true
    }
}
