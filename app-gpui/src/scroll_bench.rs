//! Scroll benchmark of the folder and text views in GPUI's test window: each step is
//! one wheel event and the frame GPUI draws for it (render, layout, prepaint and
//! paint, without text shaping or the GPU). Run with
//! `cargo test --release scroll_bench -- --ignored --nocapture --test-threads 1`.

use gpui::{Modifiers, ScrollDelta, ScrollWheelEvent, TouchPhase, VisualTestContext, point, px, size};
use std::time::Instant;

fn wheel(cx: &mut VisualTestContext, dy: f32) {
    cx.simulate_event(ScrollWheelEvent {
        position: point(px(700.), px(500.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
    });
}

/// Scrolls down by each speed for 240 frames from the top, twice, and prints the
/// frame times: the first pass reaches rows never drawn before, the second the same
/// rows again. `offset` reads the list's scroll position, to check that it moved.
pub fn run(cx: &mut VisualTestContext, name: &str, offset: impl Fn(&mut VisualTestContext) -> f32) {
    cx.simulate_resize(size(px(1400.), px(900.)));
    cx.run_until_parked();
    // Each speed starts below what the slower ones reached, so its first pass is new.
    let mut base = 0.0f32;
    for speed in [40.0f32, 120.0, 400.0] {
        for pass in ["first", "again"] {
            wheel(cx, 1.0e9);
            wheel(cx, -base);
            let start = offset(cx);
            let mut times = Vec::with_capacity(240);
            for _ in 0..240 {
                let t = Instant::now();
                wheel(cx, -speed);
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
            let moved = offset(cx) - start;
            assert!(moved > speed * 200.0, "{name}: scrolled only {moved}px");
            times.sort_by(f64::total_cmp);
            let mean = times.iter().sum::<f64>() / times.len() as f64;
            println!(
                "{name:<7} {speed:>4}px/frame {pass:<6} mean {mean:.2} ms  p50 {:.2}  p95 {:.2}  max {:.2}",
                times[times.len() / 2],
                times[times.len() * 95 / 100],
                times[times.len() - 1]
            );
        }
        base += speed * 240.0 + 2000.0;
    }
}
