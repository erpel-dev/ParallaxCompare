//! One clock per view. Paint overlays inside the existing virtual rows so a cue
//! never changes layout, moves the scroll anchor or delays the next command.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use gpui::{Context, Div, Window, div, prelude::*, px};

use crate::style;

const LOADING: u8 = 2;
static REDUCED: AtomicU8 = AtomicU8::new(0);

fn preference() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("ParallaxCompare").join("gpui-reduce-motion"))
}

fn read_preference(path: &Path) -> Option<bool> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn save_preference(path: &Path, reduced: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, reduced.to_string())
}

#[cfg(windows)]
fn system_reduced() -> bool {
    windows::UI::ViewManagement::UISettings::new()
        .and_then(|settings| settings.AnimationsEnabled())
        .is_ok_and(|enabled| !enabled)
}

#[cfg(not(windows))]
fn system_reduced() -> bool {
    #[cfg(target_os = "macos")]
    let (program, args, reduced) = ("/usr/bin/defaults", ["read", "com.apple.universalaccess", "reduceMotion"], "1");
    #[cfg(not(target_os = "macos"))]
    let (program, args, reduced) = ("gsettings", ["get", "org.gnome.desktop.interface", "enable-animations"], "false");
    parallax_core::process::command(program)
        .args(args)
        .output()
        .is_ok_and(|out| out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == reduced)
}

pub fn init(cx: &gpui::App) {
    // Don't block the first window on a desktop settings service. While
    // waiting, use static markers. A manual toggle always wins the race.
    REDUCED.store(LOADING, Ordering::Relaxed);
    let load = cx
        .background_executor()
        .spawn(async { preference().and_then(|p| read_preference(&p)).unwrap_or_else(system_reduced) });
    cx.spawn(async move |cx| {
        let value = load.await;
        if REDUCED.compare_exchange(LOADING, value as u8, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            let _ = cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

pub fn reduced() -> bool {
    REDUCED.load(Ordering::Relaxed) != 0
}

pub fn toggle() {
    let value = !reduced();
    REDUCED.store(value as u8, Ordering::Relaxed);
    if let Some(path) = preference()
        && let Err(error) = save_preference(&path, value)
    {
        eprintln!("Could not save Reduce motion: {error}");
    }
}

#[test]
fn motion_preference_survives_restart_and_ignores_invalid_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings/motion");
    assert_eq!(read_preference(&path), None);
    for value in [true, false] {
        save_preference(&path, value).unwrap();
        assert_eq!(read_preference(&path), Some(value));
    }
    std::fs::write(&path, "invalid").unwrap();
    assert_eq!(read_preference(&path), None);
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
