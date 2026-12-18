//! One clock per view. Paint overlays inside the existing virtual rows so a cue
//! never changes layout, moves the scroll anchor or delays the next command.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{Context, Div, Window, div, prelude::*, px};

use crate::style;

static REDUCED: AtomicBool = AtomicBool::new(false);

pub fn reduced() -> bool {
    REDUCED.load(Ordering::Relaxed)
}

pub fn toggle() {
    REDUCED.fetch_xor(true, Ordering::Relaxed);
}

pub struct Cue<T> {
    pub target: T,
    start: Instant,
    ms: f32,
    // Dropping a superseded cue also cancels its pending redraw.
    _expiry: gpui::Task<()>,
}

impl<T> Cue<T> {
    pub fn new<V: 'static>(target: T, cx: &mut Context<V>) -> Self {
        // Remove the static marker once, without requesting frames while idle.
        let start = cx.background_executor().now();
        let expiry = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Duration::from_millis(950)).await;
            let _ = view.update(cx, |_, cx| cx.notify());
        });
        Self { target, start, ms: 0., _expiry: expiry }
    }

    pub fn advance(slot: &mut Option<Self>, window: &mut Window, cx: &gpui::App, duration: f32) {
        let Some(cue) = slot else { return };
        cue.ms = cx.background_executor().now().duration_since(cue.start).as_secs_f32() * 1000.;
        if cue.ms >= 950. {
            *slot = None;
        } else if cue.ms < duration && !reduced() {
            window.request_animation_frame();
        }
    }

    pub fn overlay(&self, kind: Highlight) -> Div {
        use Highlight::*;
        let (color, delay, duration) = match kind {
            Jump => (style::accent(), 0., 310.),
            Choice => (style::accent(), 0., 200.),
            Received => (style::added().1, 85., 380.),
            Undo | Boundary | End => (style::changed().1, 0., 340.),
            Verified => (style::added().1, 0., 400.),
        };
        let strength = if reduced() { 0. } else { fade(self.ms - delay, duration) };
        let mut fill = color;
        fill.a = strength * 0.38;
        div().absolute().inset_0().bg(fill).child(
            div()
                .bg(color)
                .when(matches!(kind, End), |d| d.absolute().bottom(px(0.)))
                .when(matches!(kind, Boundary | End), |d| d.w_full().h(px(2.)))
                .when(!matches!(kind, Boundary | End), |d| d.h_full().w(px(3.))),
        )
    }

    pub fn trace(&self, right: bool) -> Option<Div> {
        if reduced() || self.ms >= 170. {
            return None;
        }
        let t = self.ms / 170.;
        let x = (t - 0.5) * if right { 62. } else { -62. };
        Some(
            div()
                .absolute()
                .left(px(x - 10.))
                .top(px(style::text_row() / 2. - 1.5))
                .w(px(20.))
                .h(px(3.))
                .bg(style::accent())
                .opacity(4. * t * (1. - t)),
        )
    }
}

#[derive(Clone, Copy)]
pub enum Highlight {
    Jump,
    Choice,
    Received,
    Undo,
    Boundary,
    End,
    Verified,
}

fn fade(ms: f32, duration: f32) -> f32 {
    if ms < 0. {
        return 0.;
    }
    (1. - ms / duration).clamp(0., 1.).powi(2)
}

#[test]
fn fade_respects_delay_and_finishes() {
    assert_eq!(fade(-1., 380.), 0.);
    assert_eq!(fade(0., 380.), 1.);
    assert_eq!(fade(190., 380.), 0.25);
    assert_eq!(fade(400., 380.), 0.);
}
