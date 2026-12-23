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

/// Scrolls for 240 frames and prints the frame times.
fn pass(
    cx: &mut VisualTestContext,
    name: &str,
    label: &str,
    speed: f32,
    offset: &impl Fn(&mut VisualTestContext) -> f32,
) {
    let start = offset(cx);
    let mut times = Vec::with_capacity(240);
    for _ in 0..240 {
        let t = Instant::now();
        wheel(cx, -speed);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let moved = (offset(cx) - start).abs();
    assert!(moved > speed.abs() * 200.0, "{name}: scrolled only {moved}px");
    times.sort_by(f64::total_cmp);
    println!(
        "{name:<7} {:>4}px/frame {label:<9} mean {:.2} ms  p50 {:.2}  p95 {:.2}  max {:.2}",
        speed.abs(),
        times.iter().sum::<f64>() / times.len() as f64,
        times[times.len() / 2],
        times[times.len() * 95 / 100],
        times[times.len() - 1]
    );
}

/// Scrolls down by each speed from the top, twice: the first pass reaches rows never
/// drawn before, the second the same rows again. Then jumps far down the list and
/// scrolls down and up from there. `offset` reads the list's scroll position.
pub fn run(cx: &mut VisualTestContext, name: &str, offset: impl Fn(&mut VisualTestContext) -> f32) {
    cx.simulate_resize(size(px(1400.), px(900.)));
    cx.run_until_parked();
    // Each speed starts below what the slower ones reached, so its first pass is new.
    let mut base = 0.0f32;
    for speed in [40.0f32, 120.0, 400.0] {
        for label in ["first", "again"] {
            wheel(cx, 1.0e9);
            wheel(cx, -base);
            pass(cx, name, label, speed, &offset);
        }
        base += speed * 240.0 + 2000.0;
    }
    wheel(cx, 1.0e9);
    wheel(cx, -600_000.0);
    pass(cx, name, "far down", 40.0, &offset);
    wheel(cx, 1.0e9);
    wheel(cx, -600_000.0);
    pass(cx, name, "far up", -40.0, &offset);
}
