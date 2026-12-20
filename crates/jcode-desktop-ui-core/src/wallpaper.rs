//! Native desktop wallpaper preferences and lightweight image indexing.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{OnceLock, PoisonError, RwLock};

pub const MIN_DIM: u8 = 20;
pub const MAX_DIM: u8 = 92;
pub const DEFAULT_DIM: u8 = 70;
pub const MAX_IMAGES: usize = 500;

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
        self
    }
}

const RENDER_DEFAULT: u8 = 0;
const RENDER_WALLPAPER: u8 = 1;
const RENDER_PURE_BLACK: u8 = 2;

/// Mirrors the active render surface for lock-free reads on every paint.
static RENDER_MODE: AtomicU8 = AtomicU8::new(RENDER_DEFAULT);
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static WALLPAPER: OnceLock<RwLock<WallpaperConfig>> = OnceLock::new();

fn state_lock() -> &'static RwLock<WallpaperConfig> {
    WALLPAPER.get_or_init(|| {
        let config = crate::config::get().wallpaper.clone().normalize();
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
    let render = match config.mode {
        WallpaperMode::PureBlack => RENDER_PURE_BLACK,
        WallpaperMode::Wallpaper if selected_exists(config) => RENDER_WALLPAPER,
        _ => RENDER_DEFAULT,
    };
    RENDER_MODE.store(render, Ordering::Release);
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

/// Active wallpaper path and dim opacity. The default and pure-black modes
/// return immediately without locking.
pub fn active_wallpaper() -> Option<(PathBuf, f32)> {
    ensure_initialized();
    if RENDER_MODE.load(Ordering::Acquire) != RENDER_WALLPAPER {
        return None;
    }
    let config = state();
    let selected = config.selected.as_deref()?;
    let path = PathBuf::from(selected);
    if !path.is_file() {
        return None;
    }
    Some((path, f32::from(effective_dim(&config)) / 100.0))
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
    commit(&mut guard, next)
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
    commit(&mut guard, next)
}

pub fn set_selected(path: Option<String>) -> Result<WallpaperConfig, String> {
    let lock = state_lock();
    let mut guard = lock.write().unwrap_or_else(PoisonError::into_inner);
    let mut next = guard.clone();
    match path.as_deref().map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            next.selected = Some(path.to_owned());
            next.mode = WallpaperMode::Wallpaper;
        }
        None => {
            next.selected = None;
            if next.mode == WallpaperMode::Wallpaper {
                next.mode = WallpaperMode::Default;
            }
        }
    }
    commit(&mut guard, next)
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
    commit(&mut guard, next)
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
    commit(&mut guard, next)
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
}
