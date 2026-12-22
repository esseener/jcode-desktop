//! Session-scoped swarm view. Only delivery metadata drives travelling pulses.
use super::*;
use crate::harness::{
    swarm_graph::{Node, diagnostics, snapshot},
    swarm_traffic::{Flight, REPLAY_SECONDS, Replay, Timeline, deliveries},
};
use crate::panel::usage::MeterTooltip;
use gpui::{
    AnyElement, CursorStyle, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent,
    PathBuilder, PinchEvent, Pixels, Point, Rgba, ScrollWheelEvent, canvas, point,
};
use jcode_desktop_motion::Track;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    f32::consts::{PI, TAU},
    time::{Instant, SystemTime},
};

const FLIGHT: f32 = 1.45;
const MIN_FIT_SCALE: f32 = 0.48;
const MIN_MANUAL_ZOOM: f32 = 0.45;
const MAX_MANUAL_ZOOM: f32 = 1.60;
const ZOOM_STEP: f32 = 0.15;
const BASE_CELL: f32 = 188.;
const TIER_PITCH: f32 = 216.;
const WRAP_PITCH: f32 = 188.;
const TOP_PAD: f32 = 72.;
const BOTTOM_PAD: f32 = 114.;
const SIDE_PAD: f32 = 16.;
/// Live-pulse repaint cadence outside replay (~15fps). Replay keeps the
/// per-frame request so scrubbing stays smooth; idle pulsing does not need
/// a full display-rate repaint of the whole graph.
const PULSE_REFRESH: Duration = Duration::from_millis(66);
/// Idle scan cadence when no session is running: poll ladder steps
/// 1s (POLL) -> 3s -> 10s so a quiet swarm costs almost no disk rescan.
const IDLE_POLL_MID: Duration = Duration::from_secs(3);
const IDLE_POLL: Duration = Duration::from_secs(10);

/// Square-root scaling makes the dot's area convey message size. Keep tiny
/// messages visible, cap large handoffs and preserve the old fallback size.
fn pulse_radius(tokens: Option<usize>) -> f32 {
    tokens.map_or(4., |n| (2.5 + 0.24 * (n as f32).sqrt()).min(13.))
}

/// Seconds since a process-wide epoch, so every running node pulses in
/// lockstep and phase never depends on how many frames were delivered.
fn graph_clock() -> f32 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// Live views take the smooth clock; the screenshot fixture freezes at a
/// photogenic phase so stills show rings, waves, and flow beads; reduced
/// motion parks every cycle at zero.
fn graph_phase(fixture: bool, reduce_motion: bool) -> f32 {
    if fixture {
        0.35
    } else if reduce_motion {
        0.
    } else {
        graph_clock()
    }
}

/// Only a live, moving graph keeps requesting frames.
fn wants_animation(any_running: bool, reduce_motion: bool, fixture: bool) -> bool {
    any_running && !reduce_motion && !fixture
}

/// A link streams beads while either endpoint works. Fixture stills freeze
/// the beads mid-flight instead of hiding them.
fn edge_flows(a_running: bool, b_running: bool, reduce_motion: bool, fixture: bool) -> bool {
    (a_running || b_running) && (!reduce_motion || fixture)
}

/// Position of one of two beads circulating along a live link.
fn flow_position(phase: f32, bead: usize) -> f32 {
    (phase * 0.45 + bead as f32 * 0.5).fract()
}

/// Radius and fading alpha of one expanding radar ring around a worker.
fn radar_ring(phase: f32, ring: usize, offset: f32) -> (f32, f32) {
    let progress = (phase * 0.45 + ring as f32 * 0.5 + offset).fract();
    (40. + progress * 30., (1. - progress) * 0.38)
}

/// Sine ripple across the liquid surface chord, vanishing at both ends.
fn wave_offset(t: f32, phase: f32) -> f32 {
    (t * TAU + phase * TAU).sin() * (t * PI).sin() * 2.5
}

/// Top-left offset that centres a box of `size` on `center`, in the same
/// coordinate space as `center`. Sibling layers positioned this way share
/// the exact centre; a child positioned relative to a bordered parent
/// instead starts at the padding box (border inset), which shifts it by
/// the border width along both axes.
fn swarm_centered_top_left(center: f32, size: f32) -> f32 {
    center - size / 2.
}

/// Radius of a worker circle's inner (liquid) area: the full radius minus
/// the ring border, at any graph `scale`. The fill canvas derives the same
/// value from its own bounds, which already exclude the border.
fn worker_inner_radius(circle_size: f32, border_width: f32) -> f32 {
    ((circle_size - 2. * border_width) / 2.).max(0.)
}

/// Unknown context reads as a quiet dash, not an error mark.
fn fill_label(fill: Option<f32>) -> String {
    fill.map_or_else(|| "—".into(), |v| format!("{v:.0}%"))
}

fn shows_single_hint(node_count: usize, playing: bool) -> bool {
    node_count == 1 && !playing
}

#[derive(Clone, Debug)]
struct GraphLayout {
    width: f32,
    height: f32,
    cell: f32,
    scale: f32,
    positions: Vec<(f32, f32)>,
    raw_positions: Vec<(f32, f32)>,
    #[cfg_attr(not(test), allow(dead_code))]
    visual_rows: Vec<(usize, Vec<usize>)>,
}

/// Split a single dependency tier into balanced visual rows so wide fan-outs
/// stay symmetric instead of leaving a lone straggler on the final row.
fn wrap_tier(tier: &[usize], max_cols: usize) -> Vec<Vec<usize>> {
    let max_cols = max_cols.max(1);
    if tier.len() <= max_cols {
        return vec![tier.to_vec()];
    }
    let sub_rows = tier.len().div_ceil(max_cols);
    let base = tier.len() / sub_rows;
    let rem = tier.len() % sub_rows;
    let mut out = Vec::with_capacity(sub_rows);
    let mut start = 0;
    for row in 0..sub_rows {
        let len = base + usize::from(row < rem);
        out.push(tier[start..start + len].to_vec());
        start += len;
    }
    out
}

/// Choose the balanced column wrapping and uniform scale that maximize node
/// readability inside `viewport` (preferring fewer wrapped rows on ties).
fn compute_layout(
    tiers: &[Vec<usize>],
    node_count: usize,
    extra: f32,
    viewport: (f32, f32),
    manual_zoom: Option<f32>,
) -> GraphLayout {
    let cell = BASE_CELL + 2. * extra;
    let tier_pitch = TIER_PITCH + 2. * extra;
    let wrap_pitch = WRAP_PITCH + 2. * extra;
    let top_pad = TOP_PAD + extra;
    let bottom_pad = BOTTOM_PAD + extra;
    let avail_w = (viewport.0 - 16.).max(200.);
    let avail_h = (viewport.1 - 12.).max(180.);
    let widest = tiers.iter().map(Vec::len).max().unwrap_or(1).max(1);

    let mut best_rows: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut best_raw = (cell + 2. * SIDE_PAD, top_pad + bottom_pad);
    let mut best_fit = -1.0f32;

    for cols in 1..=widest {
        let mut visual_rows = Vec::new();
        for (tier_idx, tier) in tiers.iter().enumerate() {
            for row in wrap_tier(tier, cols) {
                visual_rows.push((tier_idx, row));
            }
        }
        let max_row_len = visual_rows
            .iter()
            .map(|(_, row)| row.len())
            .max()
            .unwrap_or(1)
            .max(1);
        let raw_w = max_row_len as f32 * cell + 2. * SIDE_PAD;
        let row_span: f32 = visual_rows
            .windows(2)
            .map(|pair| {
                if pair[0].0 == pair[1].0 {
                    wrap_pitch
                } else {
                    tier_pitch
                }
            })
            .sum();
        let raw_h = top_pad + bottom_pad + row_span;
        let fit_raw = (avail_w / raw_w).min(avail_h / raw_h).min(1.0);

        let better = best_rows.is_empty()
            || fit_raw > best_fit + 0.005
            || ((fit_raw - best_fit).abs() <= 0.005 && visual_rows.len() < best_rows.len());
        if better {
            best_fit = fit_raw;
            best_raw = (raw_w, raw_h);
            best_rows = visual_rows;
        }
    }

    let fit_scale = best_fit.clamp(MIN_FIT_SCALE, 1.0);
    let scale = manual_zoom.map_or(fit_scale, |z| z.clamp(MIN_MANUAL_ZOOM, MAX_MANUAL_ZOOM));
    let (raw_w, raw_h) = best_raw;
    let mut raw_positions = vec![(0., 0.); node_count];
    let mut y = top_pad;
    for (row_idx, (tier_idx, indices)) in best_rows.iter().enumerate() {
        if row_idx > 0 {
            y += if best_rows[row_idx - 1].0 == *tier_idx {
                wrap_pitch
            } else {
                tier_pitch
            };
        }
        for (col, &i) in indices.iter().enumerate() {
            let x = raw_w / 2. + (col as f32 - (indices.len() - 1) as f32 / 2.) * cell;
            raw_positions[i] = (x, y);
        }
    }
    let positions = raw_positions
        .iter()
        .map(|&(x, y)| (x * scale, y * scale))
        .collect();
    GraphLayout {
        width: raw_w * scale,
        height: raw_h * scale,
        cell,
        scale,
        positions,
        raw_positions,
        visual_rows: best_rows,
    }
}

fn curve_x(x: f32, u: f32, bend: f32, p: f32) -> f32 {
    x + (u - x) * p + bend * 4. * p * (1. - p)
}

fn min_obstacle_clearance(i: usize, j: usize, bend: f32, positions: &[(f32, f32)]) -> f32 {
    let (x, y) = positions[i];
    let (u, v) = positions[j];
    let dy = v - y;
    if dy.abs() < 1. {
        return f32::INFINITY;
    }
    let mut min_dist = f32::INFINITY;
    for (k, &(cx, cy)) in positions.iter().enumerate() {
        if k == i || k == j {
            continue;
        }
        // Guard both the worker circle and the title block directly underneath it.
        for y_sample in [cy, cy + 54.] {
            let p = (y_sample - y) / dy;
            if p > 0.03 && p < 0.97 {
                let dist = (cx - curve_x(x, u, bend, p)).abs();
                if dist < min_dist {
                    min_dist = dist;
                }
            }
        }
    }
    min_dist
}

/// Compute a smooth horizontal bend in unscaled coordinates that steers links
/// cleanly around intervening nodes in wrapped or multi-tier graphs.
fn compute_edge_bend(
    i: usize,
    j: usize,
    dependency: bool,
    positions: &[(f32, f32)],
    cell: f32,
    extra: f32,
) -> f32 {
    let (x, y) = positions[i];
    let (u, v) = positions[j];
    let natural = if v != y && (u - x).abs() > 1. {
        let offset = if dependency {
            (u - x).abs() * 0.15
        } else {
            36.
        };
        (u - x).signum() * offset.min(36.)
    } else {
        0.
    };
    let clearance = 62. + extra;
    if min_obstacle_clearance(i, j, natural, positions) >= clearance {
        return natural;
    }
    let dir = if x <= u { -1. } else { 1. };
    let candidates = [
        0.,
        dir * cell * 0.24,
        -dir * cell * 0.24,
        dir * cell * 0.50,
        -dir * cell * 0.50,
        dir * cell * 0.96,
        -dir * cell * 0.96,
        dir * cell * 1.42,
        -dir * cell * 1.42,
    ];
    for &cand in &candidates {
        if min_obstacle_clearance(i, j, cand, positions) >= clearance {
            return cand;
        }
    }
    candidates
        .into_iter()
        .max_by(|a, b| {
            min_obstacle_clearance(i, j, *a, positions)
                .total_cmp(&min_obstacle_clearance(i, j, *b, positions))
        })
        .unwrap_or(natural)
}

fn clamp_pan_offset(
    scroll: &ScrollHandle,
    offset: Point<Pixels>,
    content: (f32, f32),
) -> Point<Pixels> {
    let size = scroll.bounds().size;
    let max_x = (content.0 - f32::from(size.width)).max(0.);
    let max_y = (content.1 - f32::from(size.height)).max(0.);
    point(
        offset.x.clamp(px(-max_x), px(0.)),
        offset.y.clamp(px(-max_y), px(0.)),
    )
}

// Keep presentation state separate from the historical snapshots. Replay can
// change several times during a single glide, including changing node order.
#[derive(Default)]
struct Motion {
    plane: Option<Track<4>>,
    workers: HashMap<String, WorkerMotion>,
    bends: HashMap<(String, String), Track<1>>,
}

struct WorkerMotion {
    node: Node,
    center: (f32, f32),
    pose: Track<4>, // center, fill percentage, visibility
    orbits: Vec<Track<3>>,
}

const GLIDE: Duration = Duration::from_millis(320);

#[derive(Default)]
pub(super) struct Graph {
    motion: RefCell<Motion>,
    nodes: Vec<Node>,
    seen: Option<HashMap<String, Instant>>,
    flights: Vec<(Instant, Flight)>,
    fixture: bool,
    preparing: bool,
    timeline: Timeline,
    playback: Option<(Instant, Replay)>,
    hints: Vec<String>,
    viewport: Cell<Option<(f32, f32)>>,
    zoom_override: Option<f32>,
    last_scale: Cell<f32>,
    last_content: Cell<(f32, f32)>,
    drag: Option<Point<Pixels>>,
    /// Pending ~66ms pulse refresh. `render` takes `&self`, so the handle
    /// lives in a `RefCell`; the task clears itself before notifying.
    pulse_timer: RefCell<Option<gpui::Task<()>>>,
}

impl State {
    pub(in crate::panel) fn screenshot(graph: bool) -> Self {
        let mut state = Self::fixture();
        if graph {
            let mut nodes = Vec::new();
            for (i, (title, context)) in [
                ("Coordinator", 42.),
                ("Session adapter", 73.),
                ("Graph layout", 31.),
                ("Integration", 12.),
            ]
            .into_iter()
            .enumerate()
            {
                let mut session = state.sessions[i % 2].clone();
                session.session_id = i.to_string();
                session.title = title.into();
                session.running = i != 3;
                if i == 3 {
                    for todo in &mut session.todos {
                        todo.status = "pending".into();
                    }
                }
                nodes.push(Node {
                    session,
                    parent: (i > 0).then(|| "0".into()),
                    dependencies: if i == 3 {
                        vec!["1".into(), "2".into()]
                    } else {
                        vec![]
                    },
                    context: Some(context),
                });
            }
            state.graph = Some(Graph {
                nodes,
                fixture: true,
                flights: vec![
                    (
                        Instant::now(),
                        Flight {
                            id: "report".into(),
                            from: "1".into(),
                            to: "0".into(),
                            report: true,
                            estimated_tokens: Some(2048),
                        },
                    ),
                    (
                        Instant::now(),
                        Flight {
                            id: "dm".into(),
                            from: "0".into(),
                            to: "2".into(),
                            report: false,
                            estimated_tokens: Some(16),
                        },
                    ),
                ],
                ..Default::default()
            });
            let g = state.graph.as_mut().unwrap();
            let now = SystemTime::now();
            for count in 1..=g.nodes.len() {
                g.timeline.observe(
                    now - Duration::from_secs((5 - count as u64) * 6),
                    &g.nodes[..count],
                );
            }
            for (i, (_, flight)) in g.flights.iter().enumerate() {
                g.timeline
                    .record(now - Duration::from_secs(10 * i as u64), flight.clone());
            }
            g.hints = diagnostics(&g.nodes, 14, 4500, 1, 60);
        }
        state
    }
}

impl Panel {
    pub(crate) fn new_graph(
        id: String,
        bridge: crate::harness::Bridge,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self::new(
            format!("{GRAPH_PREFIX}{id}"),
            Some(crate::tr("Swarm graph").into()),
            None,
            bridge,
            cx,
        );
        panel.items.clear();
        let fixture = crate::harness::screenshot_mode();
        let mut state = if fixture {
            State::screenshot(true)
        } else {
            State {
                sessions: vec![],
                loaded: false,
                graph: Some(Graph::default()),
                scroll: ScrollHandle::new(),
                opener: None,
                _poll: None,
            }
        };
        if !fixture && !cfg!(test) {
            state._poll = Some(cx.spawn(async move |this, cx| {
                let mut initial = true;
                let mut idle_streak = 0u32;
                loop {
                    let session = id.clone();
                    let (nodes, events) = cx
                        .background_executor()
                        .spawn(async move { (snapshot(&session), deliveries(initial)) })
                        .await;
                    initial = false;
                    // (changed, any_running) reported back by the UI update
                    // below so the next sleep can back off when idle.
                    let outcome = std::cell::Cell::new((false, false));
                    if this
                        .update(cx, |panel, cx| {
                            let Some(state) = panel.orchestration.as_mut() else {
                                return;
                            };
                            let Some(graph) = state.graph.as_mut() else {
                                return;
                            };
                            let any_running = nodes.iter().any(|n| n.session.running);
                            let changed = graph.refresh(nodes, events) || !state.loaded;
                            outcome.set((changed, any_running));
                            if changed {
                                state.loaded = true;
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                    let (changed, any_running) = outcome.get();
                    let delay = if changed || any_running {
                        idle_streak = 0;
                        POLL
                    } else {
                        idle_streak = idle_streak.saturating_add(1);
                        match idle_streak {
                            1 => POLL,
                            2 => IDLE_POLL_MID,
                            _ => IDLE_POLL,
                        }
                    };
                    cx.background_executor().timer(delay).await;
                }
            }));
        }
        panel.orchestration = Some(state);
        panel
    }

    /// Attach the session opener so graph nodes can jump to their chat.
    pub(crate) fn with_graph_opener(mut self, opener: SessionOpener) -> Self {
        if let Some(state) = self.orchestration.as_mut() {
            state.opener = Some(opener);
        }
        self
    }
}

impl Graph {
    /// Arm the ~66ms pulse refresh used outside replay. At most one timer
    /// is pending at a time; it clears its own handle and notifies once,
    /// and the next render re-arms it only while a node is still running.
    fn schedule_pulse_refresh(&self, cx: &mut Context<Panel>) {
        if self.pulse_timer.borrow().is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PULSE_REFRESH).await;
            let _ = this.update(cx, |panel, cx| {
                if let Some(graph) = panel
                    .orchestration
                    .as_mut()
                    .and_then(|state| state.graph.as_mut())
                {
                    *graph.pulse_timer.borrow_mut() = None;
                }
                cx.notify();
            });
        });
        *self.pulse_timer.borrow_mut() = Some(task);
    }

    fn refresh(&mut self, nodes: Vec<Node>, events: Vec<(SystemTime, Flight)>) -> bool {
        let changed = self.nodes != nodes;
        self.nodes = nodes;
        let now = Instant::now();
        let wall = SystemTime::now();
        self.timeline.observe(wall, &self.nodes);
        self.flights
            .retain(|(start, _)| now.duration_since(*start).as_secs_f32() < FLIGHT);
        let ids: HashSet<_> = self
            .nodes
            .iter()
            .map(|n| n.session.session_id.as_str())
            .collect();
        // Establish a watermark without replaying historical traffic on open.
        let initial = self.seen.is_none();
        let seen = self.seen.get_or_insert_with(HashMap::new);
        // A busy writer can cause an empty poll. Keep IDs beyond the feed's 5s TTL.
        seen.retain(|_, at| now.duration_since(*at) < Duration::from_secs(6));
        for (at, event) in events {
            if seen.insert(event.id.clone(), now).is_none()
                && ids.contains(event.from.as_str())
                && ids.contains(event.to.as_str())
            {
                self.timeline.record(at, event.clone());
                if !initial {
                    self.flights.push((now, event));
                }
            }
        }
        let (messages, tokens, done, seconds) = self.timeline.metrics(wall);
        let hints = diagnostics(&self.nodes, messages, tokens, done, seconds);
        let updated = hints != self.hints;
        self.hints = hints;
        changed || updated || !self.flights.is_empty()
    }

    fn playing(&self) -> Option<(f32, &Replay)> {
        let (start, replay) = self.playback.as_ref()?;
        let elapsed = start.elapsed().as_secs_f32();
        (elapsed < REPLAY_SECONDS).then_some((elapsed, replay))
    }

    fn request_replay(&mut self, cx: &mut Context<Panel>) {
        if self.preparing {
            return;
        }
        if self.fixture || self.playing().is_some() {
            self.toggle_replay();
            cx.notify();
            return;
        }
        let timeline = self.timeline.clone();
        let nodes = self.nodes.clone();
        self.preparing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let replay = cx
                .background_executor()
                .spawn(async move { timeline.full_replay(&nodes) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                if let Some(graph) = panel.orchestration.as_mut().and_then(|s| s.graph.as_mut()) {
                    graph.preparing = false;
                    graph.playback = Some((Instant::now(), replay));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn toggle_replay(&mut self) {
        self.playback = if self.playing().is_some() {
            None
        } else {
            Some((Instant::now(), self.timeline.replay()))
        };
    }

    fn current_scale(&self) -> f32 {
        let raw = self.last_scale.get();
        if raw > 0. {
            raw.clamp(MIN_MANUAL_ZOOM, MAX_MANUAL_ZOOM)
        } else {
            1.
        }
    }

    fn set_zoom(
        &mut self,
        next: f32,
        scroll: &ScrollHandle,
        anchor: Option<Point<Pixels>>,
    ) {
        if !next.is_finite() {
            return;
        }
        let prev = self.current_scale();
        let next = next.clamp(MIN_MANUAL_ZOOM, MAX_MANUAL_ZOOM);
        self.zoom_override = Some(next);
        if let Some(position) = anchor
            && prev > 0.
        {
            let ratio = next / prev;
            let bounds = scroll.bounds();
            let local = position - bounds.origin;
            let content = self.last_content.get();
            let next_content = (content.0 * ratio, content.1 * ratio);
            let target = scroll.offset() * ratio + local * (1. - ratio);
            scroll.set_offset(clamp_pan_offset(scroll, target, next_content));
        }
    }

    fn step_zoom(&mut self, delta: f32, scroll: &ScrollHandle) {
        let current = self.zoom_override.unwrap_or_else(|| self.current_scale());
        let center = scroll.bounds().center();
        let anchor = (scroll.bounds().size.width > px(1.)).then_some(center);
        self.set_zoom(current + delta, scroll, anchor);
    }

    fn reset_fit(&mut self, scroll: &ScrollHandle) {
        self.zoom_override = None;
        self.drag = None;
        scroll.set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn render(
        &self,
        state: &State,
        focus: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Panel>,
    ) -> AnyElement {
        let t = Theme::global();
        let playing = self.playing();
        let nodes = playing
            .and_then(|(elapsed, replay)| replay.nodes(elapsed))
            .unwrap_or(&self.nodes);
        let reduce_motion = cx.reduce_motion() || crate::config::get().appearance.reduce_motion;
        let phase = graph_phase(self.fixture, reduce_motion);
        if playing.is_some() {
            // Replay/scrubbing stays per-frame smooth.
            window.request_animation_frame();
        } else if wants_animation(
            nodes.iter().any(|n| n.session.running),
            reduce_motion,
            self.fixture,
        ) {
            // Steady-state pulse repaints at ~15fps instead of display rate.
            self.schedule_pulse_refresh(cx);
        }
        let scroll_size = state.scroll.bounds().size;
        let measured = (f32::from(scroll_size.width), f32::from(scroll_size.height));
        let viewport = if measured.0 > 1. && measured.1 > 1. {
            self.viewport.set(Some(measured));
            measured
        } else if let Some(cached) = self.viewport.get() {
            cached
        } else {
            let win = window.viewport_size();
            (
                (f32::from(win.width) - 48.).max(320.),
                (f32::from(win.height) - 180.).max(260.),
            )
        };
        let rings = nodes
            .iter()
            .map(|n| n.session.todos.len().div_ceil(18))
            .max()
            .unwrap_or(1)
            .max(1);
        let extra = (rings - 1) as f32 * 14.;
        let ids: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.session.session_id.as_str(), i))
            .collect();
        let mut edges = Vec::new();
        let mut inputs = vec![vec![]; nodes.len()];
        for (i, n) in nodes.iter().enumerate() {
            for (key, dependency) in n
                .dependencies
                .iter()
                .map(|id| (id, true))
                .chain(n.parent.iter().map(|id| (id, false)))
            {
                if let Some(&j) = ids.get(key.as_str())
                    && i != j
                    && !inputs[i].contains(&j)
                {
                    inputs[i].push(j);
                    edges.push((j, i, dependency));
                }
            }
        }
        let rows = if nodes.is_empty() {
            Vec::new()
        } else {
            jcode_desktop_model::swarm_layout::tiers(&inputs)
        };
        let layout = (!nodes.is_empty()).then(|| {
            compute_layout(&rows, nodes.len(), extra, viewport, self.zoom_override)
        });
        let effective_scale = layout.as_ref().map_or(1., |l| l.scale);
        let zoom_pct = (effective_scale * 100.).round() as i32;
        let is_fit = self.zoom_override.is_none();
        let ready = !self.preparing && !nodes.is_empty();
        let zoom_pill = |id: &'static str, label: String, active: bool| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .rounded_full()
                .px_2p5()
                .py_1()
                .bg(if active { t.ACCENT_DIM } else { t.TOOL_BG })
                .when(active, |el| el.border_1().border_color(t.ACCENT.opacity(0.45)))
                .text_color(if active { t.TEXT } else { t.TEXT_DIM })
                .cursor_pointer()
                .hover(|el| el.bg(t.HEADER_BG).text_color(t.TEXT))
                .child(label)
        };
        let mut view = div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .track_focus(focus)
            .text_size(crate::ui_scale::px(11.))
            .text_color(t.TEXT_DIM)
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        div()
                            .text_size(crate::ui_scale::px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.TEXT)
                            .child(crate::tr("Swarm graph")),
                    )
                    .child(if jcode_desktop_i18n::is_zh() {
                        format!(
                            "{} 个会话 · {} 个运行中",
                            nodes.len(),
                            nodes.iter().filter(|n| n.session.running).count()
                        )
                    } else {
                        format!(
                            "{} sessions · {} running",
                            nodes.len(),
                            nodes.iter().filter(|n| n.session.running).count()
                        )
                    })
                    .child(
                        div()
                            .id("graph-replay")
                            .debug_selector(|| "graph-replay".into())
                            .rounded_full()
                            .px_3()
                            .py_1()
                            .bg(t.ACCENT_DIM)
                            .text_color(if ready { t.TEXT } else { t.TEXT_DIM })
                            .child(if self.preparing {
                                crate::tr("Loading history…").to_string()
                            } else if let Some((elapsed, _)) = playing {
                                if jcode_desktop_i18n::is_zh() {
                                    format!("停止 · 剩余 {:.1} 秒", REPLAY_SECONDS - elapsed)
                                } else {
                                    format!("Stop · {:.1}s left", REPLAY_SECONDS - elapsed)
                                }
                            } else {
                                crate::tr("Replay 5s").to_string()
                            })
                            .when(ready, |button| {
                                button
                                    .cursor_pointer()
                                    .hover(|el| el.bg(t.HEADER_BG))
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        if let Some(g) = panel
                                            .orchestration
                                            .as_mut()
                                            .and_then(|state| state.graph.as_mut())
                                        {
                                            g.request_replay(cx);
                                        }
                                    }))
                            })
                            .when(!ready, |button| {
                                button.tooltip(|_, cx| {
                                    cx.new(|_| {
                                        MeterTooltip(
                                            crate::tr("Waiting for swarm activity").into(),
                                        )
                                    })
                                    .into()
                                })
                            }),
                    )
                    .when(!nodes.is_empty(), |header| {
                        let fit_label = if is_fit {
                            if jcode_desktop_i18n::is_zh() {
                                if zoom_pct < 100 {
                                    format!("适配 · {zoom_pct}%")
                                } else {
                                    "适配".to_string()
                                }
                            } else if zoom_pct < 100 {
                                format!("Fit · {zoom_pct}%")
                            } else {
                                "Fit".to_string()
                            }
                        } else {
                            format!("{zoom_pct}%")
                        };
                        header.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    zoom_pill("graph-zoom-out", "−".into(), false)
                                        .tooltip(|_, cx| {
                                            cx.new(|_| {
                                                MeterTooltip(
                                                    if jcode_desktop_i18n::is_zh() {
                                                        "缩小画布（Ctrl + 滚轮）"
                                                    } else {
                                                        "Zoom out (Ctrl + scroll)"
                                                    }
                                                    .into(),
                                                )
                                            })
                                            .into()
                                        })
                                        .on_click(cx.listener(|panel, _, _, cx| {
                                            if let Some(state) = panel.orchestration.as_mut()
                                                && let Some(g) = state.graph.as_mut()
                                            {
                                                g.step_zoom(-ZOOM_STEP, &state.scroll);
                                                cx.notify();
                                            }
                                        })),
                                )
                                .child(
                                    zoom_pill("graph-zoom-fit", fit_label, is_fit)
                                        .tooltip(move |_, cx| {
                                            cx.new(|_| {
                                                MeterTooltip(
                                                    if jcode_desktop_i18n::is_zh() {
                                                        "自动适配当前分屏尺寸，完整展示全部节点"
                                                    } else {
                                                        "Fit all nodes to the current panel size"
                                                    }
                                                    .into(),
                                                )
                                            })
                                            .into()
                                        })
                                        .on_click(cx.listener(|panel, _, _, cx| {
                                            if let Some(state) = panel.orchestration.as_mut()
                                                && let Some(g) = state.graph.as_mut()
                                            {
                                                g.reset_fit(&state.scroll);
                                                cx.notify();
                                            }
                                        })),
                                )
                                .child(
                                    zoom_pill("graph-zoom-in", "+".into(), false)
                                        .tooltip(|_, cx| {
                                            cx.new(|_| {
                                                MeterTooltip(
                                                    if jcode_desktop_i18n::is_zh() {
                                                        "放大画布查看细节（Ctrl + 滚轮）"
                                                    } else {
                                                        "Zoom in (Ctrl + scroll)"
                                                    }
                                                    .into(),
                                                )
                                            })
                                            .into()
                                        })
                                        .on_click(cx.listener(|panel, _, _, cx| {
                                            if let Some(state) = panel.orchestration.as_mut()
                                                && let Some(g) = state.graph.as_mut()
                                            {
                                                g.step_zoom(ZOOM_STEP, &state.scroll);
                                                cx.notify();
                                            }
                                        })),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .px_4()
                    .pb_2()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(crate::tr("Context used   ·   Todos:"))
                    .child(div().text_color(Theme::global().OK).child(crate::tr("Done")))
                    .child(div().text_color(gold()).child(crate::tr("In progress")))
                    .child(crate::tr("Pending")),
            );
        if let Some((elapsed, replay)) = playing {
            let caption = replay_caption(
                replay
                    .caption(elapsed)
                    .unwrap_or_else(|| crate::tr("Swarm activity")),
            );
            view = view.child(
                div()
                    .mx_4()
                    .mb_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .text_color(t.TEXT)
                            .child(if jcode_desktop_i18n::is_zh() {
                                format!("回放 · {caption}")
                            } else {
                                format!("Replay · {caption}")
                            }),
                    )
                    .child(
                        div().h(px(3.)).rounded_full().bg(t.ACCENT_DIM).child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(t.ACCENT)
                                .w(gpui::relative(elapsed / REPLAY_SECONDS)),
                        ),
                    ),
            );
        } else {
            for hint in &self.hints {
                view = view.child(
                    div()
                        .px_4()
                        .pb_1()
                        .text_color(gold())
                        .child(localize_hint(hint)),
                );
            }
        }
        if nodes.is_empty() {
            return view
                .child(div().p_4().child(if state.loaded {
                    crate::tr("Session unavailable")
                } else {
                    crate::tr("Loading swarm…")
                }))
                .into_any_element();
        }
        let layout = layout.expect("non-empty graph has layout");
        let cell = layout.cell;
        let target_scale = layout.scale;
        let width = layout.width;
        let height = layout.height;
        let positions = layout.positions;
        let raw_positions = layout.raw_positions;
        self.last_scale.set(target_scale);
        self.last_content.set((width, height));
        let mut pulses = vec![];
        let active: Vec<_> = if let Some((elapsed, replay)) = playing {
            replay.pulses(elapsed).collect()
        } else {
            self.flights
                .iter()
                .filter_map(|(start, event)| {
                    let progress = if self.fixture {
                        0.47
                    } else {
                        start.elapsed().as_secs_f32() / FLIGHT
                    };
                    (progress < 1.).then_some((progress, event))
                })
                .collect()
        };
        for (progress, event) in active {
            let (Some(&a), Some(&b)) = (ids.get(event.from.as_str()), ids.get(event.to.as_str()))
            else {
                continue;
            };
            if playing.is_none() && !self.fixture && pulses.is_empty() {
                window.request_animation_frame();
            }
            let reverse = edges.iter().any(|&(x, y, _)| x == b && y == a);
            if !reverse && !edges.iter().any(|&(x, y, _)| x == a && y == b) {
                edges.push((a, b, false));
            }
            pulses.push(if reverse {
                (b, a, 1. - progress, (event.report, event.estimated_tokens))
            } else {
                (a, b, progress, (event.report, event.estimated_tokens))
            });
        }
        let now = Instant::now();
        let mut motion = self.motion.borrow_mut();
        if reduce_motion || self.fixture {
            *motion = Motion::default();
        }
        let initial = motion.plane.is_none();
        let mut moving = false;
        let size = [width, height, extra, target_scale];
        let [width, height, label_extra, graph_scale] = motion
            .plane
            .get_or_insert_with(|| Track::new(size, GLIDE))
            .advance(size, now, &mut moving);
        let current_offset = state.scroll.offset();
        let clamped_offset = clamp_pan_offset(&state.scroll, current_offset, (width, height));
        if clamped_offset != current_offset {
            state.scroll.set_offset(clamped_offset);
        }
        let can_pan = width > viewport.0 + 1. || height > viewport.1 + 1.;
        let mut plane = div().relative().flex_none().w(px(width)).h(px(height));
        let mut centers = Vec::with_capacity(nodes.len());
        let mut workers = Vec::new();
        let mut visibility = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            let (x, y) = positions[i];
            let fill = n
                .context
                .filter(|v| v.is_finite())
                .unwrap_or(0.)
                .clamp(0., 100.);
            let origin = n
                .parent
                .as_ref()
                .and_then(|id| motion.workers.get(id))
                .map(|w| w.center)
                .unwrap_or((x, y));
            let worker_motion = motion
                .workers
                .entry(n.session.session_id.clone())
                .or_insert_with(|| WorkerMotion {
                    node: n.clone(),
                    pose: Track::new(
                        if initial {
                            [x, y, fill, 1.]
                        } else {
                            [origin.0, origin.1, 0., 0.]
                        },
                        GLIDE,
                    ),
                    orbits: Vec::new(),
                    center: (origin.0, origin.1),
                });
            if worker_motion.node != *n {
                worker_motion.node = n.clone();
            }
            let pose = worker_motion
                .pose
                .advance([x, y, fill, 1.], now, &mut moving);
            worker_motion.center = (pose[0], pose[1]);
            centers.push(worker_motion.center);
            visibility.push(pose[3]);
            workers.push(worker(
                i,
                worker_motion,
                pose,
                label_extra,
                cell,
                graph_scale,
                initial,
                now,
                &mut moving,
                (n.session.running && (!reduce_motion || self.fixture)).then_some(phase),
                state.opener.clone(),
            ));
        }
        // Fade retired workers out on rewind and when returning to live data.
        let mut retired = Vec::new();
        motion.workers.retain(|id, w| {
            if ids.contains_key(id.as_str()) {
                return true;
            }
            let (x, y) = w.center;
            let pose = w.pose.advance([x, y, 0., 0.], now, &mut moving);
            if pose[3] <= 0. {
                return false;
            }
            retired.push(worker(
                nodes.len() + retired.len(),
                w,
                pose,
                label_extra,
                cell,
                graph_scale,
                false,
                now,
                &mut moving,
                (w.node.session.running && (!reduce_motion || self.fixture)).then_some(phase),
                state.opener.clone(),
            ));
            true
        });
        let mut previous = std::mem::take(&mut motion.bends);
        let edges: Vec<_> = edges
            .into_iter()
            .map(|(i, j, dependency)| {
                let bend = compute_edge_bend(i, j, dependency, &raw_positions, cell, extra)
                    * target_scale;
                let key = (
                    nodes[i].session.session_id.clone(),
                    nodes[j].session.session_id.clone(),
                );
                let mut track = previous
                    .remove(&key)
                    .unwrap_or_else(|| Track::new([bend], GLIDE));
                let [bend] = track.advance([bend], now, &mut moving);
                motion.bends.insert(key, track);
                (
                    i,
                    j,
                    dependency,
                    bend,
                    edge_flows(
                        nodes[i].session.running,
                        nodes[j].session.running,
                        reduce_motion,
                        self.fixture,
                    ),
                )
            })
            .collect();
        if moving {
            window.request_animation_frame();
        }
        plane = plane.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    for (i, j, dependency, bend, live) in edges {
                        let (x, y) = centers[i];
                        let (u, v) = centers[j];
                        let alpha = visibility[i].min(visibility[j]);
                        let at = |p: f32| {
                            bounds.origin
                                + point(
                                    px(x + (u - x) * p + bend * 4. * p * (1. - p)),
                                    px(y + (v - y) * p),
                                )
                        };
                        let stroke_w =
                            (if dependency { 1.7 } else { 1.2 } * graph_scale).max(0.95);
                        let mut line = PathBuilder::stroke(px(stroke_w));
                        for k in 0..=48 {
                            let p = at(k as f32 / 48.);
                            if k == 0 || (!dependency && k % 3 == 0) {
                                line.move_to(p)
                            } else {
                                line.line_to(p)
                            }
                        }
                        if dependency {
                            let angle = (v - y).atan2(u - x - 0.8 * bend);
                            let arrow_len = (9. * graph_scale).max(5.5);
                            for side in [-0.52, 0.52] {
                                line.move_to(at(0.6));
                                line.line_to(
                                    at(0.6)
                                        - point(
                                            px((angle + side).cos() * arrow_len),
                                            px((angle + side).sin() * arrow_len),
                                        ),
                                );
                            }
                        }
                        if let Ok(path) = line.build() {
                            window.paint_path(
                                path,
                                if dependency {
                                    t.ACCENT.opacity(0.85 * alpha)
                                } else {
                                    t.TEXT_DIM.opacity(0.55 * alpha)
                                },
                            );
                        }
                        if live {
                            let bead_color = if dependency { t.ACCENT } else { cyan() };
                            for bead in 0..2 {
                                let bead_p = flow_position(phase, bead);
                                for (lag, scale, bead_alpha) in
                                    [(0., 1., 0.9), (0.035, 0.65, 0.45), (0.07, 0.4, 0.2)]
                                {
                                    let mut p = bead_p - lag;
                                    if p < 0. {
                                        p += 1.;
                                    }
                                    for (radius, halo_alpha) in [
                                        ((6. * scale * graph_scale).max(2.8), 0.12),
                                        ((3.5 * scale * graph_scale).max(1.8), 0.3),
                                        ((2. * scale * graph_scale).max(1.2), 1.),
                                    ] {
                                        let d = point(px(radius), px(radius));
                                        window.paint_quad(
                                            gpui::fill(
                                                gpui::Bounds::from_corners(at(p) - d, at(p) + d),
                                                bead_color.opacity(bead_alpha * halo_alpha * alpha),
                                            )
                                            .corner_radii(px(radius)),
                                        );
                                    }
                                }
                            }
                        }
                        for &(_, _, p, (report, tokens)) in
                            pulses.iter().filter(|&&(a, b, _, _)| a == i && b == j)
                        {
                            let color = if report { gold() } else { cyan() };
                            let r = (pulse_radius(tokens) * graph_scale).max(2.5);
                            for (radius, alpha) in [
                                (r + 8. * graph_scale, 0.12),
                                (r + 3. * graph_scale, 0.32),
                                (r, 1.),
                            ] {
                                let d = point(px(radius), px(radius));
                                window.paint_quad(
                                    gpui::fill(
                                        gpui::Bounds::from_corners(at(p) - d, at(p) + d),
                                        color.opacity(alpha),
                                    )
                                    .corner_radii(px(radius)),
                                );
                            }
                        }
                    }
                },
            )
            .absolute()
            .size_full(),
        );
        plane = plane.children(retired).children(workers);
        let weak_panel = cx.weak_entity();
        let known_viewport = self.viewport.get();
        view = view.child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(
                    // Observe the real viewport box underneath the scroll view
                    // so split-screen openings and resizes refit immediately
                    // without ever intercepting clicks or hover tooltips.
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let actual = (
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            );
                            if actual.0 <= 1. || actual.1 <= 1. {
                                return;
                            }
                            let changed = match known_viewport {
                                None => true,
                                Some(prev) => {
                                    (actual.0 - prev.0).abs() > 2.
                                        || (actual.1 - prev.1).abs() > 2.
                                }
                            };
                            if changed {
                                let weak = weak_panel.clone();
                                window.on_next_frame(move |_, cx| {
                                    let _ = weak.update(cx, |panel, cx| {
                                        if let Some(g) = panel
                                            .orchestration
                                            .as_mut()
                                            .and_then(|s| s.graph.as_mut())
                                        {
                                            let first = g.viewport.replace(Some(actual)).is_none();
                                            if first {
                                                // Snap cleanly into the real split-screen viewport
                                                // on first measurement instead of sliding from a guess.
                                                *g.motion.borrow_mut() = Motion::default();
                                            }
                                            cx.notify();
                                        }
                                    });
                                });
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    div()
                        .id("swarm-graph")
                        .debug_selector(|| "swarm-graph".into())
                        .relative()
                        .size_full()
                        .overflow_scroll()
                        .map(|mut el| {
                            el.style().allow_concurrent_scroll = Some(true);
                            el
                        })
                        .track_scroll(&state.scroll)
                        .when(can_pan, |el| {
                            el.cursor(if self.drag.is_some() {
                                CursorStyle::ClosedHand
                            } else {
                                CursorStyle::OpenHand
                            })
                        })
                        .on_pinch(cx.listener(|panel, event: &PinchEvent, window, cx| {
                            if let Some(state) = panel.orchestration.as_mut()
                                && let Some(g) = state.graph.as_mut()
                            {
                                let cur = g.zoom_override.unwrap_or_else(|| g.current_scale());
                                g.set_zoom(
                                    cur * (1. + event.delta),
                                    &state.scroll,
                                    Some(event.position),
                                );
                                cx.notify();
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                        }))
                        .on_scroll_wheel(cx.listener(
                            |panel, event: &ScrollWheelEvent, window, cx| {
                                if crate::ui_scale::is_zoom_modifier(event.modifiers) {
                                    if let Some(state) = panel.orchestration.as_mut()
                                        && let Some(g) = state.graph.as_mut()
                                    {
                                        let delta = event.delta.pixel_delta(px(20.));
                                        let factor =
                                            (f32::from(delta.y) * 0.01).clamp(-1., 1.).exp();
                                        let cur =
                                            g.zoom_override.unwrap_or_else(|| g.current_scale());
                                        g.set_zoom(
                                            cur * factor,
                                            &state.scroll,
                                            Some(event.position),
                                        );
                                        cx.notify();
                                        window.prevent_default();
                                        cx.stop_propagation();
                                    }
                                }
                            },
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |panel, event: &MouseDownEvent, _, cx| {
                                if !can_pan {
                                    return;
                                }
                                if let Some(g) = panel
                                    .orchestration
                                    .as_mut()
                                    .and_then(|s| s.graph.as_mut())
                                {
                                    g.drag = Some(event.position);
                                    cx.notify();
                                    cx.stop_propagation();
                                }
                            }),
                        )
                        .on_mouse_move(cx.listener(|panel, event: &MouseMoveEvent, _, cx| {
                            let Some(state) = panel.orchestration.as_mut() else {
                                return;
                            };
                            let Some(g) = state.graph.as_mut() else {
                                return;
                            };
                            if event.pressed_button == Some(MouseButton::Left) {
                                if let Some(previous) = g.drag {
                                    g.drag = Some(event.position);
                                    let next =
                                        state.scroll.offset() + event.position - previous;
                                    let content = g.last_content.get();
                                    state
                                        .scroll
                                        .set_offset(clamp_pan_offset(&state.scroll, next, content));
                                    cx.notify();
                                    cx.stop_propagation();
                                }
                            } else if g.drag.take().is_some() {
                                cx.notify();
                            }
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|panel, _, _, cx| {
                                if let Some(g) = panel
                                    .orchestration
                                    .as_mut()
                                    .and_then(|s| s.graph.as_mut())
                                    && g.drag.take().is_some()
                                {
                                    cx.notify();
                                }
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|panel, _, _, cx| {
                                if let Some(g) = panel
                                    .orchestration
                                    .as_mut()
                                    .and_then(|s| s.graph.as_mut())
                                    && g.drag.take().is_some()
                                {
                                    cx.notify();
                                }
                            }),
                        )
                        .child(
                            div()
                                .min_w_full()
                                .w(px(width))
                                .min_h_full()
                                .h(px(height))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(plane),
                        )
                        .child(crate::ui_scale::local_zoom_guard_for_scroll(&state.scroll)),
                ),
        );
        if shows_single_hint(nodes.len(), playing.is_some()) {
            view = view.child(
                div()
                    .id("swarm-graph-single-hint")
                    .debug_selector(|| "swarm-graph-single-hint".into())
                    .mx_4()
                    .mb_2()
                    .px_4()
                    .py_2()
                    .rounded_full()
                    .bg(t.ACCENT_DIM)
                    .text_color(t.TEXT_DIM)
                    .child(if jcode_desktop_i18n::is_zh() {
                        "当前会话尚未派生子代理 · 当模型在复杂任务中启动多代理并行编排时，此处会实时连线展示主控与子代理的任务依赖、上下文占用与消息流光；点击任意节点可直接进入对应对话。"
                    } else {
                        "No subagents spawned in this session yet · When the model dispatches parallel workers, live links, context fill, and message pulses appear here. Click any node to jump to its chat."
                    }),
            );
        }
        view.child(
            div()
                .flex()
                .flex_wrap()
                .px_4()
                .py_3()
                .gap_3()
                .child(crate::tr("Arrow: dependency · Dashed: reports to"))
                .child(div().text_color(cyan()).child(crate::tr("Message")))
                .child(div().text_color(gold()).child(crate::tr("Report")))
                .child(crate::tr("Larger dots carry more tokens · Hover for details"))
                .child(if jcode_desktop_i18n::is_zh() {
                    "Ctrl+滚轮缩放 · 点击节点进入对话"
                } else {
                    "Ctrl+scroll to zoom · Click a node to open chat"
                }),
        )
        .into_any_element()
    }
}

/// Render a harness replay caption in the interface language.
fn replay_caption(caption: &str) -> String {
    if !jcode_desktop_i18n::is_zh() {
        return caption.to_string();
    }
    match caption {
        "Coordinator started" => "协调者已启动".to_string(),
        other => {
            if let Some(label) = other.strip_prefix("Spawned ") {
                format!("已派生子代理 {label}")
            } else if let Some(worker) = other.strip_suffix(" reported back") {
                format!("{worker} 已回报")
            } else {
                other.to_string()
            }
        }
    }
}

/// Render a traffic diagnostic from the harness in the interface language.
fn localize_hint(hint: &str) -> String {
    if !jcode_desktop_i18n::is_zh() {
        return hint.to_string();
    }
    if let Some(rest) = hint.strip_prefix("Uneven load: ")
        && let Some((high, low)) = rest.split_once(" vs ")
        && let Some(low) = low.strip_suffix(" open todos")
    {
        return format!("负载不均：{high} 对 {low} 个未完成待办");
    }
    if let Some(rest) = hint.strip_prefix("High traffic: ")
        && let Some((messages, tail)) = rest.split_once(" msgs, todos done: ")
        && let Some((completed, elapsed)) = tail.split_once(" in ")
        && let Some(elapsed) = elapsed.strip_suffix('s')
    {
        return format!("通信繁忙：{messages} 条消息，{elapsed} 秒内完成 {completed} 个待办");
    }
    if let Some(count) = hint.strip_prefix("Workers with open todos and dependencies: ") {
        return format!("有未完成待办且有依赖的子代理：{count}");
    }
    if let Some(count) = hint.strip_prefix("Active workers at ≥90% context: ") {
        return format!("上下文占用 ≥90% 的活跃子代理：{count}");
    }
    hint.to_string()
}

/// Map a todo status token to its label in the interface language.
fn todo_status_label(status: &str) -> String {
    if jcode_desktop_i18n::is_zh() {
        match status {
            "completed" => "已完成".to_string(),
            "in_progress" => "进行中".to_string(),
            "pending" => "待处理".to_string(),
            "cancelled" => "已取消".to_string(),
            other => other.replace('_', " "),
        }
    } else {
        status.replace('_', " ")
    }
}

fn cyan() -> Rgba {
    Theme::global().ACCENT
}
fn gold() -> Rgba {
    Theme::global().ACCENT
}
fn worker(
    i: usize,
    motion: &mut WorkerMotion,
    [x, y, fill, opacity]: [f32; 4],
    extra: f32,
    cell: f32,
    scale: f32,
    initial: bool,
    now: Instant,
    moving: &mut bool,
    pulse: Option<f32>,
    opener: Option<SessionOpener>,
) -> gpui::Div {
    let n = &motion.node;
    motion.orbits.truncate(n.session.todos.len());
    let t = Theme::global();
    let accent = if n.parent.is_none() {
        Theme::global().ACCENT
    } else if n.session.running {
        cyan()
    } else {
        t.TEXT_DIM
    };
    let context = n.context.filter(|v| v.is_finite()).map(|_| fill);
    let label = fill_label(context);
    let hint = format!(
        "{} · {}",
        n.session.title,
        context
            .map(|_| if jcode_desktop_i18n::is_zh() {
                format!("{label} 上下文已用")
            } else {
                format!("{label} context used")
            })
            .unwrap_or_else(|| crate::tr("Context unavailable").into())
    );
    let hint = if opener.is_some() {
        format!(
            "{hint} · {}",
            if jcode_desktop_i18n::is_zh() {
                "点击跳转到对话"
            } else {
                "Click to open conversation"
            }
        )
    } else {
        hint
    };
    let target = n.session.as_unfinished();
    let mut node = div()
        .opacity(opacity)
        .absolute()
        .left(px(x))
        .top(px(y))
        .size(px(0.));
    if let Some(phase) = pulse {
        let offset = (i as f32 * 0.17) % 1.;
        let ring_box = 140. * scale;
        let ring_half = 70. * scale;
        node = node.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let center = bounds.center();
                    let mut paint_ring = |radius: f32, width: f32, alpha: f32| {
                        let mut ring = PathBuilder::stroke(px(width));
                        for k in 0..=48 {
                            let angle = TAU * k as f32 / 48.;
                            let p =
                                center + point(px(radius * angle.cos()), px(radius * angle.sin()));
                            if k == 0 {
                                ring.move_to(p)
                            } else {
                                ring.line_to(p)
                            }
                        }
                        if let Ok(path) = ring.build() {
                            window.paint_path(path, accent.opacity(alpha * opacity));
                        }
                    };
                    let breath = (phase * TAU + offset * TAU).sin();
                    paint_ring(
                        (38. + 1.5 * breath) * scale,
                        (2. * scale).max(1.),
                        0.22 + 0.1 * breath,
                    );
                    for ring in 0..2 {
                        let (radius, alpha) = radar_ring(phase, ring, offset);
                        paint_ring(
                            radius * scale,
                            ((1.5 - radius * 0.004).max(0.5) * scale).max(0.5),
                            alpha,
                        );
                    }
                },
            )
            .absolute()
            .left(px(-ring_half))
            .top(px(-ring_half))
            .size(px(ring_box)),
        );
    }
    let circle_size = 74. * scale;
    let circle_half = 37. * scale;
    // Inner radius after the 2px ring border, derived from the actual
    // circle size so the liquid fill meets the border evenly at every
    // zoom (the old fixed 34 * scale overflowed at small scales and left
    // a growing gap at large ones). The fill canvas below re-derives the
    // same value from its bounds, which already exclude the border.
    let liquid_radius = worker_inner_radius(circle_size, 2.);
    let pct_font = (16. * scale).clamp(10.5, 24.);
    node = node.child(
        div()
            .id(("worker", i))
            .absolute()
            .left(px(-circle_half))
            .top(px(-circle_half))
            .size(px(circle_size))
            .rounded_full()
            .border_2()
            .border_color(accent)
            .bg(t.PANEL_BG)
            .flex()
            .items_center()
            .justify_center()
            .hover(|el| el.border_color(t.TEXT))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(opener.is_some(), move |el| {
                let target = target.clone();
                el.cursor_pointer().on_click(move |_event, window, cx| {
                    // Plain closure, not a Panel listener: invoking the
                    // opener may read this panel, so never hold a lease.
                    if let Some(open) = &opener {
                        open(target.clone(), window, cx);
                        cx.stop_propagation();
                    }
                })
            })
            .tooltip(move |_, cx| cx.new(|_| MeterTooltip(hint.clone())).into())
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        // The canvas fills the circle's padding box, so half
                        // its smaller side is exactly the inner radius inside
                        // the 2px border at any scale; `bounds.center()` is
                        // the circle's centre, keeping fill, border and the
                        // radar rings concentric.
                        let liquid_radius = f32::from(bounds.size.width)
                            .min(f32::from(bounds.size.height))
                            / 2.;
                        if let Some(percent) = context
                            && percent > 0.
                        {
                            let half = (1. - percent / 50.).acos();
                            let start_angle = PI / 2. - half;
                            let end_angle = PI / 2. + half;
                            let mut fill = PathBuilder::fill();
                            for k in 0..=72 {
                                let angle = start_angle + (end_angle - start_angle) * k as f32 / 72.;
                                let p = bounds.center()
                                    + point(
                                        px(liquid_radius * angle.cos()),
                                        px(liquid_radius * angle.sin()),
                                    );
                                if k == 0 {
                                    fill.move_to(p)
                                } else {
                                    fill.line_to(p)
                                }
                            }
                            if let Some(phase) = pulse {
                                let (sx, sy) = (
                                    liquid_radius * start_angle.cos(),
                                    liquid_radius * start_angle.sin(),
                                );
                                let (ex, ey) = (
                                    liquid_radius * end_angle.cos(),
                                    liquid_radius * end_angle.sin(),
                                );
                                for k in 1..=12 {
                                    let t = k as f32 / 12.;
                                    fill.line_to(
                                        bounds.center()
                                            + point(
                                                px(ex + (sx - ex) * t),
                                                px(ey
                                                    + (sy - ey) * t
                                                    + wave_offset(t, phase) * scale),
                                            ),
                                    );
                                }
                            }
                            fill.close();
                            if let Ok(path) = fill.build() {
                                window.paint_path(path, accent.opacity(0.46));
                            }
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .text_size(px(pct_font))
                    // A line box exactly one font tall, centred by the
                    // circle's flex layout, so the glyphs sit on the
                    // circle's centre instead of floating on the default
                    // line-height's leading. (This GPUI fork has no
                    // `leading_none`; `line_height` is the same lever.)
                    .line_height(px(pct_font))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.TEXT)
                    .child(label),
            ),
    );
    let dot_size = (12. * scale).clamp(7.5, 16.);
    let halo_pad = (4. * scale).clamp(2.5, 5.);
    let halo_size = dot_size + 2. * halo_pad;
    for (k, todo) in n.session.todos.iter().enumerate() {
        let ring = k / 18;
        let count = (n.session.todos.len() - 18 * ring).min(18);
        let angle = -PI / 2. + TAU * (k % 18) as f32 / count as f32;
        let radius = (49. + ring as f32 * 14.) * scale;
        let target = [angle, radius, 1.];
        if k == motion.orbits.len() {
            motion.orbits.push(Track::new(
                if initial {
                    target
                } else {
                    [angle, liquid_radius, 0.]
                },
                GLIDE,
            ));
        }
        let [angle, radius, alpha] = motion.orbits[k].advance(target, now, moving);
        let color = match todo.status.as_str() {
            "completed" => Theme::global().OK,
            "in_progress" => gold(),
            _ => t.TEXT_FAINT,
        };
        let hint = format!("{} · {}", todo_status_label(&todo.status), todo.content);
        let halo_alpha = pulse.map_or(0.3, |phase| {
            0.35 + 0.25 * (phase * TAU + k as f32 * 0.3).sin()
        });
        // Dot and halo are siblings in the worker-centre coordinate space,
        // both positioned from this one centre. As a child, the halo's
        // absolute offset would start at the dot's padding box (inset by
        // its 1px border), shifting the halo (1px, 1px) off-centre.
        let (center_x, center_y) = (radius * angle.cos(), radius * angle.sin());
        if pulse.is_some() && todo.status == "in_progress" {
            // Decorative only: no id/tooltip (the dot beneath owns both;
            // `.tooltip` needs a stateful element).
            node = node.child(
                div()
                    .absolute()
                    .opacity(alpha)
                    .left(px(swarm_centered_top_left(center_x, halo_size)))
                    .top(px(swarm_centered_top_left(center_y, halo_size)))
                    .size(px(halo_size))
                    .rounded_full()
                    .border_1()
                    .border_color(gold().opacity(halo_alpha)),
            );
        }
        node = node.child(
            div()
                .id(gpui::SharedString::from(format!("todo-{i}-{k}")))
                .absolute()
                .opacity(alpha)
                .left(px(swarm_centered_top_left(center_x, dot_size)))
                .top(px(swarm_centered_top_left(center_y, dot_size)))
                .size(px(dot_size))
                .rounded_full()
                .border_1()
                .border_color(t.PANEL_BG)
                .bg(color)
                .hover(|el| el.border_color(t.TEXT))
                .tooltip(move |_, cx| cx.new(|_| MeterTooltip(hint.clone())).into()),
        );
    }
    let status = if n.session.running {
        crate::tr("Running")
    } else {
        crate::tr("Idle")
    };
    let label_w = (cell - 18.).clamp(112., 168.) * scale;
    let title_font = (12. * scale).clamp(9.5, 16.);
    let sub_font = (11. * scale).clamp(8.5, 14.5);
    node.child(
        div()
            .absolute()
            .left(px(-label_w / 2.))
            .top(px((58. + extra) * scale))
            .w(px(label_w))
            .flex()
            .flex_col()
            .items_center()
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .bg(t.PANEL_BG)
                    .px_1()
                    .text_color(t.TEXT)
                    .text_size(px(title_font))
                    .font_weight(FontWeight::MEDIUM)
                    .child(n.session.title.clone()),
            )
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .bg(t.PANEL_BG)
                    .px_1()
                    .text_size(px(sub_font))
                    .child(if jcode_desktop_i18n::is_zh() {
                        format!(
                            "{status} · 已完成 {}/{}",
                            n.session.completed_todos(),
                            n.session.todos.len()
                        )
                    } else {
                        format!(
                            "{status} · {}/{} done",
                            n.session.completed_todos(),
                            n.session.todos.len()
                        )
                    }),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_freezes_state_and_returns_to_live() {
        let mut graph = State::screenshot(true).graph.unwrap();
        graph.toggle_replay();
        graph.nodes.clear();
        assert_eq!(graph.playing().unwrap().1.nodes(0.).unwrap().len(), 1);
        assert_eq!(graph.playing().unwrap().1.nodes(4.9).unwrap().len(), 4);
        graph.playback.as_mut().unwrap().0 -= Duration::from_secs(5);
        assert!(graph.playing().is_none());
        graph.toggle_replay();
        graph.toggle_replay();
        assert!(graph.playing().is_none());
    }
    #[test]
    fn message_size_scales_and_stays_readable() {
        assert_eq!(pulse_radius(None), 4.);
        let radii = [1, 16, 128, 512, 2048].map(|n| pulse_radius(Some(n)));
        assert!(radii.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(pulse_radius(Some(usize::MAX)), 13.);
    }

    #[test]
    fn running_graph_animates_but_fixture_and_reduced_motion_stay_still() {
        assert!(wants_animation(true, false, false));
        assert!(!wants_animation(true, true, false));
        assert!(!wants_animation(true, false, true));
        assert!(!wants_animation(false, false, false));
        assert_eq!(graph_phase(true, false), 0.35);
        assert_eq!(graph_phase(false, true), 0.);
        assert!(edge_flows(true, false, false, false));
        assert!(edge_flows(false, true, false, true));
        assert!(!edge_flows(false, false, false, false));
        assert!(!edge_flows(true, true, true, false));
    }

    #[test]
    fn flow_radar_and_wave_geometry_stay_bounded_and_desynced() {
        assert!((flow_position(0., 0) - 0.).abs() < 1e-6);
        assert!((flow_position(0., 1) - 0.5).abs() < 1e-6);
        assert!((0..20).all(|step| {
            let phase = step as f32 * 0.37;
            (0..2).all(|bead| (0.0..1.0).contains(&flow_position(phase, bead)))
        }));
        let (inner_radius, inner_alpha) = radar_ring(0., 0, 0.);
        let (outer_radius, outer_alpha) = radar_ring(0., 1, 0.);
        assert!(outer_radius > inner_radius);
        assert!(outer_alpha < inner_alpha);
        assert!(wave_offset(0., 1.23).abs() < 1e-5);
        assert!(wave_offset(1., 1.23).abs() < 1e-4);
        assert!((wave_offset(0.5, 0.25) + 2.5).abs() < 1e-5);
    }

    #[test]
    fn todo_halo_and_worker_liquid_stay_concentric_at_every_scale() {
        for scale in [0.48, 0.85, 1., 1.6] {
            // Liquid radius: the fill canvas bounds are the circle's inner
            // box (circle minus the 2px border on each side), so both
            // derivations of the radius must agree at every zoom.
            let circle = 74. * scale;
            let inner = worker_inner_radius(circle, 2.);
            let bounds_radius = (circle - 4.) / 2.;
            assert!((inner - bounds_radius).abs() < 1e-4, "scale {scale}");
            assert!((inner + 2. - circle / 2.).abs() < 1e-4, "scale {scale}");
            // Todo dot and halo share the orbit centre exactly: no
            // padding-box (border) shift between the sibling layers.
            let dot = (12. * scale).clamp(7.5, 16.);
            let halo_pad = (4. * scale).clamp(2.5, 5.);
            let halo = dot + 2. * halo_pad;
            for (cx, cy) in [(0., 0.), (49. * scale, -20. * scale), (-33., 41.)] {
                let dot_center = (
                    swarm_centered_top_left(cx, dot) + dot / 2.,
                    swarm_centered_top_left(cy, dot) + dot / 2.,
                );
                let halo_center = (
                    swarm_centered_top_left(cx, halo) + halo / 2.,
                    swarm_centered_top_left(cy, halo) + halo / 2.,
                );
                assert!(
                    (dot_center.0 - cx).abs() < 1e-3 && (dot_center.1 - cy).abs() < 1e-3,
                    "dot off centre at scale {scale}"
                );
                assert!(
                    (halo_center.0 - dot_center.0).abs() < 1e-3
                        && (halo_center.1 - dot_center.1).abs() < 1e-3,
                    "halo not concentric with dot at scale {scale}"
                );
            }
        }
    }

    #[test]
    fn single_hint_and_missing_context_read_quietly() {
        assert!(shows_single_hint(1, false));
        assert!(!shows_single_hint(1, true));
        assert!(!shows_single_hint(2, false));
        assert!(!shows_single_hint(0, false));
        assert_eq!(fill_label(None), "—");
        assert_eq!(fill_label(Some(37.5)), "38%");
    }

    #[test]
    fn only_new_local_deliveries_animate_once() {
        let nodes = State::screenshot(true).graph.unwrap().nodes;
        let mut graph = Graph::default();
        let event = |id: &str, to: &str| {
            (
                SystemTime::now(),
                Flight {
                    id: id.into(),
                    from: "1".into(),
                    to: to.into(),
                    report: to == "0",
                    estimated_tokens: Some(32),
                },
            )
        };
        graph.refresh(nodes.clone(), vec![event("old", "0")]);
        assert!(graph.flights.is_empty());
        let events = vec![
            event("old", "0"),
            event("report", "0"),
            event("message", "2"),
            event("other", "7"),
        ];
        graph.refresh(nodes.clone(), events.clone());
        graph.refresh(nodes.clone(), vec![]);
        graph.refresh(nodes, events);
        assert_eq!(graph.flights.len(), 2);
        assert!(graph.flights[0].1.report);
        assert!(!graph.flights[1].1.report);
    }

    #[test]
    fn split_screen_wraps_fanout_symmetrically_and_fits_viewport() {
        let tiers = vec![vec![0], vec![1, 2, 3, 4, 5, 6]];
        let layout = compute_layout(&tiers, 7, 0., (620., 540.), None);
        // 6 sibling workers in a ~620px split screen fold cleanly into 3 + 3.
        let row_lens: Vec<_> = layout.visual_rows.iter().map(|(_, r)| r.len()).collect();
        assert_eq!(row_lens, vec![1, 3, 3]);
        assert!(layout.width <= 620. - 16. + 0.5);
        assert!(layout.height <= 540. - 12. + 0.5);
        assert!(
            layout.scale > 0.85,
            "expected near-native readability, got scale {}",
            layout.scale
        );
        // Coordinator stays centered and every worker circle stays inside the canvas.
        let radius = 37. * layout.scale;
        assert!((layout.positions[0].0 - layout.width / 2.).abs() < 1e-3);
        for &(x, y) in &layout.positions {
            assert!(x - radius >= 0. && x + radius <= layout.width + 0.5);
            assert!(y - radius >= 0. && y + radius <= layout.height + 0.5);
        }
    }

    #[test]
    fn wide_screen_keeps_single_worker_row_while_narrow_screen_folds_to_two_columns() {
        let tiers = vec![vec![0], vec![1, 2, 3, 4, 5, 6]];
        let wide = compute_layout(&tiers, 7, 0., (1280., 620.), None);
        let wide_lens: Vec<_> = wide.visual_rows.iter().map(|(_, r)| r.len()).collect();
        assert_eq!(wide_lens, vec![1, 6]);
        assert!((wide.scale - 1.0).abs() < 1e-4);

        let narrow = compute_layout(&tiers, 7, 0., (380., 540.), None);
        let narrow_lens: Vec<_> = narrow.visual_rows.iter().map(|(_, r)| r.len()).collect();
        assert_eq!(narrow_lens, vec![1, 2, 2, 2]);
        assert!(narrow.width <= 380. - 16. + 0.5);
        assert!(narrow.height <= 540. - 12. + 0.5);
    }

    #[test]
    fn wrapped_edges_avoid_intervening_workers() {
        let tiers = vec![vec![0], vec![1, 2, 3, 4, 5, 6]];
        let layout = compute_layout(&tiers, 7, 0., (620., 540.), None);
        // Second wrapped row is nodes 4, 5, 6 directly beneath 1, 2, 3.
        for child in [4, 5, 6] {
            let bend = compute_edge_bend(0, child, false, &layout.raw_positions, layout.cell, 0.);
            assert!(
                min_obstacle_clearance(0, child, bend, &layout.raw_positions) >= 62.,
                "link 0->{child} (bend={bend}) must clear intervening worker circles"
            );
        }
    }

    #[test]
    fn manual_zoom_clamps_and_reset_fit_restores_auto_mode() {
        let mut graph = Graph::default();
        graph.last_scale.set(0.9);
        graph.last_content.set((540., 520.));
        let scroll = ScrollHandle::new();
        graph.step_zoom(ZOOM_STEP, &scroll);
        assert!((graph.zoom_override.unwrap() - 1.05).abs() < 1e-4);
        graph.set_zoom(5.0, &scroll, None);
        assert!((graph.zoom_override.unwrap() - MAX_MANUAL_ZOOM).abs() < 1e-4);
        graph.set_zoom(0.1, &scroll, None);
        assert!((graph.zoom_override.unwrap() - MIN_MANUAL_ZOOM).abs() < 1e-4);
        graph.reset_fit(&scroll);
        assert!(graph.zoom_override.is_none());
    }
}
