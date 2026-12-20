//! Native GPU-backed desktop wallpaper backdrop and the Theme sidebar controls.
//! The backdrop mounts nothing unless a wallpaper image is active, so Default
//! and Pure Black keep the original lightweight paint path.
use super::*;

/// GPU wallpaper layer plus its dim scrim. Returns `None` without a lock when
/// the active mode is not Wallpaper or no selected image exists.
pub(super) fn render_backdrop() -> Option<gpui::AnyElement> {
    let (path, dim_alpha) = crate::wallpaper::active_wallpaper()?;
    Some(
        div()
            .debug_selector(|| "workspace-wallpaper-backdrop".into())
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                gpui::img(path)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(gpui::black().opacity(dim_alpha)),
            )
            .into_any_element(),
    )
}

fn supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif"
            )
        })
}

fn pill(
    id: String,
    selector: String,
    label: gpui::SharedString,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    let theme = Theme::global();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .px_2()
        .py(px(3.0))
        .rounded_full()
        .cursor_pointer()
        .text_size(px(10.5))
        .when(active, |el| {
            el.bg(theme.ACCENT_DIM).text_color(theme.ACCENT)
        })
        .when(!active, |el| el.bg(theme.PANEL_BG).text_color(theme.TEXT_DIM))
        .hover(|el| el.text_color(theme.TEXT))
        .child(label)
}

impl Workspace {
    fn log_wallpaper_error(action: &str, error: String) {
        eprintln!("wallpaper: failed to {action}: {error}");
    }

    /// Repaint every translucent surface in the same frame as a wallpaper change.
    pub(super) fn notify_wallpaper_changed(&mut self, cx: &mut Context<Self>) {
        let panels: Vec<_> = self
            .slots
            .iter()
            .filter(|slot| !slot.closing)
            .map(|slot| slot.panel.clone())
            .collect();
        for panel in panels {
            panel.update(cx, |_, cx| cx.notify());
        }
        cx.refresh_windows();
        cx.notify();
    }

    pub(super) fn toggle_wallpaper_action(
        &mut self,
        _: &ToggleWallpaper,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_active =
            crate::wallpaper::state().mode == crate::wallpaper::WallpaperMode::Wallpaper;
        match crate::wallpaper::toggle_mode() {
            Ok(config) => {
                if !was_active && config.mode != crate::wallpaper::WallpaperMode::Wallpaper {
                    // No usable image yet: reveal the Theme controls so the user
                    // can pick a folder or image.
                    self.sidebar_view = SidebarView::Theme;
                    if !self.single_panel {
                        self.show_sidebar = true;
                        self.compact_sidebar_open =
                            responsive::is_compact(f32::from(window.viewport_size().width));
                    }
                }
            }
            Err(error) => Self::log_wallpaper_error("toggle mode", error),
        }
        self.notify_wallpaper_changed(cx);
    }

    pub(super) fn prev_wallpaper_action(
        &mut self,
        _: &PrevWallpaper,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_wallpaper(-1, cx);
    }

    pub(super) fn next_wallpaper_action(
        &mut self,
        _: &NextWallpaper,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_wallpaper(1, cx);
    }

    fn step_wallpaper(&mut self, step: i32, cx: &mut Context<Self>) {
        if let Err(error) = crate::wallpaper::cycle_image(step) {
            Self::log_wallpaper_error("cycle image", error);
        }
        self.notify_wallpaper_changed(cx);
    }

    pub(super) fn pick_wallpaper_folder(&mut self, cx: &mut Context<Self>) {
        let prompt = if jcode_desktop_i18n::is_zh() {
            "选择壁纸文件夹"
        } else {
            "Choose wallpaper folder"
        };
        let selection = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |workspace, cx| match selection.await {
            Ok(Ok(Some(paths))) => {
                let Some(path) = paths.into_iter().find(|path| path.is_dir()) else {
                    return;
                };
                let folder = path.to_string_lossy().into_owned();
                let _ = workspace.update(cx, |this, cx| {
                    if let Err(error) = crate::wallpaper::add_folder(folder) {
                        Self::log_wallpaper_error("add folder", error);
                    }
                    this.notify_wallpaper_changed(cx);
                });
            }
            Ok(Ok(None)) => {}
            Err(_) | Ok(Err(_)) => {
                eprintln!("wallpaper: folder picker unavailable");
            }
        })
        .detach();
    }

    pub(super) fn pick_wallpaper_image(&mut self, cx: &mut Context<Self>) {
        let prompt = if jcode_desktop_i18n::is_zh() {
            "选择壁纸图片"
        } else {
            "Choose wallpaper image"
        };
        let selection = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |workspace, cx| match selection.await {
            Ok(Ok(Some(paths))) => {
                let Some(path) = paths.into_iter().find(|path| path.is_file()) else {
                    return;
                };
                if !supported_image(&path) {
                    eprintln!("wallpaper: unsupported image format {}", path.display());
                    return;
                }
                let image = path.to_string_lossy().into_owned();
                let _ = workspace.update(cx, |this, cx| {
                    if let Err(error) = crate::wallpaper::set_selected(Some(image)) {
                        Self::log_wallpaper_error("set image", error);
                    }
                    this.notify_wallpaper_changed(cx);
                });
            }
            Ok(Ok(None)) => {}
            Err(_) | Ok(Err(_)) => {
                eprintln!("wallpaper: image picker unavailable");
            }
        })
        .detach();
    }

    fn set_wallpaper_mode(&mut self, mode: crate::wallpaper::WallpaperMode, cx: &mut Context<Self>) {
        if let Err(error) = crate::wallpaper::set_mode(mode) {
            Self::log_wallpaper_error("set mode", error);
        }
        self.notify_wallpaper_changed(cx);
    }

    fn adjust_wallpaper_dim(&mut self, delta: i32, cx: &mut Context<Self>) {
        let config = crate::wallpaper::state();
        let current = i32::from(crate::wallpaper::effective_dim(&config));
        let next = (current + delta).clamp(
            i32::from(crate::wallpaper::MIN_DIM),
            i32::from(crate::wallpaper::MAX_DIM),
        ) as u8;
        self.set_wallpaper_dim(next, cx);
    }

    fn set_wallpaper_dim(&mut self, dim: u8, cx: &mut Context<Self>) {
        if let Err(error) = crate::wallpaper::set_dim(dim) {
            Self::log_wallpaper_error("set dim", error);
        }
        self.notify_wallpaper_changed(cx);
    }

    fn toggle_wallpaper_uniform(&mut self, cx: &mut Context<Self>) {
        let uniform = !crate::wallpaper::state().uniform_dim;
        if let Err(error) = crate::wallpaper::set_uniform_dim(uniform) {
            Self::log_wallpaper_error("set uniform dim", error);
        }
        self.notify_wallpaper_changed(cx);
    }

    fn remove_wallpaper_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        if let Err(error) = crate::wallpaper::remove_folder(&folder) {
            Self::log_wallpaper_error("remove folder", error);
        }
        self.notify_wallpaper_changed(cx);
    }

    pub(super) fn render_wallpaper_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let zh = jcode_desktop_i18n::is_zh();
        let theme = Theme::global();
        let config = crate::wallpaper::state();
        let images = crate::wallpaper::list_images(&config);
        let dim = crate::wallpaper::effective_dim(&config);
        let mode = config.mode;

        let mut section = div()
            .id("wallpaper-settings-section")
            .debug_selector(|| "wallpaper-settings-section".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.TEXT)
                            .child(if zh { "背景壁纸" } else { "Wallpaper" }),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(theme.TEXT_DIM)
                            .child(if zh {
                                "Alt+Shift+W 开关 · Alt+Shift+←/→ 切图"
                            } else {
                                "Alt+Shift+W toggle · Alt+Shift+←/→ cycle"
                            }),
                    ),
            )
            // Row 1: three render modes.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .child(
                        pill(
                            "wallpaper-mode-default".into(),
                            "wallpaper-mode-default".into(),
                            (if zh { "默认" } else { "Default" }).into(),
                            mode == crate::wallpaper::WallpaperMode::Default,
                        )
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.set_wallpaper_mode(
                                    crate::wallpaper::WallpaperMode::Default,
                                    cx,
                                )
                            }),
                        ),
                    )
                    .child(
                        pill(
                            "wallpaper-mode-wallpaper".into(),
                            "wallpaper-mode-wallpaper".into(),
                            (if zh { "壁纸" } else { "Wallpaper" }).into(),
                            mode == crate::wallpaper::WallpaperMode::Wallpaper,
                        )
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.set_wallpaper_mode(
                                    crate::wallpaper::WallpaperMode::Wallpaper,
                                    cx,
                                )
                            }),
                        ),
                    )
                    .child(
                        pill(
                            "wallpaper-mode-pure-black".into(),
                            "wallpaper-mode-pure-black".into(),
                            (if zh { "纯黑" } else { "Pure Black" }).into(),
                            mode == crate::wallpaper::WallpaperMode::PureBlack,
                        )
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.set_wallpaper_mode(
                                    crate::wallpaper::WallpaperMode::PureBlack,
                                    cx,
                                )
                            }),
                        ),
                    ),
            );

        // Row 2: image source and cycling.
        let mut sources = div().flex().flex_row().flex_wrap().items_center().gap_1();
        if images.len() > 1 {
            sources = sources
                .child(
                    pill(
                        "wallpaper-prev".into(),
                        "wallpaper-prev".into(),
                        (if zh { "◀ 上一张" } else { "◀ Prev" }).into(),
                        false,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.step_wallpaper(-1, cx)),
                    ),
                )
                .child(
                    pill(
                        "wallpaper-next".into(),
                        "wallpaper-next".into(),
                        (if zh { "下一张 ▶" } else { "Next ▶" }).into(),
                        false,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.step_wallpaper(1, cx)),
                    ),
                );
        }
        sources = sources
            .child(
                pill(
                    "wallpaper-pick-folder".into(),
                    "wallpaper-pick-folder".into(),
                    (if zh { "选文件夹" } else { "Folder" }).into(),
                    false,
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.pick_wallpaper_folder(cx)),
                ),
            )
            .child(
                pill(
                    "wallpaper-pick-image".into(),
                    "wallpaper-pick-image".into(),
                    (if zh { "选单图" } else { "Image" }).into(),
                    false,
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.pick_wallpaper_image(cx)),
                ),
            );
        section = section.child(sources);

        // Row 3: dim overlay controls.
        if mode == crate::wallpaper::WallpaperMode::Wallpaper || config.selected.is_some() {
            let mut dim_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme.TEXT_DIM)
                        .child(if zh {
                            format!("压暗 {dim}%")
                        } else {
                            format!("Dim {dim}%")
                        }),
                )
                .child(
                    pill(
                        "wallpaper-dim-down".into(),
                        "wallpaper-dim-down".into(),
                        "-5%".into(),
                        false,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.adjust_wallpaper_dim(-5, cx)),
                    ),
                )
                .child(
                    pill(
                        "wallpaper-dim-up".into(),
                        "wallpaper-dim-up".into(),
                        "+5%".into(),
                        false,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.adjust_wallpaper_dim(5, cx)),
                    ),
                );
            for preset in [50u8, 65, 75, 85] {
                dim_row = dim_row.child(
                    pill(
                        format!("wallpaper-dim-{preset}"),
                        format!("wallpaper-dim-{preset}"),
                        format!("{preset}%").into(),
                        dim == preset,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.set_wallpaper_dim(preset, cx)),
                    ),
                );
            }
            dim_row = dim_row.child(
                pill(
                    "wallpaper-uniform-dim".into(),
                    "wallpaper-uniform-dim".into(),
                    (if zh { "统一压暗" } else { "Uniform" }).into(),
                    config.uniform_dim,
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.toggle_wallpaper_uniform(cx)),
                ),
            );
            section = section.child(dim_row);
        }

        // Row 4: current image and configured folder chips.
        if let Some(selected) = config.selected.as_deref() {
            let name = Path::new(selected)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| compact_working_dir(selected));
            let tooltip = selected.to_owned();
            section = section.child(
                div()
                    .id("wallpaper-current-image")
                    .min_w_0()
                    .truncate()
                    .text_size(px(10.0))
                    .text_color(theme.TEXT_DIM)
                    .tooltip(move |_, cx| {
                        cx.new(|_| remotes::HeaderTooltip(tooltip.clone().into()))
                            .into()
                    })
                    .child(if zh {
                        format!("当前：{name} · 共 {} 张", images.len())
                    } else {
                        format!(
                            "Current: {name} · {} image{}",
                            images.len(),
                            if images.len() == 1 { "" } else { "s" }
                        )
                    }),
            );
        }
        if !config.folders.is_empty() {
            let mut chips = div().flex().flex_row().flex_wrap().gap_1();
            for (index, folder) in config.folders.iter().enumerate() {
                let folder_for_remove = folder.clone();
                let label = Path::new(folder)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| compact_working_dir(folder));
                let tooltip = folder.clone();
                let selector = format!("wallpaper-remove-folder-{index}");
                let selector_for_element = selector.clone();
                chips = chips.child(
                    div()
                        .id(("wallpaper-folder-chip", index))
                        .debug_selector(move || format!("wallpaper-folder-{index}"))
                        .flex()
                        .items_center()
                        .gap_1()
                        .pl_2()
                        .pr_1()
                        .py(px(2.0))
                        .rounded_full()
                        .bg(theme.PANEL_BG)
                        .text_size(px(10.0))
                        .text_color(theme.TEXT_DIM)
                        .tooltip(move |_, cx| {
                            cx.new(|_| remotes::HeaderTooltip(tooltip.clone().into()))
                                .into()
                        })
                        .child(div().min_w_0().max_w(px(130.0)).truncate().child(label))
                        .child(
                            div()
                                .id(selector_for_element)
                                .debug_selector(move || selector.clone())
                                .size(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .cursor_pointer()
                                .hover(|el| el.bg(theme.TOOL_BG).text_color(theme.TEXT))
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_wallpaper_folder(folder_for_remove.clone(), cx);
                                    }),
                                )
                                .child("×"),
                        ),
                );
            }
            section = section.child(chips);
        }
        section.into_any_element()
    }
}
