//! What the window's input needs before Slint gets it: how far a mouse-wheel
//! notch scrolls, somewhere for the keys to go ([`rescue_focus`]), and the page
//! for a click while now playing fades out over it ([`finish_closing`]).
//!
//! Slint's winit backend turns each wheel notch (a winit `LineDelta`) into a
//! fixed 60 logical pixels. That is under two track rows and a fraction of an
//! album card a notch, so long lists crawl under a plain wheel. This filter
//! takes the notches over and hands them to Slint scaled to
//! [`PX_PER_NOTCH`], through the same event the backend would have sent, so
//! lists keep their smooth wheel animation. Pixel deltas (touchpads, which
//! follow the finger) pass through untouched.

use i_slint_core::graphics::euclid;
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use slint::ComponentHandle;
use slint::platform::WindowEvent;
use slint::winit_030::winit::event::{
    MouseScrollDelta, TouchPhase as WinitPhase, WindowEvent as WinitEvent,
};
use slint::winit_030::{EventResult, WinitWindowAccessor};

/// Logical pixels one wheel notch scrolls: about three track rows, and in
/// line with what browsers scroll a notch.
pub const PX_PER_NOTCH: f32 = 120.0;

/// Gives the keyboard back to the page when what had the focus is gone (a
/// button that took its page or dialog away when pressed): Slint would send
/// the keys nowhere.
pub fn rescue_focus(app: &crate::MainWindow) {
    let window = i_slint_core::window::WindowInner::from_pub(app.window());
    let lost = window.focus_item.borrow().upgrade().is_none();
    if lost {
        app.invoke_focus_root();
    }
}

/// Ends now playing's fade out, so that what the pointer does next reaches the
/// page beneath it.
pub fn finish_closing(app: &crate::MainWindow) {
    if !app.get_np_open() {
        app.set_np_gone(true);
    }
}

/// Scales wheel notches on `window` to [`PX_PER_NOTCH`]. A no-op for a
/// window not backed by winit (the smoke run's software platform).
pub fn install(app: &crate::MainWindow) {
    let weak = app.as_weak();
    // The filter sees events before Slint does, so it keeps its own copy of
    // the pointer position for the wheel events it dispatches.
    let mut cursor = euclid::point2(0.0, 0.0);
    app.window().on_winit_window_event(move |window, event| {
        if matches!(
            event,
            WinitEvent::MouseInput { .. } | WinitEvent::MouseWheel { .. } | WinitEvent::Touch(_)
        ) && let Some(app) = weak.upgrade()
        {
            finish_closing(&app);
        }
        match event {
            WinitEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(window.scale_factor() as f64);
                cursor = euclid::point2(p.x, p.y);
                EventResult::Propagate
            }
            WinitEvent::KeyboardInput { .. } => {
                if let Some(app) = weak.upgrade() {
                    rescue_focus(&app);
                }
                EventResult::Propagate
            }
            WinitEvent::MouseWheel {
                delta: MouseScrollDelta::LineDelta(x, y),
                phase,
                ..
            } => {
                let (delta_x, delta_y) = notch_pixels(*x, *y);
                window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
                    position: cursor,
                    delta_x,
                    delta_y,
                    phase: match phase {
                        WinitPhase::Started => TouchPhase::Started,
                        WinitPhase::Moved => TouchPhase::Moved,
                        WinitPhase::Ended => TouchPhase::Ended,
                        WinitPhase::Cancelled => TouchPhase::Cancelled,
                    },
                }));
                EventResult::PreventDefault
            }
            _ => EventResult::Propagate,
        }
    });
}

/// The logical pixels a wheel turn of `lines` notches (per axis) scrolls.
fn notch_pixels(x: f32, y: f32) -> (f32, f32) {
    (x * PX_PER_NOTCH, y * PX_PER_NOTCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notches_scale_on_both_axes_keeping_direction() {
        assert_eq!(notch_pixels(0.0, 1.0), (0.0, PX_PER_NOTCH));
        assert_eq!(
            notch_pixels(-1.0, -2.0),
            (-PX_PER_NOTCH, -2.0 * PX_PER_NOTCH)
        );
    }

    #[test]
    fn a_notch_scrolls_more_than_slint_default() {
        // Slint's winit backend scrolls 60 px a notch; anything at or below
        // that brings the slow wheel back.
        const _: () = assert!(PX_PER_NOTCH > 60.0);
    }
}
