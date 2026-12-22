//! Native desktop wallpaper preferences and lightweight image indexing.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MIN_DIM: u8 = 20;
pub const MAX_DIM: u8 = 92;
pub const DEFAULT_DIM: u8 = 70;
pub const MAX_IMAGES: usize = 500;
pub const MIN_AUTO_SWITCH_MINUTES: u64 = 1;
pub const MAX_AUTO_SWITCH_MINUTES: u64 = 24 * 60;
pub const DEFAULT_AUTO_SWITCH_MINUTES: u64 = 30;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperAutoSwitch {
    #[default]
    Off,
    Ordered,
    Random,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperMode {
    #[default]
    Default,
    Wallpaper,
    PureBlack,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct WallpaperConfig {
    pub mode: WallpaperMode,
    pub folders: Vec<String>,
    pub selected: Option<String>,
    pub dim: u8,
    pub uniform_dim: bool,
    pub dims: BTreeMap<String, u8>,
    pub auto_switch: WallpaperAutoSwitch,
    pub auto_switch_minutes: u64,
    #[serde(default)]
    pub last_switched_at: Option<u64>,
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            mode: WallpaperMode::Default,
            folders: Vec::new(),
            selected: None,
            dim: DEFAULT_DIM,
            uniform_dim: false,
            dims: BTreeMap::new(),
            auto_switch: WallpaperAutoSwitch::Off,
            auto_switch_minutes: DEFAULT_AUTO_SWITCH_MINUTES,
            last_switched_at: None,
        }
    }
}

impl WallpaperConfig {
    pub fn normalize(mut self) -> Self {
        let mut folders: Vec<String> = Vec::new();
        for folder in self.folders {
            let folder = folder.trim();
            if folder.is_empty() || folders.iter().any(|existing| same_folder(existing, folder)) {
                continue;
            }
            folders.push(folder.to_owned());
        }
        self.folders = folders;
        self.selected = self
            .selected
            .as_deref()
            .map(str::trim)
            .filter(|selected| !selected.is_empty())
            .map(str::to_owned);
        self.dim = self.dim.clamp(MIN_DIM, MAX_DIM);
        let mut dims = BTreeMap::new();
        for (path, dim) in self.dims {
            let path = path.trim();
            if path.is_empty() {
                continue;
            }
            dims.insert(path.to_owned(), dim.clamp(MIN_DIM, MAX_DIM));
        }
        self.dims = dims;
        self.auto_switch_minutes = self
            .auto_switch_minutes
            .clamp(MIN_AUTO_SWITCH_MINUTES, MAX_AUTO_SWITCH_MINUTES);
        self.last_switched_at = self.last_switched_at.filter(|&ts| ts > 0);
        self
    }
}

const RENDER_DEFAULT: u8 = 0;
const RENDER_WALLPAPER: u8 = 1;
const RENDER_PURE_BLACK: u8 = 2;
const AUTO_OFF: u8 = 0;
const AUTO_ORDERED: u8 = 1;
const AUTO_RANDOM: u8 = 2;

/// Mirrors the active render surface for lock-free reads on every paint.
static RENDER_MODE: AtomicU8 = AtomicU8::new(RENDER_DEFAULT);
static AUTO_SWITCH_MODE: AtomicU8 = AtomicU8::new(AUTO_OFF);
static AUTO_SWITCH_MINUTES: AtomicU64 = AtomicU64::new(DEFAULT_AUTO_SWITCH_MINUTES);
static RANDOM_COUNTER: AtomicU64 = AtomicU64::new(0);
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static WALLPAPER: OnceLock<RwLock<WallpaperConfig>> = OnceLock::new();
/// Lightweight mirror of the active wallpaper for per-frame reads.
/// Refreshed only when the config changes (inside `sync_render_mode`, the
/// single funnel used by initialization and every mutation path), which
/// is also the only time `path.is_file()` runs. `active_wallpaper` reads
/// just this instead of cloning the whole config and stat-ing per frame.
static ACTIVE_WALLPAPER_CACHE: OnceLock<RwLock<Option<(PathBuf, f32)>>> = OnceLock::new();

fn active_wallpaper_cache() -> &'static RwLock<Option<(PathBuf, f32)>> {
    ACTIVE_WALLPAPER_CACHE.get_or_init(|| RwLock::new(None))
}

#[derive(Clone, Copy, Debug)]
struct SwitchClock {
    instant: Instant,
    /// Elapsed wall-clock time already accumulated before `instant` (restored
    /// from `last_switched_at` across Desktop restarts/hot-reloads).
    prior_elapsed: Duration,
}

impl SwitchClock {
    fn now() -> Self {
        Self {
            instant: Instant::now(),
            prior_elapsed: Duration::ZERO,
        }
    }

    fn from_persisted(last_switched_at: Option<u64>, now_unix: u64, now: Instant) -> Self {
        let max_carry = MAX_AUTO_SWITCH_MINUTES
            .saturating_mul(60)
            .saturating_add(60);
        let prior_secs = last_switched_at
            .filter(|&ts| ts > 0 && now_unix >= ts)
            .map(|ts| now_unix.saturating_sub(ts).min(max_carry))
            .unwrap_or(0);
        Self {
            instant: now,
            prior_elapsed: Duration::from_secs(prior_secs),
        }
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.prior_elapsed
            .saturating_add(now.saturating_duration_since(self.instant))
    }
}

static LAST_SWITCH: OnceLock<Mutex<SwitchClock>> = OnceLock::new();

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn last_switch_lock() -> &'static Mutex<SwitchClock> {
    LAST_SWITCH.get_or_init(|| Mutex::new(SwitchClock::now()))
}

fn seed_switch_clock(last_switched_at: Option<u64>, now_unix: u64, now: Instant) {
    let mut guard = last_switch_lock()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = SwitchClock::from_persisted(last_switched_at, now_unix, now);
}

fn mark_switched_at(now: Instant) {
    let mut guard = last_switch_lock()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = SwitchClock {
        instant: now,
        prior_elapsed: Duration::ZERO,
    };
}

fn mark_switched_now() {
    mark_switched_at(Instant::now());
}

/// Seconds remaining until the next automatic wallpaper switch, or `None` when
/// automatic rotation is inactive.
pub fn remaining_auto_switch_secs() -> Option<u64> {
    remaining_auto_switch_secs_at(Instant::now())
}

fn remaining_auto_switch_secs_at(now: Instant) -> Option<u64> {
    ensure_initialized();
    if RENDER_MODE.load(Ordering::Acquire) != RENDER_WALLPAPER
        || AUTO_SWITCH_MODE.load(Ordering::Acquire) == AUTO_OFF
    {
        return None;
    }
    let interval_secs = AUTO_SWITCH_MINUTES
        .load(Ordering::Acquire)
        .clamp(MIN_AUTO_SWITCH_MINUTES, MAX_AUTO_SWITCH_MINUTES)
        .saturating_mul(60);
    let elapsed_secs = last_switch_lock()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .elapsed(now)
        .as_secs();
    Some(interval_secs.saturating_sub(elapsed_secs))
}

fn state_lock() -> &'static RwLock<WallpaperConfig> {
    WALLPAPER.get_or_init(|| {
        let config = crate::config::get().wallpaper.clone().normalize();
        seed_switch_clock(config.last_switched_at, now_unix_secs(), Instant::now());
        sync_render_mode(&config);
        INITIALIZED.store(true, Ordering::Release);
        RwLock::new(config)
    })
}

#[inline]
fn ensure_initialized() {
    if !INITIALIZED.load(Ordering::Acquire) {
        let _ = state_lock();
    }
}

fn sync_render_mode(config: &WallpaperConfig) {
    // One `is_file()` check feeds both the render mode and the active
    // wallpaper cache, so per-frame reads never touch the filesystem.
    let active = match config.mode {
        WallpaperMode::Wallpaper => config
            .selected
            .as_deref()
            .filter(|selected| !selected.is_empty() && Path::new(selected).is_file())
            .map(|selected| {
                (
                    PathBuf::from(selected),
                    f32::from(effective_dim(config)) / 100.0,
                )
            }),
        _ => None,
    };
    let render = match config.mode {
        WallpaperMode::PureBlack => RENDER_PURE_BLACK,
        WallpaperMode::Wallpaper if active.is_some() => RENDER_WALLPAPER,
        _ => RENDER_DEFAULT,
    };
    *active_wallpaper_cache()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = active;
    RENDER_MODE.store(render, Ordering::Release);
    let auto = match config.auto_switch {
        WallpaperAutoSwitch::Off => AUTO_OFF,
        WallpaperAutoSwitch::Ordered => AUTO_ORDERED,
        WallpaperAutoSwitch::Random => AUTO_RANDOM,
    };
    AUTO_SWITCH_MODE.store(auto, Ordering::Release);
    AUTO_SWITCH_MINUTES.store(
        config
            .auto_switch_minutes
            .clamp(MIN_AUTO_SWITCH_MINUTES, MAX_AUTO_SWITCH_MINUTES),
        Ordering::Release,
    );
}

pub fn state() -> WallpaperConfig {
    state_lock()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Lock-free render state for `Theme` surface helpers.
pub fn render_surface_mode() -> WallpaperMode {
    ensure_initialized();
    match RENDER_MODE.load(Ordering::Acquire) {
        RENDER_WALLPAPER => WallpaperMode::Wallpaper,
        RENDER_PURE_BLACK => WallpaperMode::PureBlack,
        _ => WallpaperMode::Default,
    }
}

pub fn is_pure_black_mode() -> bool {
    ensure_initialized();
    RENDER_MODE.load(Ordering::Acquire) == RENDER_PURE_BLACK
}

/// Active wallpaper path and dim opacity, served from the lightweight
/// cache refreshed on every config change. No config clone and no
/// `is_file()` syscall on this per-frame path.
pub fn active_wallpaper() -> Option<(PathBuf, f32)> {
    ensure_initialized();
    active_wallpaper_cache()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn accent_cache() -> &'static Mutex<Option<(PathBuf, Option<gpui::Rgba>)>> {
    static CACHE: OnceLock<Mutex<Option<(PathBuf, Option<gpui::Rgba>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    let hue = if chroma <= f32::EPSILON {
        0.0
    } else if (max - r).abs() <= f32::EPSILON {
        ((g - b) / chroma).rem_euclid(6.0) * 60.0
    } else if (max - g).abs() <= f32::EPSILON {
        ((b - r) / chroma + 2.0) * 60.0
    } else {
        ((r - g) / chroma + 4.0) * 60.0
    };
    let saturation = if max <= f32::EPSILON {
        0.0
    } else {
        chroma / max
    };
    (hue, saturation, max)
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> (f32, f32, f32) {
    let h = (hue.rem_euclid(360.0)) / 60.0;
    let chroma = value * saturation;
    let x = chroma * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h.floor() as i32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = value - chroma;
    (r + m, g + m, b + m)
}

/// Sample a single representative accent color from a wallpaper image. The
/// result is biased toward saturated, mid-bright pixels and lifted into a
/// usable pastel accent range for the dark translucent Glass theme.
fn derive_accent_from_path(path: &Path) -> Option<gpui::Rgba> {
    let image = image::open(path).ok()?;
    let small = image.thumbnail(64, 64).to_rgba8();
    const BINS: usize = 24;
    let mut weights = [0f64; BINS];
    let mut counts = [0u32; BINS];
    let mut sums = [[0f64; 3]; BINS];
    for pixel in small.pixels() {
        let [r, g, b, _] = pixel.0;
        let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
        let max = rf.max(gf).max(bf);
        let min = rf.min(gf).min(bf);
        let chroma = max - min;
        if max < 0.12 || chroma < 0.08 {
            continue;
        }
        let (hue, saturation, _) = rgb_to_hsv(rf, gf, bf);
        let bin = ((hue / 360.0 * BINS as f32).floor() as usize).min(BINS - 1);
        let weight = (saturation as f64) * (max as f64).powi(2);
        weights[bin] += weight;
        counts[bin] += 1;
        sums[bin][0] += rf as f64 * weight;
        sums[bin][1] += gf as f64 * weight;
        sums[bin][2] += bf as f64 * weight;
    }
    let (best_bin, best_weight) = weights
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(index, weight)| (index, *weight))?;
    let total_colored: u32 = counts.iter().sum();
    if best_weight <= 0.0 || total_colored < 24 || counts[best_bin] < 4 {
        return None;
    }
    let weight = weights[best_bin];
    let r = (sums[best_bin][0] / weight) as f32;
    let g = (sums[best_bin][1] / weight) as f32;
    let b = (sums[best_bin][2] / weight) as f32;
    let (hue, saturation, value) = rgb_to_hsv(r, g, b);
    let saturation = (saturation * 1.18).clamp(0.42, 0.72);
    let value = (value * 1.22).clamp(0.72, 0.92);
    let (r, g, b) = hsv_to_rgb(hue, saturation, value);
    Some(gpui::Rgba {
        r,
        g,
        b,
        a: 1.0,
    })
}

/// Wallpaper-derived accent color for the Glass theme, cached per image path.
/// Returns `None` in non-wallpaper modes or for grayscale images.
pub fn derived_accent() -> Option<gpui::Rgba> {
    let (path, _) = active_wallpaper()?;
    {
        let cache = accent_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((cached_path, color)) = cache.as_ref()
            && cached_path == &path
        {
            return *color;
        }
    }
    let color = derive_accent_from_path(&path);
    *accent_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some((path, color));
    color
}

pub fn effective_dim(config: &WallpaperConfig) -> u8 {
    let dim = if config.uniform_dim {
        config.dim
    } else {
        config
            .selected
            .as_deref()
            .and_then(|selected| config.dims.get(selected).copied())
            .unwrap_or(config.dim)
    };
    dim.clamp(MIN_DIM, MAX_DIM)
}

/// Single-level folder scan, capped at `MAX_IMAGES`, sorted by file name and
/// full path. The selected image is included when it exists on disk.
pub fn list_images(config: &WallpaperConfig) -> Vec<PathBuf> {
    let mut images: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(selected) = config.selected.as_deref() {
        let path = Path::new(selected);
        if path.is_file() && seen.insert(image_key(path)) {
            images.push(path.to_path_buf());
        }
    }
    for folder in &config.folders {
        if images.len() >= MAX_IMAGES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut folder_images = Vec::new();
        for entry in entries.flatten() {
            if images.len() + folder_images.len() >= MAX_IMAGES {
                break;
            }
            let path = entry.path();
            let is_file = entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or_else(|_| path.is_file());
            if is_file && is_supported_image(&path) {
                folder_images.push(path);
            }
        }
        folder_images.sort_by(|left, right| image_sort_key(left).cmp(&image_sort_key(right)));
        for path in folder_images {
            if images.len() >= MAX_IMAGES {
                break;
            }
            if seen.insert(image_key(&path)) {
                images.push(path);
            }
        }
    }
    images.sort_by(|left, right| image_sort_key(left).cmp(&image_sort_key(right)));
    images
}

fn commit(guard: &mut WallpaperConfig, next: WallpaperConfig) -> Result<WallpaperConfig, String> {
    let next = next.normalize();
    if next == *guard {
        sync_render_mode(&next);
        return Ok(guard.clone());
    }
    crate::config::persist_wallpaper(&next)?;
    sync_render_mode(&next);
    *guard = next.clone();
    Ok(next)
}

fn apply_mode(config: &mut WallpaperConfig, mode: WallpaperMode) {
    match mode {
        WallpaperMode::Wallpaper => {
            if !selected_exists(config) {
                if let Some(first) = list_images(config).into_iter().next() {
                    config.selected = Some(path_to_string(&first));
                }
            }
            config.mode = if selected_exists(config) {
                WallpaperMode::Wallpaper
            } else {
                WallpaperMode::Default
            };
        }
        other => config.mode = other,
    }
}

pub fn set_mode(mode: WallpaperMode) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    apply_mode(&mut next, mode);
    if next.mode == WallpaperMode::Wallpaper {
        next.last_switched_at = Some(now_unix_secs());
    }
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

pub fn toggle_mode() -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    let target = match next.mode {
        WallpaperMode::Wallpaper => WallpaperMode::Default,
        WallpaperMode::Default | WallpaperMode::PureBlack => WallpaperMode::Wallpaper,
    };
    apply_mode(&mut next, target);
    if next.mode == WallpaperMode::Wallpaper {
        next.last_switched_at = Some(now_unix_secs());
    }
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

pub fn set_selected(path: Option<String>) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    match path.as_deref().map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            next.selected = Some(path.to_owned());
            next.mode = WallpaperMode::Wallpaper;
            next.last_switched_at = Some(now_unix_secs());
        }
        None => {
            next.selected = None;
            if next.mode == WallpaperMode::Wallpaper {
                next.mode = WallpaperMode::Default;
            }
        }
    }
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

pub fn set_dim(dim: u8) -> Result<WallpaperConfig, String> {
    let dim = dim.clamp(MIN_DIM, MAX_DIM);
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    next.dim = dim;
    if !next.uniform_dim {
        if let Some(selected) = next.selected.clone() {
            next.dims.insert(selected, dim);
        }
    }
    commit(&mut guard, next)
}

pub fn set_uniform_dim(uniform: bool) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    next.uniform_dim = uniform;
    commit(&mut guard, next)
}

pub fn add_folder(folder: String) -> Result<WallpaperConfig, String> {
    let folder = folder.trim();
    if folder.is_empty() {
        return Err("Wallpaper folder cannot be empty.".to_string());
    }
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    if !next
        .folders
        .iter()
        .any(|existing| same_folder(existing, folder))
    {
        next.folders.push(folder.to_owned());
    }
    if !selected_exists(&next) {
        if let Some(first) = list_images(&next).into_iter().next() {
            next.selected = Some(path_to_string(&first));
            next.mode = WallpaperMode::Wallpaper;
        }
    }
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

pub fn remove_folder(folder: &str) -> Result<WallpaperConfig, String> {
    let folder = folder.trim();
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    next.folders
        .retain(|existing| !same_folder(existing, folder));
    if next.mode == WallpaperMode::Wallpaper && !selected_exists(&next) {
        match list_images(&next).into_iter().next() {
            Some(first) => next.selected = Some(path_to_string(&first)),
            None => {
                next.selected = None;
                next.mode = WallpaperMode::Default;
            }
        }
    }
    commit(&mut guard, next)
}

pub fn cycle_image(step: i32) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    let images = list_images(&next);
    if images.is_empty() {
        return Ok(guard.clone());
    }
    let len = images.len() as i64;
    let index = match images
        .iter()
        .position(|path| path_matches_selected(path, next.selected.as_deref()))
    {
        Some(current) => (current as i64 + i64::from(step)).rem_euclid(len) as usize,
        None if step < 0 => (len - 1) as usize,
        None => 0,
    };
    next.selected = Some(path_to_string(&images[index]));
    next.mode = WallpaperMode::Wallpaper;
    next.last_switched_at = Some(now_unix_secs());
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

fn next_random_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos() as u64);
    let counter = RANDOM_COUNTER.fetch_add(1, Ordering::Relaxed);
    // SplitMix64 finalizer so consecutive or coarse-clock calls stay well-mixed.
    let mut z = nanos.wrapping_add(counter.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn pick_random_index(len: usize, current: Option<usize>, seed: u64) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if len == 1 {
        return Some(0);
    }
    match current.filter(|&index| index < len) {
        Some(current) => {
            let offset = (seed as usize) % (len - 1);
            Some(if offset >= current {
                offset + 1
            } else {
                offset
            })
        }
        None => Some((seed as usize) % len),
    }
}

fn select_next_image(
    images: &[PathBuf],
    selected: Option<&str>,
    auto_switch: WallpaperAutoSwitch,
    seed: u64,
) -> Option<PathBuf> {
    if images.len() < 2 {
        return None;
    }
    let current = images
        .iter()
        .position(|path| path_matches_selected(path, selected));
    let index = match auto_switch {
        WallpaperAutoSwitch::Off => return None,
        WallpaperAutoSwitch::Ordered => match current {
            Some(current) => (current + 1) % images.len(),
            None => 0,
        },
        WallpaperAutoSwitch::Random => pick_random_index(images.len(), current, seed)?,
    };
    images.get(index).cloned()
}

pub fn cycle_random_image() -> Result<WallpaperConfig, String> {
    cycle_random_image_with_seed(next_random_seed())
}

fn cycle_random_image_with_seed(seed: u64) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    let images = list_images(&next);
    let current = images
        .iter()
        .position(|path| path_matches_selected(path, next.selected.as_deref()));
    let Some(index) = pick_random_index(images.len(), current, seed) else {
        return Ok(guard.clone());
    };
    next.selected = Some(path_to_string(&images[index]));
    next.mode = WallpaperMode::Wallpaper;
    next.last_switched_at = Some(now_unix_secs());
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

/// Advance the active wallpaper when automatic rotation is due.
///
/// Fast-paths without acquiring the config RwLock when Wallpaper mode or
/// automatic switching is off, and shares one process-wide timer across
/// windows so multiple windows never double-advance.
pub fn maybe_auto_switch() -> Result<bool, String> {
    maybe_auto_switch_at(Instant::now(), next_random_seed())
}

fn maybe_auto_switch_at(now: Instant, seed: u64) -> Result<bool, String> {
    ensure_initialized();
    if RENDER_MODE.load(Ordering::Acquire) != RENDER_WALLPAPER
        || AUTO_SWITCH_MODE.load(Ordering::Acquire) == AUTO_OFF
    {
        return Ok(false);
    }
    let interval = Duration::from_secs(
        AUTO_SWITCH_MINUTES
            .load(Ordering::Acquire)
            .clamp(MIN_AUTO_SWITCH_MINUTES, MAX_AUTO_SWITCH_MINUTES)
            .saturating_mul(60),
    );
    {
        let mut last = last_switch_lock()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.elapsed(now) < interval {
            return Ok(false);
        }
        // Claim this rotation slot immediately so sibling windows wait for
        // the next interval and single-image folders are not rescanned every second.
        *last = SwitchClock {
            instant: now,
            prior_elapsed: Duration::ZERO,
        };
    }
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    if guard.mode != WallpaperMode::Wallpaper || guard.auto_switch == WallpaperAutoSwitch::Off {
        return Ok(false);
    }
    let images = list_images(&guard);
    let Some(target) =
        select_next_image(&images, guard.selected.as_deref(), guard.auto_switch, seed)
    else {
        return Ok(false);
    };
    let mut next = guard.clone();
    next.selected = Some(path_to_string(&target));
    next.mode = WallpaperMode::Wallpaper;
    next.last_switched_at = Some(now_unix_secs());
    commit(&mut guard, next)?;
    Ok(true)
}

pub fn set_auto_switch(mode: WallpaperAutoSwitch) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    next.auto_switch = mode;
    if mode != WallpaperAutoSwitch::Off {
        next.last_switched_at = Some(now_unix_secs());
    }
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

pub fn set_auto_switch_minutes(minutes: u64) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    next.auto_switch_minutes = minutes.clamp(MIN_AUTO_SWITCH_MINUTES, MAX_AUTO_SWITCH_MINUTES);
    next.last_switched_at = Some(now_unix_secs());
    let updated = commit(&mut guard, next)?;
    mark_switched_now();
    Ok(updated)
}

fn selected_exists(config: &WallpaperConfig) -> bool {
    config
        .selected
        .as_deref()
        .is_some_and(|selected| !selected.is_empty() && Path::new(selected).is_file())
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn same_folder(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        left.to_lowercase() == right.to_lowercase()
    } else {
        left == right
    }
}

fn image_key(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn path_matches_selected(path: &Path, selected: Option<&str>) -> bool {
    selected.is_some_and(|selected| image_key(Path::new(selected)) == image_key(path))
}

fn image_sort_key(path: &Path) -> (String, String) {
    (
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path.to_string_lossy().into_owned(),
    )
}

fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif"
            )
        })
}

#[cfg(test)]
pub(crate) fn test_state_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
fn reset_test_state() {
    let lock = state_lock();
    let mut state = lock.write().unwrap_or_else(PoisonError::into_inner);
    *state = WallpaperConfig::default();
    sync_render_mode(&state);
    mark_switched_now();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_image(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"not-a-real-image").unwrap();
    }

    fn path_string(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn effective_dim_uses_per_image_override_unless_uniform() {
        let mut config = WallpaperConfig {
            selected: Some("a.png".to_string()),
            dim: 60,
            uniform_dim: false,
            dims: BTreeMap::from([("a.png".to_string(), 45), ("b.png".to_string(), 90)]),
            ..Default::default()
        };
        assert_eq!(effective_dim(&config), 45);
        config.selected = Some("b.png".to_string());
        assert_eq!(effective_dim(&config), 90);
        config.selected = Some("c.png".to_string());
        assert_eq!(effective_dim(&config), 60);
        config.uniform_dim = true;
        assert_eq!(effective_dim(&config), 60);

        let clamp_check = WallpaperConfig {
            dim: 5,
            selected: Some("a.png".to_string()),
            dims: BTreeMap::from([("a.png".to_string(), 200)]),
            ..Default::default()
        };
        assert_eq!(effective_dim(&clamp_check), 92);
        let normalized = clamp_check.normalize();
        assert_eq!(normalized.dim, 20);
        assert_eq!(normalized.dims["a.png"], 92);
    }

    #[test]
    fn list_images_scans_folders_and_sorts_deterministically() {
        let _guard = test_state_lock();
        reset_test_state();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("wallpapers");
        write_image(&folder.join("b.PNG"));
        write_image(&folder.join("a.jpg"));
        write_image(&folder.join("notes.txt"));
        let extra = dir.path().join("extra").join("selected.bmp");
        write_image(&extra);

        let folder_string = path_string(&folder);
        let selected_string = path_string(&extra);
        let config = WallpaperConfig {
            folders: vec![folder_string.clone(), folder_string],
            selected: Some(selected_string),
            ..Default::default()
        }
        .normalize();
        assert_eq!(config.folders.len(), 1);

        let images = list_images(&config);
        let names: Vec<String> = images
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.jpg", "b.PNG", "selected.bmp"]);
        reset_test_state();
    }

    #[test]
    fn add_folder_and_cycle_image_wrap_and_activate_wallpaper() {
        let _guard = test_state_lock();
        reset_test_state();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("walls");
        let first = folder.join("a.png");
        let second = folder.join("b.png");
        write_image(&first);
        write_image(&second);
        let first_string = path_string(&first);
        let second_string = path_string(&second);

        let config = add_folder(path_string(&folder)).unwrap();
        assert_eq!(config.mode, WallpaperMode::Wallpaper);
        assert_eq!(config.selected.as_deref(), Some(first_string.as_str()));
        assert_eq!(render_surface_mode(), WallpaperMode::Wallpaper);
        assert!(active_wallpaper().is_some());

        let next = cycle_image(1).unwrap();
        assert_eq!(next.selected.as_deref(), Some(second_string.as_str()));
        assert_eq!(state(), next);
        let wrapped = cycle_image(1).unwrap();
        assert_eq!(wrapped.selected.as_deref(), Some(first_string.as_str()));
        let previous = cycle_image(-1).unwrap();
        assert_eq!(previous.selected.as_deref(), Some(second_string.as_str()));
        reset_test_state();
        assert_eq!(render_surface_mode(), WallpaperMode::Default);
        assert!(active_wallpaper().is_none());
    }

    #[test]
    fn mode_changes_sync_lock_free_render_state() {
        let _guard = test_state_lock();
        reset_test_state();
        let config = set_mode(WallpaperMode::PureBlack).unwrap();
        assert_eq!(config.mode, WallpaperMode::PureBlack);
        assert_eq!(render_surface_mode(), WallpaperMode::PureBlack);
        assert!(is_pure_black_mode());
        assert!(active_wallpaper().is_none());
        let toggled = toggle_mode().unwrap();
        assert_eq!(toggled.mode, WallpaperMode::Default);
        assert_eq!(render_surface_mode(), WallpaperMode::Default);
        assert!(!is_pure_black_mode());
        reset_test_state();
    }

    #[test]
    fn active_wallpaper_cache_syncs_on_selection_dim_and_mode_changes() {
        let _guard = test_state_lock();
        reset_test_state();
        assert!(active_wallpaper().is_none());
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("wall.png");
        write_image(&image);
        let image_string = path_string(&image);

        // Selecting an existing file activates it with the default dim.
        set_selected(Some(image_string.clone())).unwrap();
        assert_eq!(
            active_wallpaper(),
            Some((image.clone(), f32::from(DEFAULT_DIM) / 100.0))
        );

        // A dim change flows through the same cache without re-selection.
        set_dim(33).unwrap();
        assert_eq!(active_wallpaper(), Some((image.clone(), 0.33)));

        // Leaving wallpaper mode clears the cache; returning restores it.
        set_mode(WallpaperMode::Default).unwrap();
        assert!(active_wallpaper().is_none());
        set_mode(WallpaperMode::Wallpaper).unwrap();
        assert_eq!(active_wallpaper(), Some((image.clone(), 0.33)));

        // A selected path that is not a file never enters the cache.
        let missing = dir.path().join("missing.png");
        set_selected(Some(path_string(&missing))).unwrap();
        assert!(active_wallpaper().is_none());
        assert_ne!(render_surface_mode(), WallpaperMode::Wallpaper);

        // Clearing the selection also clears the cache.
        set_selected(Some(image_string)).unwrap();
        assert!(active_wallpaper().is_some());
        set_selected(None).unwrap();
        assert!(active_wallpaper().is_none());
        reset_test_state();
        assert!(active_wallpaper().is_none());
    }

    #[test]
    fn pick_random_index_excludes_current_uniformly() {
        assert_eq!(pick_random_index(0, None, 0), None);
        assert_eq!(pick_random_index(1, Some(0), 42), Some(0));
        for current in 0..4 {
            let picked: Vec<usize> = (0..3)
                .map(|seed| pick_random_index(4, Some(current), seed).unwrap())
                .collect();
            assert!(!picked.contains(&current));
            let unique: HashSet<usize> = picked.into_iter().collect();
            assert_eq!(unique.len(), 3);
        }
    }

    #[test]
    fn cycle_random_image_avoids_repeating_current_and_activates_wallpaper() {
        let _guard = test_state_lock();
        reset_test_state();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("walls");
        let first = folder.join("a.png");
        let second = folder.join("b.png");
        let third = folder.join("c.png");
        write_image(&first);
        write_image(&second);
        write_image(&third);

        let initial = add_folder(path_string(&folder)).unwrap();
        let initial_selected = initial.selected.clone().unwrap();
        for seed in 0..10u64 {
            let before = state().selected.unwrap();
            let next = cycle_random_image_with_seed(seed).unwrap();
            assert_eq!(next.mode, WallpaperMode::Wallpaper);
            assert_ne!(next.selected.as_deref(), Some(before.as_str()));
        }
        assert!(!initial_selected.is_empty());
        reset_test_state();
    }

    #[test]
    fn auto_switch_rotates_ordered_and_random_only_when_due_in_wallpaper_mode() {
        let _guard = test_state_lock();
        reset_test_state();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("walls");
        let first = folder.join("a.png");
        let second = folder.join("b.png");
        let third = folder.join("c.png");
        write_image(&first);
        write_image(&second);
        write_image(&third);
        let first_s = path_string(&first);
        let second_s = path_string(&second);
        let third_s = path_string(&third);

        add_folder(path_string(&folder)).unwrap();
        let base = Instant::now();
        mark_switched_at(base);

        // Off by default: never rotates even after a long interval.
        assert!(!maybe_auto_switch_at(base + Duration::from_secs(3600), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(first_s.as_str()));

        // Ordered mode with 1-minute interval.
        let cfg = set_auto_switch(WallpaperAutoSwitch::Ordered).unwrap();
        assert_eq!(cfg.auto_switch, WallpaperAutoSwitch::Ordered);
        let cfg = set_auto_switch_minutes(0).unwrap();
        assert_eq!(cfg.auto_switch_minutes, MIN_AUTO_SWITCH_MINUTES);
        mark_switched_at(base);

        assert!(!maybe_auto_switch_at(base + Duration::from_secs(59), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(first_s.as_str()));

        assert!(maybe_auto_switch_at(base + Duration::from_secs(60), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(second_s.as_str()));

        // Same timestamp does not double-advance (multi-window protection).
        assert!(!maybe_auto_switch_at(base + Duration::from_secs(60), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(second_s.as_str()));

        assert!(maybe_auto_switch_at(base + Duration::from_secs(120), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(third_s.as_str()));

        // Random mode avoids repeating the active image.
        set_auto_switch(WallpaperAutoSwitch::Random).unwrap();
        mark_switched_at(base);
        assert!(maybe_auto_switch_at(base + Duration::from_secs(60), 0).unwrap());
        assert_ne!(state().selected.as_deref(), Some(third_s.as_str()));

        // Non-wallpaper mode pauses automatic switching.
        let selected_before_pause = state().selected.clone();
        set_mode(WallpaperMode::PureBlack).unwrap();
        mark_switched_at(base);
        assert!(!maybe_auto_switch_at(base + Duration::from_secs(3600), 2).unwrap());
        assert_eq!(state().selected, selected_before_pause);

        // Upper bound clamp.
        let clamped = set_auto_switch_minutes(99_999).unwrap();
        assert_eq!(clamped.auto_switch_minutes, MAX_AUTO_SWITCH_MINUTES);
        reset_test_state();
    }

    #[test]
    fn auto_switch_clock_resumes_from_persisted_timestamp_across_restarts() {
        let _guard = test_state_lock();
        reset_test_state();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("walls");
        let first = folder.join("a.png");
        let second = folder.join("b.png");
        write_image(&first);
        write_image(&second);
        let first_s = path_string(&first);
        let second_s = path_string(&second);

        add_folder(path_string(&folder)).unwrap();
        set_auto_switch(WallpaperAutoSwitch::Ordered).unwrap();
        set_auto_switch_minutes(1).unwrap();

        let base = Instant::now();
        // Simulate a restart 40 seconds after the previous switch.
        seed_switch_clock(Some(1_000), 1_040, base);
        assert_eq!(remaining_auto_switch_secs_at(base), Some(20));
        assert!(!maybe_auto_switch_at(base + Duration::from_secs(19), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(first_s.as_str()));

        // Remaining 20s elapse -> rotates without waiting a full fresh minute.
        assert!(maybe_auto_switch_at(base + Duration::from_secs(20), 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(second_s.as_str()));
        assert!(state().last_switched_at.is_some());

        // Simulate a restart well after the interval elapsed -> rotates immediately.
        seed_switch_clock(Some(1_000), 5_000, base);
        assert_eq!(remaining_auto_switch_secs_at(base), Some(0));
        assert!(maybe_auto_switch_at(base, 1).unwrap());
        assert_eq!(state().selected.as_deref(), Some(first_s.as_str()));

        reset_test_state();
    }

    #[test]
    fn derived_accent_samples_saturated_pixels_and_skips_grayscale() {
        let dir = tempfile::tempdir().unwrap();
        let colorful = dir.path().join("colorful.png");
        let image = image::RgbaImage::from_pixel(16, 16, image::Rgba([230, 120, 40, 255]));
        image.save(&colorful).unwrap();
        let accent = derive_accent_from_path(&colorful).expect("colorful wall has an accent");
        assert!(accent.r > accent.g && accent.g > accent.b, "expected warm accent: {accent:?}");
        assert!((accent.a - 1.0).abs() < f32::EPSILON);

        let gray = dir.path().join("gray.png");
        let image = image::RgbaImage::from_pixel(16, 16, image::Rgba([128, 128, 128, 255]));
        image.save(&gray).unwrap();
        assert!(derive_accent_from_path(&gray).is_none());
    }
}
