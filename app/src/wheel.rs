//! How far a mouse-wheel notch scrolls.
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
use slint::platform::WindowEvent;
use slint::winit_030::winit::event::{
    MouseScrollDelta, TouchPhase as WinitPhase, WindowEvent as WinitEvent,
};
use slint::winit_030::{EventResult, WinitWindowAccessor};

/// Logical pixels one wheel notch scrolls: about three track rows, and in
/// line with what browsers scroll a notch.
pub const PX_PER_NOTCH: f32 = 120.0;

/// Scales wheel notches on `window` to [`PX_PER_NOTCH`]. A no-op for a
/// window not backed by winit (the smoke run's software platform).
pub fn install(window: &slint::Window) {
    // The filter sees events before Slint does, so it keeps its own copy of
    // the pointer position for the wheel events it dispatches.
    let mut cursor = euclid::point2(0.0, 0.0);
    window.on_winit_window_event(move |window, event| match event {
        WinitEvent::CursorMoved { position, .. } => {
            let p = position.to_logical::<f32>(window.scale_factor() as f64);
            cursor = euclid::point2(p.x, p.y);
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
