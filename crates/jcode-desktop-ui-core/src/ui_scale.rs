//! Runtime global UI text scaling, `Ctrl`+wheel capture with local-zoom
//! priority, and a shared zoom indicator pill.
//!
//! Lives in `jcode-desktop-ui-core` so every view crate (`jcode-desktop-ui`,
//! `jcode-desktop-voice`, `jcode-desktop-accounts-ui`, and core widgets) reads
//! the same live scale without depending on `jcode-desktop-ui`.

use crate::config;
use crate::theme::Theme;
use gpui::{
    AnyElement, App, Bounds, DispatchPhase, FontWeight, HitboxBehavior, InteractiveElement,
    IntoElement, Modifiers, ParentElement, Pixels, Point, ScrollDelta, ScrollHandle,
    ScrollWheelEvent, Styled, Window, WindowId, anchored, canvas, deferred, div, point,
    px as gpui_px,
};
#[cfg(not(any(test, feature = "test-support")))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Priority for the global `Ctrl`+wheel capture listener. Higher than all
/// deferred overlays (e.g. fullscreen image preview at 100) so local-zoom
/// guards inside normal and deferred trees always run first during Capture.
pub const GLOBAL_ZOOM_CAPTURE_PRIORITY: usize = 200;

/// Priority for the non-blocking zoom percentage HUD pill.
pub const ZOOM_HUD_PRIORITY: usize = 190;

const HUD_DURATION: Duration = Duration::from_millis(1200);
const HUD_FADE_MS: f32 = 300.0;
const PIXEL_STEP_THRESHOLD: f32 = 16.0;
const PIXEL_ACCUMULATOR_RESET: Duration = Duration::from_millis(300);

/// Current runtime UI text scale factor (`0.75..=2.5`, default `1.0`).
#[inline]
pub fn scale() -> f32 {
    config::text_scale()
}

/// Monotonic generation bumped whenever runtime text scale changes.
#[inline]
pub fn generation() -> u64 {
    config::text_scale_generation()
}

/// Scale a logical base pixel size by the active UI text scale.
#[inline]
pub fn px(base: f32) -> Pixels {
    gpui_px(base * scale())
}

/// Scale a logical base size (`f32`) by the active UI text scale.
#[inline]
pub fn size_f32(base: f32) -> f32 {
    base * scale()
}

/// Current zoom percentage rounded to the nearest integer (e.g. `100`, `120`).
#[inline]
pub fn percent() -> u32 {
    (scale() * 100.0).round() as u32
}

/// Whether the event modifier combination triggers global zoom (`Ctrl` on
/// Windows/Linux, `Ctrl` or `Cmd` on macOS, excluding `Alt`/AltGr).
#[inline]
pub fn is_zoom_modifier(modifiers: Modifiers) -> bool {
    #[cfg(target_os = "macos")]
    {
        (modifiers.control || modifiers.platform) && !modifiers.alt
    }
    #[cfg(not(target_os = "macos"))]
    {
        modifiers.control && !modifiers.alt
    }
}

#[derive(Default)]
struct WheelAccumulator {
    pixels_y: f32,
    last_event: Option<Instant>,
}

#[cfg(not(any(test, feature = "test-support")))]
static WHEEL_ACCUMULATOR: Mutex<WheelAccumulator> = Mutex::new(WheelAccumulator {
    pixels_y: 0.0,
    last_event: None,
});

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_WHEEL_ACCUMULATOR: std::cell::RefCell<WheelAccumulator> = const {
        std::cell::RefCell::new(WheelAccumulator {
            pixels_y: 0.0,
            last_event: None,
        })
    };
}

fn with_wheel_accumulator<R>(f: impl FnOnce(&mut WheelAccumulator) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_WHEEL_ACCUMULATOR.with(|acc| f(&mut acc.borrow_mut()))
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let mut acc = WHEEL_ACCUMULATOR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut acc)
    }
}

/// Convert a wheel delta into discrete zoom steps (`+1` zoom in, `-1` zoom out).
///
/// Discrete line notches step by 1 per notch (matching standard mouse wheel
/// detents on Windows/Linux). High-precision pixel deltas accumulate across
/// trackpad frames so zooming feels smooth and predictable.
pub fn wheel_steps(delta: ScrollDelta) -> i32 {
    wheel_steps_at(delta, Instant::now())
}

fn wheel_steps_at(delta: ScrollDelta, now: Instant) -> i32 {
    match delta {
        ScrollDelta::Lines(lines) => {
            reset_wheel_accumulator();
            if lines.y > 0.0 {
                1
            } else if lines.y < 0.0 {
                -1
            } else {
                0
            }
        }
        ScrollDelta::Pixels(pixels) => {
            let dy = f32::from(pixels.y);
            if dy == 0.0 {
                return 0;
            }
            with_wheel_accumulator(|acc| {
                if acc.last_event.is_some_and(|last| {
                    now.saturating_duration_since(last) > PIXEL_ACCUMULATOR_RESET
                }) || (acc.pixels_y != 0.0 && acc.pixels_y.signum() != dy.signum())
                {
                    acc.pixels_y = 0.0;
                }
                acc.last_event = Some(now);
                acc.pixels_y += dy;
                let steps = (acc.pixels_y / PIXEL_STEP_THRESHOLD).trunc() as i32;
                if steps != 0 {
                    acc.pixels_y -= steps as f32 * PIXEL_STEP_THRESHOLD;
                }
                steps
            })
        }
    }
}

/// Clear accumulated trackpad wheel pixels (useful on direction flip or tests).
pub fn reset_wheel_accumulator() {
    with_wheel_accumulator(|acc| {
        acc.pixels_y = 0.0;
        acc.last_event = None;
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WheelClaim {
    window_id: WindowId,
    x_bits: u32,
    y_bits: u32,
}

impl WheelClaim {
    fn new(window: &Window, position: Point<Pixels>) -> Self {
        Self {
            window_id: window.window_handle().window_id(),
            x_bits: f32::from(position.x).to_bits(),
            y_bits: f32::from(position.y).to_bits(),
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
static LOCAL_ZOOM_CLAIM: Mutex<Option<WheelClaim>> = Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_LOCAL_ZOOM_CLAIM: std::cell::Cell<Option<WheelClaim>> =
        const { std::cell::Cell::new(None) };
}

fn with_local_zoom_claim<R>(f: impl FnOnce(&mut Option<WheelClaim>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_LOCAL_ZOOM_CLAIM.with(|claim| {
            let mut value = claim.get();
            let result = f(&mut value);
            claim.set(value);
            result
        })
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let mut claim = LOCAL_ZOOM_CLAIM
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut claim)
    }
}

/// Reset any prior local-zoom claim at the beginning of a window's scroll
/// wheel capture pass.
pub fn begin_scroll_wheel_capture(_window: &Window, _position: Point<Pixels>) {
    with_local_zoom_claim(|claim| *claim = None);
}

/// Claim the active `Ctrl`+wheel event for a local zoom widget (such as an
/// inline image, fullscreen image preview, or swarm graph).
pub fn claim_local_zoom(window: &Window, position: Point<Pixels>) {
    with_local_zoom_claim(|claim| *claim = Some(WheelClaim::new(window, position)));
}

/// Check and consume whether a local zoom widget claimed this wheel event.
pub fn take_local_zoom_claimed(window: &Window, position: Point<Pixels>) -> bool {
    let expected = WheelClaim::new(window, position);
    with_local_zoom_claim(|claim| {
        if *claim == Some(expected) {
            *claim = None;
            true
        } else {
            false
        }
    })
}

/// Invisible overlay child for widgets that own local `Ctrl`+wheel zoom.
/// Placed inside a `relative()` container so it covers the widget's bounds
/// without intercepting clicks or normal scrolling.
pub fn local_zoom_guard() -> AnyElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, _| {
                if phase == DispatchPhase::Capture
                    && is_zoom_modifier(event.modifiers)
                    && hitbox.should_handle_scroll(window)
                {
                    claim_local_zoom(window, event.position);
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Variant of [`local_zoom_guard`] for `relative()` containers that also call
/// `track_scroll(scroll)`. Compensates for the container's scroll offset so the
/// guard keeps covering the full visible viewport even while zoomed and panned.
pub fn local_zoom_guard_for_scroll(scroll: &ScrollHandle) -> AnyElement {
    let scroll = scroll.clone();
    canvas(
        move |bounds, window, _| {
            let viewport = Bounds::new(bounds.origin - scroll.offset(), bounds.size);
            window.insert_hitbox(viewport, HitboxBehavior::Normal)
        },
        |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, _| {
                if phase == DispatchPhase::Capture
                    && is_zoom_modifier(event.modifiers)
                    && hitbox.should_handle_scroll(window)
                {
                    claim_local_zoom(window, event.position);
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

/// Zero-size capture reset placed near the start of each window root before
/// child subtrees paint.
pub fn wheel_capture_reset() -> AnyElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|event: &ScrollWheelEvent, phase, window, _| {
                if phase == DispatchPhase::Capture {
                    begin_scroll_wheel_capture(window, event.position);
                }
            });
        },
    )
    .size_0()
    .into_any_element()
}

/// Deferred capture-phase `Ctrl`+wheel listener placed on each window root.
///
/// Runs at `GLOBAL_ZOOM_CAPTURE_PRIORITY` (after all normal children and
/// deferred overlays such as fullscreen image previews). If no hovered local
/// zoom widget claimed the event, this adjusts global `text_scale`, notifies
/// the HUD, calls `on_zoom(new_scale, window, cx)`, and stops propagation so
/// scrollable lists/divs never scroll while zooming.
pub fn global_zoom_capture<F>(on_zoom: F) -> AnyElement
where
    F: Fn(f32, &mut Window, &mut App) + 'static,
{
    let on_zoom = std::rc::Rc::new(on_zoom);
    deferred(
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let on_zoom = on_zoom.clone();
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !is_zoom_modifier(event.modifiers) {
                        return;
                    }
                    if take_local_zoom_claimed(window, event.position) {
                        return;
                    }
                    // Consume Ctrl+wheel even at zoom bounds or sub-threshold
                    // trackpad deltas so the page underneath never scrolls.
                    window.prevent_default();
                    cx.stop_propagation();

                    let steps = wheel_steps(event.delta);
                    if steps == 0 {
                        return;
                    }
                    let next = config::set_text_scale_memory(config::step_text_scale(steps));
                    notify_zoom_hud();
                    on_zoom(next, window, cx);
                });
            },
        )
        .size_0(),
    )
    .with_priority(GLOBAL_ZOOM_CAPTURE_PRIORITY)
    .into_any_element()
}

static PERSIST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Schedule background persistence of `text_scale` without blocking wheel
/// frames. Rapid wheel ticks coalesce via sequence numbering so stale writes
/// cannot overwrite newer zoom levels.
pub fn persist_text_scale_async(scale: f32, cx: &App) {
    let seq = PERSIST_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let scale = config::normalize_text_scale(scale);
    cx.background_executor()
        .spawn(async move {
            // Brief coalesce window for fast wheel bursts in production.
            #[cfg(not(any(test, feature = "test-support")))]
            std::thread::sleep(Duration::from_millis(120));
            if PERSIST_SEQ.load(Ordering::Relaxed) != seq {
                return;
            }
            if let Err(error) = config::persist_text_scale(scale) {
                eprintln!("failed to persist desktop text_scale: {error}");
            }
        })
        .detach();
}

#[derive(Clone, Copy)]
struct ZoomHudState {
    shown_at: Instant,
    nonce: u64,
}

#[cfg(not(any(test, feature = "test-support")))]
static ZOOM_HUD: Mutex<Option<ZoomHudState>> = Mutex::new(None);
#[cfg(not(any(test, feature = "test-support")))]
static ZOOM_HUD_NONCE: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_ZOOM_HUD: std::cell::Cell<Option<ZoomHudState>> =
        const { std::cell::Cell::new(None) };
    static TEST_ZOOM_HUD_NONCE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn next_zoom_hud_nonce() -> u64 {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_ZOOM_HUD_NONCE.with(|nonce| {
            let next = nonce.get().wrapping_add(1);
            nonce.set(next);
            next
        })
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        ZOOM_HUD_NONCE.fetch_add(1, Ordering::Relaxed) + 1
    }
}

fn with_zoom_hud<R>(f: impl FnOnce(&mut Option<ZoomHudState>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_ZOOM_HUD.with(|hud| {
            let mut value = hud.get();
            let result = f(&mut value);
            hud.set(value);
            result
        })
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let mut hud = ZOOM_HUD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut hud)
    }
}

/// Show or refresh the floating zoom percentage HUD pill.
pub fn notify_zoom_hud() {
    let nonce = next_zoom_hud_nonce();
    with_zoom_hud(|hud| {
        *hud = Some(ZoomHudState {
            shown_at: Instant::now(),
            nonce,
        });
    });
}

/// Hide the zoom HUD pill immediately (primarily for deterministic tests).
pub fn clear_zoom_hud() {
    with_zoom_hud(|hud| *hud = None);
}

/// Opacity of the zoom HUD pill at `now`, or `None` once expired.
pub fn zoom_hud_opacity(now: Instant) -> Option<f32> {
    let state = with_zoom_hud(|hud| *hud)?;
    let elapsed = now.saturating_duration_since(state.shown_at);
    if elapsed >= HUD_DURATION {
        return None;
    }
    let remaining_ms = HUD_DURATION.saturating_sub(elapsed).as_secs_f32() * 1000.0;
    let opacity = (remaining_ms / HUD_FADE_MS).clamp(0.0, 1.0);
    Some(opacity)
}

/// Render a sleek, non-blocking top-right zoom percentage indicator pill while
/// active. Safe to mount on every window root (`Workspace`, single-panel,
/// `PanelWindow`).
pub fn render_zoom_hud(window: &mut Window) -> Option<AnyElement> {
    let now = Instant::now();
    let state = with_zoom_hud(|hud| {
        let current = (*hud)?;
        if now.saturating_duration_since(current.shown_at) >= HUD_DURATION {
            *hud = None;
            None
        } else {
            Some(current)
        }
    })?;
    let theme = Theme::global();
    let pct = percent();
    let viewport = window.viewport_size();
    let hud_scale = scale().clamp(0.9, 1.4);
    let mut pill = div()
        .debug_selector(|| "zoom-hud".into())
        .flex()
        .items_center()
        .gap_2()
        .px(gpui_px(12.0 * hud_scale))
        .py(gpui_px(6.0 * hud_scale))
        .rounded_full()
        .bg(theme.popover_background())
        .border_1()
        .border_color(theme.PANEL_BORDER)
        .shadow_md()
        .font_family(theme.FONT_MONO)
        .text_size(gpui_px(12.0 * hud_scale))
        .line_height(gpui_px(16.0 * hud_scale))
        .text_color(theme.TEXT)
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("{} {pct}%", crate::tr("Zoom"))),
        );
    if pct != 100 {
        pill = pill.child(
            div()
                .text_size(gpui_px(10.5 * hud_scale))
                .text_color(theme.TEXT_DIM)
                .child("Ctrl+0"),
        );
    }

    #[cfg(not(any(test, feature = "test-support")))]
    let pill = {
        use gpui::AnimationExt as _;
        let elapsed = now.saturating_duration_since(state.shown_at);
        let remaining = HUD_DURATION.saturating_sub(elapsed).max(Duration::from_millis(16));
        pill.with_animation(
            ("zoom-hud-fade", state.nonce),
            gpui::Animation::new(remaining),
            |el, progress| {
                let fade = ((1.0 - progress) / 0.25).clamp(0.0, 1.0);
                el.opacity(fade)
            },
        )
    };
    #[cfg(any(test, feature = "test-support"))]
    let _ = state.nonce;

    Some(
        deferred(
            anchored()
                .position(point(gpui_px(0.0), gpui_px(0.0)))
                .child(
                    div()
                        .w(viewport.width)
                        .h(viewport.height)
                        .pt(gpui_px(44.0))
                        .pr(gpui_px(16.0))
                        .flex()
                        .items_start()
                        .justify_end()
                        .child(pill),
                ),
        )
        .with_priority(ZOOM_HUD_PRIORITY)
        .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_helpers_reflect_runtime_text_scale() {
        let prev = config::text_scale();
        config::set_text_scale_memory(1.5);
        assert_eq!(scale(), 1.5);
        assert_eq!(percent(), 150);
        assert_eq!(px(12.0), gpui_px(18.0));
        assert_eq!(size_f32(14.0), 21.0);
        config::set_text_scale_memory(prev);
    }

    #[test]
    fn zoom_modifier_requires_ctrl_and_rejects_alt() {
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        let ctrl_alt = Modifiers {
            control: true,
            alt: true,
            ..Modifiers::default()
        };
        assert!(is_zoom_modifier(ctrl));
        assert!(!is_zoom_modifier(ctrl_alt));
        assert!(!is_zoom_modifier(Modifiers::default()));
    }

    #[test]
    fn wheel_steps_handles_lines_and_accumulates_pixels() {
        reset_wheel_accumulator();
        let t0 = Instant::now();
        assert_eq!(
            wheel_steps_at(ScrollDelta::Lines(point(0.0, 3.0)), t0),
            1
        );
        assert_eq!(
            wheel_steps_at(ScrollDelta::Lines(point(0.0, -3.0)), t0),
            -1
        );
        assert_eq!(
            wheel_steps_at(ScrollDelta::Lines(point(0.0, 0.0)), t0),
            0
        );

        // Trackpad pixels accumulate across small ticks and reset on direction flip.
        assert_eq!(
            wheel_steps_at(ScrollDelta::Pixels(point(gpui_px(0.0), gpui_px(10.0))), t0),
            0
        );
        assert_eq!(
            wheel_steps_at(
                ScrollDelta::Pixels(point(gpui_px(0.0), gpui_px(10.0))),
                t0 + Duration::from_millis(20)
            ),
            1
        );
        assert_eq!(
            wheel_steps_at(
                ScrollDelta::Pixels(point(gpui_px(0.0), gpui_px(-20.0))),
                t0 + Duration::from_millis(40)
            ),
            -1
        );
        reset_wheel_accumulator();
    }

    #[test]
    fn zoom_hud_opacity_fades_and_expires() {
        clear_zoom_hud();
        assert_eq!(zoom_hud_opacity(Instant::now()), None);
        notify_zoom_hud();
        let shown = Instant::now();
        assert!(zoom_hud_opacity(shown).is_some_and(|o| o > 0.9));
        assert!(zoom_hud_opacity(shown + Duration::from_millis(1050)).is_some_and(|o| o < 0.7));
        assert_eq!(zoom_hud_opacity(shown + Duration::from_millis(1300)), None);
        clear_zoom_hud();
    }
}
