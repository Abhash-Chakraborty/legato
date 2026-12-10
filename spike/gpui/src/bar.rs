//! The recording bar: a small always-on-top pill with a level meter, in its own
//! window that never takes focus from the app in front. The level comes from a
//! synthetic signal; the spike never opens a microphone.

use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, Bounds, Context, FontWeight, Global, MouseButton, Role, Task,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, div, point, prelude::*, px, size,
};

use crate::{SPIKE_ID, platform_win::BarWindowReport, theme::Theme};

const BARS: usize = 14;
/// About 30 updates a second, like the app's meter.
const TICK: Duration = Duration::from_millis(33);
const BAR_SIZE: (f32, f32) = (240., 56.);

/// Which bar window is open, if any; the main window watches it to show the toggle's state.
#[derive(Default)]
pub struct BarState {
    pub window: Option<WindowHandle<BarView>>,
    pub exclude_from_capture: bool,
    pub report: Option<BarWindowReport>,
}

impl Global for BarState {}

pub struct BarView {
    started: Instant,
    levels: [f32; BARS],
    /// Frames rendered, for the self-test's frame rate.
    pub(crate) frames: u64,
    /// Mouse presses the bar received, for the self-test's click check.
    pub(crate) presses: u64,
    _ticker: Task<()>,
}

/// A made-up speech-like level for bar `i` at time `t` seconds: syllables that rise
/// and fall a few times a second, with some movement across the bars.
pub fn synthetic_level(t: f32, i: usize) -> f32 {
    let syllables = (t * std::f32::consts::TAU * 2.3).sin().max(0.).powf(0.6);
    let phrase = 0.55 + 0.45 * (t * 0.7).sin();
    let ripple = 0.5 + 0.5 * (t * 9.0 + i as f32 * 0.8).sin();
    let jitter = {
        // A cheap deterministic hash, so the meter doesn't look like one sine wave.
        let n = ((t * 30.0) as u32).wrapping_mul(2_654_435_761) ^ (i as u32).wrapping_mul(40_503);
        (n % 1000) as f32 / 1000.0
    };
    (0.08 + syllables * phrase * (0.55 * ripple + 0.45 * jitter)).clamp(0.05, 1.0)
}

impl BarView {
    fn new(cx: &mut Context<Self>) -> Self {
        let ticker = cx.spawn(async move |this, cx| {
            // Sleep to a deadline rather than for a fixed time: Windows rounds timers up
            // to its 15.6 ms tick, so a plain 33 ms sleep came out near 47 ms (21 fps).
            let mut next = Instant::now();
            loop {
                next += TICK;
                let now = Instant::now();
                if next > now {
                    cx.background_executor().timer(next - now).await;
                } else {
                    // Fell behind (a busy frame); start counting again from here.
                    next = now;
                }
                if this
                    .update(cx, |bar, cx| {
                        let t = bar.started.elapsed().as_secs_f32();
                        for (i, level) in bar.levels.iter_mut().enumerate() {
                            *level = synthetic_level(t, i);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            started: Instant::now(),
            levels: [0.05; BARS],
            frames: 0,
            presses: 0,
            _ticker: ticker,
        }
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.update_global::<BarState, _>(|state, _| {
            state.window = None;
            state.report = None;
        });
        window.remove_window();
    }
}

impl Render for BarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        let theme = Theme::for_window(window);
        let elapsed = self.started.elapsed().as_secs();
        let time = format!("{}:{:02}", elapsed / 60, elapsed % 60);
        let level = self.levels.iter().copied().fold(0., f32::max);

        div()
            .id("bar-root")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("bar-pill")
                    .accessibility_id("bar.pill")
                    .role(Role::Group)
                    .aria_label("Recording")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|bar, _, _, cx| {
                            bar.presses += 1;
                            cx.notify();
                        }),
                    )
                    .h(px(40.))
                    .pl(px(16.))
                    .pr(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .rounded_full()
                    .bg(theme.bar_bg)
                    .border_1()
                    .border_color(theme.bar_button)
                    .text_color(theme.bar_text)
                    .child(
                        div()
                            .id("bar-meter")
                            .accessibility_id("bar.meter")
                            .role(Role::Meter)
                            .aria_label("Input level")
                            .aria_numeric_value((level * 100.).round() as f64)
                            .aria_min_numeric_value(0.)
                            .aria_max_numeric_value(100.)
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .children(self.levels.iter().map(|level| {
                                div()
                                    .w(px(3.))
                                    .h(px(3. + level * 19.))
                                    .rounded_full()
                                    .bg(theme.bar_meter)
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .w(px(30.))
                            .child(time),
                    )
                    .child(
                        div()
                            .id("bar-stop")
                            .accessibility_id("bar.stop")
                            .role(Role::Button)
                            .aria_label("Stop")
                            .size(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(theme.bar_button)
                            .hover(|s| s.bg(gpui::rgba(0xffffff33)))
                            .cursor_pointer()
                            .on_click(cx.listener(|bar, _, window, cx| bar.stop(window, cx)))
                            .child(div().size(px(9.)).rounded(px(2.)).bg(theme.bar_text)),
                    ),
            )
    }
}

/// Where the bar sits: centred near the bottom of the primary screen's work area.
fn bar_bounds(cx: &App) -> Bounds<gpui::Pixels> {
    let bar = size(px(BAR_SIZE.0), px(BAR_SIZE.1));
    match cx.primary_display() {
        Some(display) => {
            let area = display.visible_bounds();
            Bounds::new(
                point(
                    area.center().x - bar.width / 2.,
                    area.bottom() - bar.height - px(28.),
                ),
                bar,
            )
        }
        None => Bounds::centered(None, bar, cx),
    }
}

/// Opens the bar without activating it. The window is a GPUI `PopUp` (tool window,
/// topmost, shown with `SW_SHOWNOACTIVATE`) made non-activating in `platform_win`.
pub fn open(cx: &mut App, exclude_from_capture: bool) {
    if cx
        .try_global::<BarState>()
        .is_some_and(|s| s.window.is_some())
    {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bar_bounds(cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("Legato recording bar".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        // The bar is never the active window, so GPUI's 30 fps cap for inactive
        // windows would always apply; the meter sets its own pace instead.
        inactive_frame_interval: None,
        app_id: Some(SPIKE_ID.into()),
        ..Default::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        let report = crate::platform_win::make_non_activating(window, exclude_from_capture);
        cx.update_global::<BarState, _>(|state, _| {
            state.report = Some(report);
            state.exclude_from_capture = exclude_from_capture;
        });
        cx.new(BarView::new)
    });
    cx.spawn(async move |cx| match opening.await {
        Ok(handle) => cx.update(|cx| {
            cx.update_global::<BarState, _>(|state, _| state.window = Some(handle));
        }),
        Err(e) => eprintln!("Couldn't open the recording bar: {e:#}"),
    })
    .detach();
}

pub fn close(cx: &mut App) {
    let window = cx.try_global::<BarState>().and_then(|state| state.window);
    if let Some(window) = window {
        let any: AnyWindowHandle = window.into();
        any.update(cx, |_, window, _| window.remove_window()).ok();
    }
    cx.update_global::<BarState, _>(|state, _| {
        state.window = None;
        state.report = None;
    });
}

pub fn toggle(cx: &mut App, exclude_from_capture: bool) {
    if is_open(cx) {
        close(cx);
    } else {
        open(cx, exclude_from_capture);
    }
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<BarState>()
        .is_some_and(|s| s.window.is_some())
}
