//! [INPUT]: 依赖 workspace 的 slots / sessions / sidebar_projects / 连接状态、Theme 与既有会话动作（activate_session、open_local_draft、open_remote_draft、open_folder_for_source）。
//! [OUTPUT]: 提供 Workspace::render_poster_home，在全新本地启动且没有任何面板时渲染底部左对齐的极简首页：最近项目胶囊、打开文件夹、临时空白会话与连接状态行。
//! [POS]: workspace 的首页渲染子模块；仅由 workspace.rs 的 render_row 在非测试、非截图且 slots 为空时调用，保留空行的纵向触摸板手势；不创建孤儿启动草稿。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

use super::*;

/// 首页最多展示的最近项目数量。
const POSTER_PROJECT_LIMIT: usize = 6;

/// Monochrome line folder used by the poster home pills and open-folder button.
const HOME_FOLDER_ICON: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3.5 7.2A1.7 1.7 0 0 1 5.2 5.5h4.1c.45 0 .88.18 1.2.5l1.1 1.1h7.2a1.7 1.7 0 0 1 1.7 1.7v8.5a1.7 1.7 0 0 1-1.7 1.7H5.2a1.7 1.7 0 0 1-1.7-1.7V7.2Z" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/><path d="M3.5 9.3h17" fill="none" stroke="black" stroke-width="1.7" stroke-linecap="round"/></svg>"#;

fn home_folder_icon(color: gpui::Rgba, size: f32) -> impl IntoElement {
    gpui::svg()
        .data(HOME_FOLDER_ICON)
        .size(crate::ui_scale::px(size))
        .flex_none()
        .text_color(color)
}

struct PosterProject {
    key: String,
    label: String,
    directory: Option<String>,
    remote_host: Option<String>,
    latest_session: jcode_sdk::SessionInfo,
    session_count: usize,
}

fn session_recency(session: &jcode_sdk::SessionInfo) -> i64 {
    session
        .last_active_at_ms
        .or(session.updated_at_ms)
        .unwrap_or_default()
}

fn poster_status_is_error(status: &str) -> bool {
    let lower = status.to_ascii_lowercase();
    lower.contains("fail")
        || lower.contains("error")
        || lower.contains("could not")
        || status.contains("失败")
        || status.contains("错误")
        || status.contains("无法")
}

impl Workspace {
    /// 按最近活跃时间倒序收集最多 6 个真实且未隐藏的项目；隐藏会话与隐藏项目
    /// 的跳过规则与侧栏分组一致。
    fn poster_projects(&mut self) -> Vec<PosterProject> {
        let mut order: Vec<usize> = (0..self.sessions.len()).collect();
        order.sort_by(|&left, &right| {
            let left_key = (session_recency(&self.sessions[left]), left);
            let right_key = (session_recency(&self.sessions[right]), right);
            right_key.cmp(&left_key)
        });
        let mut projects: Vec<PosterProject> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for index in order {
            let session = &self.sessions[index];
            if crate::config::is_session_hidden(&session.session_id) {
                continue;
            }
            let (project, _) = self.sidebar_projects.project(session);
            if project.key == sidebar_projects::OTHER
                || crate::config::is_project_hidden(&project.key)
            {
                continue;
            }
            if let Some(&position) = seen.get(&project.key) {
                projects[position].session_count += 1;
                continue;
            }
            if projects.len() >= POSTER_PROJECT_LIMIT {
                continue;
            }
            // 本地项目键是绝对路径；远程项目键形如 ssh://host...，与侧栏项目
            // 标题一致，只有本地绝对路径才能作为本地目录。
            let local = Path::new(&project.key)
                .is_absolute()
                .then(|| project.key.clone());
            let directory = local.or_else(|| session.working_dir.clone());
            let remote_host = harness::remote_host(&session.session_id);
            seen.insert(project.key.clone(), projects.len());
            projects.push(PosterProject {
                key: project.key,
                label: project.label,
                directory,
                remote_host,
                latest_session: session.clone(),
                session_count: 1,
            });
        }
        projects
    }

    /// 仅在未连接或出现错误状态时返回状态行；连接正常时保持首页干净。
    fn poster_status_line(&self, zh: bool) -> Option<String> {
        if !self.connected {
            let trimmed = self.status.trim();
            if trimmed.is_empty() || trimmed == "starting..." || trimmed.starts_with("starting ") {
                return Some(if zh {
                    "正在连接本地引擎…".to_owned()
                } else {
                    "Connecting to the local engine…".to_owned()
                });
            }
            return Some(workspace_status_text(&self.status));
        }
        poster_status_is_error(&self.status).then(|| workspace_status_text(&self.status))
    }

    pub(super) fn render_poster_home(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let _ = window;
        let zh = jcode_desktop_i18n::is_zh();
        let theme = Theme::global();
        let projects = self.poster_projects();
        let status_line = self.poster_status_line(zh);

        let mut stack = div()
            .max_w(px(540.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_size(crate::ui_scale::px(28.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.TEXT)
                    .child(if zh {
                        "选择项目开始对话"
                    } else {
                        "Choose a project"
                    }),
            )
            .child(
                div()
                    .text_size(crate::ui_scale::px(12.5))
                    .text_color(theme.TEXT_DIM)
                    .child(if zh {
                        "点击下方项目进入对应会话，或打开新目录"
                    } else {
                        "Pick a project below or a session in the sidebar"
                    }),
            );

        if !projects.is_empty() {
            let mut pills = div().flex().flex_wrap().items_center().gap_2();
            let new_tooltip: &'static str = if zh {
                "在该项目新建会话"
            } else {
                "New session in project"
            };
            for (index, project) in projects.into_iter().enumerate() {
                let label = project.label;
                let key = project.key;
                let directory = project.directory;
                let remote_host = project.remote_host;
                let latest_session = project.latest_session;
                let count = project.session_count;
                pills = pills.child(
                    div()
                        .id(("poster-project", index))
                        .debug_selector(move || format!("poster-project-{index}"))
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.PANEL_BORDER.opacity(0.75))
                        .bg(theme.TOOL_BG.opacity(0.24))
                        .hover(|el| {
                            el.bg(theme.TOOL_BG.opacity(0.48))
                                .border_color(theme.PANEL_BORDER)
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.activate_session(latest_session.clone(), window, cx);
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .pl(px(12.0))
                                .pr(px(6.0))
                                .py(px(6.0))
                                .child(home_folder_icon(theme.TEXT_DIM, 13.0))
                                .child(
                                    div()
                                        .text_size(crate::ui_scale::px(13.0))
                                        .text_color(theme.TEXT)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .text_size(crate::ui_scale::px(11.0))
                                        .text_color(theme.TEXT_FAINT)
                                        .child(count.to_string()),
                                ),
                        )
                        .child(
                            div()
                                .id(("poster-project-new", index))
                                .debug_selector(move || format!("poster-project-new-{index}"))
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(crate::ui_scale::px(22.0))
                                .h(crate::ui_scale::px(22.0))
                                .mr(px(4.0))
                                .rounded_full()
                                .cursor_pointer()
                                .text_size(crate::ui_scale::px(13.0))
                                .text_color(theme.TEXT_FAINT)
                                .hover(|el| {
                                    el.bg(theme.TOOL_BG.opacity(0.6)).text_color(theme.TEXT)
                                })
                                .tooltip(move |_, cx| {
                                    cx.new(|_| remotes::HeaderTooltip(new_tooltip.into()))
                                        .into()
                                })
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        let _ = crate::config::unhide_project(&key);
                                        if let Some(host) = remote_host.clone() {
                                            this.open_remote_draft(host, cx);
                                        } else {
                                            if let Some(directory) = directory.as_deref() {
                                                sidebar_projects::unhide_directory_project(
                                                    directory,
                                                );
                                            }
                                            this.focus_pending = true;
                                            this.open_local_draft(directory.clone(), cx);
                                        }
                                    }),
                                )
                                .child("+"),
                        ),
                );
            }
            stack = stack.child(pills);
        }

        let open_folder_label = if zh {
            "打开项目文件夹"
        } else {
            "Open project folder"
        };
        let quick_label = if zh {
            "+ 临时空白会话"
        } else {
            "+ Quick session"
        };
        stack = stack.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .pt_1()
                .child(
                    div()
                        .id("poster-open-folder")
                        .debug_selector(|| "poster-open-folder".into())
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.PANEL_BORDER)
                        .bg(theme.TOOL_BG.opacity(0.32))
                        .hover(|el| el.bg(theme.TOOL_BG.opacity(0.55)))
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(8.0))
                        .gap(px(7.0))
                        .text_size(crate::ui_scale::px(13.0))
                        .text_color(theme.TEXT)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.open_folder_for_source(None, None, window, cx);
                            }),
                        )
                        .child(home_folder_icon(theme.TEXT, 14.0))
                        .child(open_folder_label),
                )
                .child(
                    div()
                        .id("poster-quick-session")
                        .debug_selector(|| "poster-quick-session".into())
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(theme.PANEL_BORDER.opacity(0.35))
                        .bg(theme.TOOL_BG.opacity(0.14))
                        .hover(|el| {
                            el.bg(theme.TOOL_BG.opacity(0.3))
                                .border_color(theme.PANEL_BORDER.opacity(0.7))
                                .text_color(theme.TEXT)
                        })
                        .cursor_pointer()
                        .px(px(16.0))
                        .py(px(8.0))
                        .text_size(crate::ui_scale::px(13.0))
                        .text_color(theme.TEXT_DIM)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                let directory = this.default_working_dir();
                                this.open_local_draft(directory, cx);
                            }),
                        )
                        .child(quick_label),
                ),
        );

        if let Some(status) = status_line {
            stack = stack.child(
                div()
                    .text_size(crate::ui_scale::px(11.5))
                    .text_color(theme.TEXT_FAINT)
                    .child(status),
            );
        }

        div()
            .debug_selector(|| "poster-home".into())
            .size_full()
            .flex()
            .flex_col()
            .justify_end()
            .items_start()
            .px(px(48.0))
            .pb(px(44.0))
            .pt(px(56.0))
            // 保留空行的向上触摸板切换手势。
            .on_scroll_wheel(cx.listener(
                move |this, event: &gpui::ScrollWheelEvent, window, cx| {
                    if crate::ui_scale::is_zoom_modifier(event.modifiers) { return; }
                    if this.active_row != row || !event.delta.precise() {
                        return;
                    }
                    let delta = event.delta.pixel_delta(window.line_height());
                    let dy = f32::from(delta.y);
                    // 向下的工作区切换只能由显式快捷键触发，忽略该方向的触摸滑动。
                    if dy < 0.0 {
                        this.gesture.pull = 0.0;
                        cx.notify();
                        return;
                    }
                    let now = cx.background_executor().now();
                    if this
                        .gesture_seen
                        .is_none_or(|seen| now.duration_since(seen) > GESTURE_RESET)
                    {
                        this.gesture.reset();
                    }
                    this.gesture_seen = Some(now);
                    let switch = this.gesture.feed_vertical(dy, event.touch_phase);
                    if switch != 0 {
                        let target = if switch > 0 {
                            (this.active_row + 1).min(STRIP_COUNT - 1)
                        } else {
                            this.active_row.saturating_sub(1)
                        };
                        if target != this.active_row {
                            this.switch_row_animated(target, window, cx);
                        }
                    }
                    cx.notify();
                },
            ))
            .child(stack)
            .into_any_element()
    }
}
