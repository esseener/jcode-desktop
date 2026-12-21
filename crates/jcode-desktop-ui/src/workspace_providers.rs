//! [INPUT]: 依赖 workspace 的 Theme / SidebarView / bridge 与命令通道，依赖 input 的 PromptInput 与 login_input 的掩码输入；惰性读取 jcode_base 配置的 `providers` / `provider` / `features` 字段。
//! [OUTPUT]: 提供 Workspace.providers 状态与 Settings「模型与供应商」极简卡片：自定义 OpenAI 兼容供应商增删改、默认项切换、自动探测渠道显隐、始终中文与 KV 缓存提示开关，以及向全部打开面板广播运行时刷新。
//! [POS]: workspace 的 Settings 子视图模块；无后台线程/轮询，仅在设置渲染与用户动作时惰性读取配置；测试与离线截图模式零真实磁盘写入、零 bridge 发送。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

use super::*;
use crate::login_input::LoginInput;
use std::cell::{Cell, RefCell};

/// 自动探测渠道（内置/本机登录）列表，可在 Part B 一键隐藏。
const CHANNELS: [(&str, &str); 9] = [
    ("openai", "OpenAI"),
    ("gemini", "Gemini"),
    ("antigravity", "Antigravity"),
    ("anthropic", "Claude"),
    ("copilot", "Copilot"),
    ("cursor", "Cursor"),
    ("openrouter", "OpenRouter"),
    ("bedrock", "Bedrock"),
    ("grok-build", "Grok Build"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum PillKind {
    Primary,
    Secondary,
    Danger,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeatureToggle {
    AlwaysReplyZh,
    KvCacheNotices,
}

#[derive(Clone)]
struct ProviderRow {
    id: String,
    base_url: String,
    models: Vec<String>,
}

#[derive(Clone, Default)]
struct Snapshot {
    providers: Vec<ProviderRow>,
    default_provider: Option<String>,
    hidden_providers: Vec<String>,
    always_reply_zh: bool,
    kv_cache_miss_notices: bool,
}

impl Snapshot {
    fn load() -> Self {
        if !live() {
            return Self::fixture();
        }
        Self::from_config(&jcode_base::config::Config::load())
    }

    fn from_config(cfg: &jcode_base::config::Config) -> Self {
        Self {
            providers: cfg
                .providers
                .iter()
                .map(|(id, profile)| ProviderRow {
                    id: id.clone(),
                    base_url: profile.base_url.clone(),
                    models: profile.models.iter().map(|model| model.id.clone()).collect(),
                })
                .collect(),
            default_provider: cfg.provider.default_provider.clone(),
            hidden_providers: cfg.provider.hidden_providers.clone(),
            always_reply_zh: cfg.features.always_reply_zh,
            kv_cache_miss_notices: cfg.features.kv_cache_miss_notices,
        }
    }

    /// 离线截图与测试的固定样本，不触碰真实 `~/.jcode`。
    fn fixture() -> Self {
        Self {
            providers: vec![ProviderRow {
                id: "magpie".into(),
                base_url: "https://api.magpie.example/v1".into(),
                models: vec![
                    "a6/gpt-6.2-sol".into(),
                    "work/deepseek-v4.1-flash".into(),
                    "work/qwen3.5-coder".into(),
                ],
            }],
            default_provider: Some("magpie".into()),
            hidden_providers: Vec::new(),
            always_reply_zh: true,
            kv_cache_miss_notices: true,
        }
    }
}

struct Form {
    /// 编辑已有供应商时的原 id；新建时为 None。
    editing: Option<String>,
    id_input: Entity<PromptInput>,
    url_input: Entity<PromptInput>,
    models_input: Entity<PromptInput>,
    key_input: Entity<LoginInput>,
    set_default: bool,
    reasoning_enabled: bool,
    /// 打开表单时的「支持思考深度 / 编排」取值，用于只在用户真正切换时改写
    /// `supports_reasoning_effort`。
    reasoning_initial: bool,
}

pub(crate) struct State {
    pub(super) expanded: bool,
    loaded: Cell<bool>,
    snapshot: RefCell<Snapshot>,
    form: Option<Form>,
    delete_pending: Option<String>,
    error: Option<String>,
    scroll: ScrollHandle,
}

impl Default for State {
    fn default() -> Self {
        Self {
            // 折叠态只在 Settings 里保留一行入口；模型弹层的「管理模型与供应商 →」
            // 会通过 focus_section() 展开并滚到顶部。
            expanded: false,
            loaded: Cell::new(false),
            snapshot: RefCell::new(Snapshot::default()),
            form: None,
            delete_pending: None,
            error: None,
            scroll: ScrollHandle::new(),
        }
    }
}

impl State {
    fn ensure_loaded(&self) {
        if self.loaded.get() {
            return;
        }
        self.loaded.set(true);
        *self.snapshot.borrow_mut() = Snapshot::load();
    }

    /// 进入 Settings 时刷新一次；测试/截图只保留内存状态，避免丢弃尚未持久化的改动。
    pub(super) fn refresh_now(&self) {
        if !self.loaded.get() {
            self.ensure_loaded();
            return;
        }
        if live() {
            *self.snapshot.borrow_mut() = Snapshot::load();
        }
    }

    /// 模型弹层的「管理模型与供应商 →」落点：展开卡片并把设置滚动条拉回顶部。
    pub(super) fn focus_section(&mut self) {
        self.expanded = true;
        self.error = None;
        self.delete_pending = None;
        self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
    }

    pub(super) fn scroll_handle(&self) -> &ScrollHandle {
        &self.scroll
    }

    fn reload_from_config(&self) {
        *self.snapshot.borrow_mut() = Snapshot::load();
    }
}

impl Workspace {
    pub(super) fn render_providers_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.providers.ensure_loaded();
        let zh = jcode_desktop_i18n::is_zh();
        let theme = Theme::global();
        let snapshot = self.providers.snapshot.borrow().clone();
        let expanded = self.providers.expanded;
        let toggle_label = if expanded {
            provider_text(zh, "收起", "Collapse")
        } else {
            provider_text(zh, "展开管理", "Manage")
        };

        let mut card = div()
            .id("settings-providers-section")
            .debug_selector(|| "settings-providers-section".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_lg()
            .bg(theme.PANEL_BG)
            .text_size(crate::ui_scale::px(11.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(crate::ui_scale::px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.TEXT)
                                    .child(provider_text(zh, "模型与供应商", "Models & Providers")),
                            )
                            .child(
                                div()
                                    .text_size(crate::ui_scale::px(10.0))
                                    .line_height(crate::ui_scale::px(14.0))
                                    .text_color(theme.TEXT_DIM)
                                    .child(provider_text(
                                        zh,
                                        "管理自定义 API 中转站与渠道可见性",
                                        "Manage custom API relays and channel visibility",
                                    )),
                            ),
                    )
                    .child(
                        provider_pill(
                            "providers-toggle".to_string(),
                            toggle_label,
                            PillKind::Secondary,
                        )
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.providers.expanded = !this.providers.expanded;
                                cx.notify();
                            }),
                        ),
                    ),
            );

        if let Some(error) = self
            .providers
            .error
            .clone()
            .filter(|error| !error.trim().is_empty())
        {
            card = card.child(
                div()
                    .debug_selector(|| "providers-error".into())
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme.ERROR_BG)
                    .text_color(theme.ERROR)
                    .text_size(crate::ui_scale::px(10.0))
                    .child(error),
            );
        }

        if !expanded {
            return card.into_any_element();
        }

        // Part A — 自定义供应商列表 + 内联表单。
        let mut custom = div().flex().flex_col().gap_1().w_full().min_w_0().child(
            div()
                .text_size(crate::ui_scale::px(10.0))
                .text_color(theme.TEXT_DIM)
                .child(provider_text(zh, "自定义供应商", "Custom providers")),
        );
        if snapshot.providers.is_empty() {
            custom = custom.child(
                div()
                    .text_size(crate::ui_scale::px(10.0))
                    .text_color(theme.TEXT_FAINT)
                    .child(provider_text(
                        zh,
                        "尚未配置自定义供应商",
                        "No custom providers configured yet",
                    )),
            );
        }
        for row in &snapshot.providers {
            let row_id = row.id.clone();
            let is_default = snapshot.default_provider.as_deref() == Some(row.id.as_str());
            let delete_pending = self.providers.delete_pending.as_deref() == Some(row.id.as_str());
            let model_count = if zh {
                format!("{} 个模型", row.models.len())
            } else {
                format!("{} models", row.models.len())
            };
            let host = trimmed_host(&row.base_url);

            let mut actions = div().flex().flex_wrap().items_center().gap_1();
            {
                let edit_id = row_id.clone();
                actions = actions.child(
                    provider_pill(
                        format!("providers-edit-{row_id}"),
                        provider_text(zh, "编辑", "Edit"),
                        PillKind::Secondary,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.start_provider_form(Some(edit_id.clone()), window, cx);
                        }),
                    ),
                );
            }
            if !is_default {
                let default_id = row_id.clone();
                actions = actions.child(
                    provider_pill(
                        format!("providers-default-{row_id}"),
                        provider_text(zh, "设为默认", "Set default"),
                        PillKind::Secondary,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.set_default_provider(&default_id, cx);
                        }),
                    ),
                );
            }
            {
                let delete_id = row_id.clone();
                actions = actions.child(
                    provider_pill(
                        format!("providers-delete-{row_id}"),
                        if delete_pending {
                            provider_text(zh, "确认删除？", "Confirm delete?")
                        } else {
                            provider_text(zh, "删除", "Delete")
                        },
                        if delete_pending {
                            PillKind::Danger
                        } else {
                            PillKind::Secondary
                        },
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.delete_provider_confirmed(&delete_id, cx);
                        }),
                    ),
                );
            }

            custom = custom.child(
                div()
                    .debug_selector({
                        let debug_id = row_id.clone();
                        move || format!("providers-row-{debug_id}")
                    })
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .rounded_lg()
                    .bg(theme.TOOL_BG.opacity(0.55))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(theme.TEXT)
                                    .child(row_id.clone()),
                            )
                            .when(is_default, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded_full()
                                        .bg(theme.ACCENT_DIM)
                                        .text_color(theme.ACCENT)
                                        .text_size(crate::ui_scale::px(9.0))
                                        .child(provider_text(zh, "默认", "default")),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(crate::ui_scale::px(9.5))
                                    .text_color(theme.TEXT_FAINT)
                                    .child(model_count),
                            ),
                    )
                    .child(
                        div()
                            .text_size(crate::ui_scale::px(10.0))
                            .text_color(theme.TEXT_DIM)
                            .truncate()
                            .child(host),
                    )
                    .child(actions),
            );
        }
        custom = custom.child(
            provider_pill(
                "providers-add-custom".to_string(),
                provider_text(zh, "+ 添加自定义供应商", "+ Add custom provider"),
                PillKind::Primary,
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| this.start_provider_form(None, window, cx)),
            ),
        );
        card = card.child(custom);

        if let Some(form) = self.providers.form.as_ref() {
            let title = if form.editing.is_some() {
                provider_text(zh, "编辑供应商", "Edit provider")
            } else {
                provider_text(zh, "添加自定义供应商", "Add custom provider")
            };
            let set_default_label = format!(
                "{} {}",
                if form.set_default { "✓" } else { "·" },
                provider_text(zh, "设为默认供应商", "Set as default provider")
            );
            let reasoning_label = format!(
                "{} {}",
                if form.reasoning_enabled { "✓" } else { "·" },
                provider_text(zh, "支持思考深度 / 编排", "Reasoning depth / orchestration")
            );
            let form_box = div()
                .debug_selector(|| "providers-form".into())
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_2()
                .rounded_lg()
                .bg(theme.TOOL_BG.opacity(0.55))
                .child(div().text_size(crate::ui_scale::px(10.5)).text_color(theme.TEXT).child(title))
                .child(field_label(
                    zh,
                    "供应商标识（如 magpie / my-relay）",
                    "Provider ID (e.g. magpie / my-relay)",
                ))
                .child(input_field(theme, form.id_input.clone()))
                .child(field_label(zh, "接口地址（Base URL）", "Base URL"))
                .child(input_field(theme, form.url_input.clone()))
                .child(field_label(
                    zh,
                    "模型 ID（逗号 / 空格 / 换行分隔，可批量粘贴）",
                    "Model IDs (comma, space or newline separated)",
                ))
                .child(input_field(theme, form.models_input.clone()))
                .child(field_label(zh, "API Key", "API key"))
                .child(secret_field(theme, form.key_input.clone()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            toggle_pill(
                                "providers-form-set-default".to_string(),
                                set_default_label,
                                form.set_default,
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = this.providers.form.as_mut() {
                                        form.set_default = !form.set_default;
                                    }
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            toggle_pill(
                                "providers-form-reasoning".to_string(),
                                reasoning_label,
                                form.reasoning_enabled,
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if let Some(form) = this.providers.form.as_mut() {
                                        form.reasoning_enabled = !form.reasoning_enabled;
                                    }
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            provider_pill(
                                "providers-form-save".to_string(),
                                provider_text(zh, "保存", "Save"),
                                PillKind::Primary,
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.save_provider_form(cx)),
                            ),
                        )
                        .child(
                            provider_pill(
                                "providers-form-cancel".to_string(),
                                provider_text(zh, "取消", "Cancel"),
                                PillKind::Secondary,
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.providers.form = None;
                                    this.providers.error = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                );
            card = card.child(form_box);
        }

        // Part B — 自动探测渠道显隐开关。
        let mut channels = div().flex().flex_wrap().items_center().gap_1();
        for (id, label) in CHANNELS {
            let hidden = snapshot
                .hidden_providers
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(id));
            let text = if hidden {
                if zh {
                    format!("{label} · 隐")
                } else {
                    format!("{label} · hidden")
                }
            } else {
                format!("✓ {label}")
            };
            let channel_id = id.to_string();
            channels = channels.child(
                toggle_pill(format!("providers-channel-{id}"), text, !hidden).on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_hidden_provider(&channel_id, cx);
                    }),
                ),
            );
        }
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .text_size(crate::ui_scale::px(10.0))
                        .line_height(crate::ui_scale::px(14.0))
                        .text_color(theme.TEXT_DIM)
                        .child(provider_text(
                            zh,
                            "渠道显示控制（不想用的本机登录渠道可一键隐藏）",
                            "Channel visibility (hide detected local login channels you don't use)",
                        )),
                )
                .child(channels),
        );

        // Part C — 账户快捷入口与对话行为开关。
        let on_off = |enabled: bool| {
            div()
                .flex_none()
                .text_color(if enabled {
                    theme.ACCENT
                } else {
                    theme.TEXT_DIM
                })
                .child(if enabled {
                    provider_text(zh, "开", "On")
                } else {
                    provider_text(zh, "关", "Off")
                })
        };
        card = card
            .child(
                div().flex().flex_wrap().items_center().gap_1().child(
                    provider_pill(
                        "providers-open-accounts".to_string(),
                        provider_text(
                            zh,
                            "打开账户与 OAuth 登录 →",
                            "Open accounts & OAuth sign-in →",
                        ),
                        PillKind::Secondary,
                    )
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.open_accounts_for_active(window, cx);
                        }),
                    ),
                ),
            )
            .child(
                div()
                    .id("settings-always-reply-zh")
                    .debug_selector(|| "settings-always-reply-zh".into())
                    .flex_none()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(theme.TOOL_BG.opacity(0.55))
                    .hover(|el| el.bg(Theme::global().TOOL_BG))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_always_reply_zh(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_color(Theme::global().TEXT)
                                    .child(provider_text(
                                        zh,
                                        "始终用简体中文回复",
                                        "Always reply in Simplified Chinese",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(crate::ui_scale::px(9.5))
                                    .line_height(crate::ui_scale::px(13.0))
                                    .text_color(Theme::global().TEXT_DIM)
                                    .child(provider_text(
                                        zh,
                                        "新对话轮次立即生效（含中途汇报与最终结论）",
                                        "Applies to new turns immediately (including progress updates and final answers)",
                                    )),
                            ),
                    )
                    .child(on_off(snapshot.always_reply_zh)),
            )
            .child(
                div()
                    .id("settings-kv-cache-notices")
                    .debug_selector(|| "settings-kv-cache-notices".into())
                    .flex_none()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(theme.TOOL_BG.opacity(0.55))
                    .hover(|el| el.bg(Theme::global().TOOL_BG))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.toggle_kv_cache_notices(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(Theme::global().TEXT)
                            .child(provider_text(
                                zh,
                                "显示 KV 缓存未命中提示",
                                "Show KV cache miss notices",
                            )),
                    )
                    .child(on_off(snapshot.kv_cache_miss_notices)),
            );

        card.into_any_element()
    }

    fn start_provider_form(
        &mut self,
        editing: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.providers.ensure_loaded();
        let zh = jcode_desktop_i18n::is_zh();
        let row = editing.as_deref().and_then(|id| {
            self.providers
                .snapshot
                .borrow()
                .providers
                .iter()
                .find(|row| row.id.as_str() == id)
                .cloned()
        });
        let id_text = row.as_ref().map(|row| row.id.clone()).unwrap_or_default();
        let url_text = row
            .as_ref()
            .map(|row| row.base_url.clone())
            .unwrap_or_default();
        let models_text = row
            .as_ref()
            .map(|row| row.models.join(", "))
            .unwrap_or_default();
        let reasoning_initial = match editing.as_deref() {
            Some(id) if live() => jcode_base::config::Config::load()
                .providers
                .get(id)
                .and_then(|profile| profile.supports_reasoning_effort)
                .unwrap_or(true),
            _ => true,
        };

        let id_placeholder = provider_text(zh, "magpie / my-relay", "magpie / my-relay");
        let url_placeholder =
            provider_text(zh, "https://api.example.com/v1", "https://api.example.com/v1");
        let models_placeholder = provider_text(
            zh,
            "a6/gpt-6.2-sol, work/deepseek-v4.1-flash（逗号/空格/换行分隔）",
            "a6/gpt-6.2-sol, work/deepseek-v4.1-flash (comma/space/newline separated)",
        );

        let weak_id = cx.weak_entity();
        let id_input = cx.new(|cx| {
            PromptInput::new(cx, id_placeholder, move |_, _, _, app| {
                let weak = weak_id.clone();
                app.defer(move |app| {
                    let _ = weak.update(app, |this, cx| this.save_provider_form(cx));
                });
            })
            .without_command_completion()
            .without_chrome()
        });
        let weak_url = cx.weak_entity();
        let url_input = cx.new(|cx| {
            PromptInput::new(cx, url_placeholder, move |_, _, _, app| {
                let weak = weak_url.clone();
                app.defer(move |app| {
                    let _ = weak.update(app, |this, cx| this.save_provider_form(cx));
                });
            })
            .without_command_completion()
            .without_chrome()
        });
        let weak_models = cx.weak_entity();
        let models_input = cx.new(|cx| {
            PromptInput::new(cx, models_placeholder, move |_, _, _, app| {
                let weak = weak_models.clone();
                app.defer(move |app| {
                    let _ = weak.update(app, |this, cx| this.save_provider_form(cx));
                });
            })
            .without_command_completion()
            .without_chrome()
        });
        let key_placeholder = if editing.is_some() {
            provider_text(
                zh,
                "留空则保持原 API Key 不变",
                "Leave blank to keep the existing API key",
            )
        } else {
            provider_text(
                zh,
                "API Key（localhost 可留空）",
                "API key (optional for localhost)",
            )
        };
        let key_input = cx.new(|cx| LoginInput::new(cx, key_placeholder));

        if !id_text.is_empty() {
            id_input.update(cx, |input, cx| input.set_content(id_text.clone(), cx));
        }
        if !url_text.is_empty() {
            url_input.update(cx, |input, cx| input.set_content(url_text.clone(), cx));
        }
        if !models_text.is_empty() {
            models_input.update(cx, |input, cx| input.set_content(models_text.clone(), cx));
        }

        let focus = id_input.read(cx).focus_handle.clone();
        self.providers.form = Some(Form {
            editing,
            id_input,
            url_input,
            models_input,
            key_input,
            set_default: false,
            reasoning_enabled: reasoning_initial,
            reasoning_initial,
        });
        self.providers.error = None;
        self.providers.delete_pending = None;
        self.providers.expanded = true;
        window.focus(&focus, cx);
        cx.notify();
    }

    fn save_provider_form(&mut self, cx: &mut Context<Self>) {
        let zh = jcode_desktop_i18n::is_zh();
        let extracted = self.providers.form.as_ref().map(|form| {
            let id = form.id_input.read(cx).content.trim().to_string();
            let base_url = form.url_input.read(cx).content.trim().to_string();
            let model_ids = parse_model_ids(&form.models_input.read(cx).content);
            let key_empty = form.key_input.read(cx).content_empty();
            (
                form.editing.clone(),
                id,
                base_url,
                model_ids,
                key_empty,
                form.set_default,
                form.reasoning_enabled,
                form.reasoning_initial,
            )
        });
        let Some((
            editing,
            id,
            base_url,
            model_ids,
            key_empty,
            set_default,
            reasoning_enabled,
            reasoning_initial,
        )) = extracted
        else {
            return;
        };

        let validation_error = if id.is_empty() {
            Some(provider_owned(
                zh,
                "请先填写供应商标识",
                "Enter a provider ID",
            ))
        } else if !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            Some(provider_owned(
                zh,
                "供应商标识只能包含字母、数字、- 与 _",
                "Provider ID may only contain letters, digits, - and _",
            ))
        } else if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            Some(provider_owned(
                zh,
                "接口地址需以 http:// 或 https:// 开头",
                "Base URL must start with http:// or https://",
            ))
        } else if model_ids.is_empty() {
            Some(provider_owned(
                zh,
                "请至少填写一个模型 ID",
                "Enter at least one model ID",
            ))
        } else if key_empty && editing.is_none() && !is_local_base_url(&base_url) {
            Some(provider_owned(
                zh,
                "请填写 API Key（localhost / 127.0.0.1 可留空）",
                "Enter an API key (optional for localhost / 127.0.0.1)",
            ))
        } else {
            None
        };
        if let Some(error) = validation_error {
            self.providers.error = Some(error);
            cx.notify();
            return;
        }

        let live_mode = live();
        let mut cfg = if live_mode {
            jcode_base::config::Config::invalidate_cache();
            Some(jcode_base::config::Config::load())
        } else {
            None
        };
        let renaming = editing.as_deref() != Some(id.as_str());
        let duplicate = match cfg.as_ref() {
            Some(cfg) => renaming && cfg.providers.contains_key(&id),
            None => {
                let snapshot = self.providers.snapshot.borrow();
                renaming && snapshot.providers.iter().any(|row| row.id.as_str() == id)
            }
        };
        if duplicate {
            self.providers.error = Some(provider_owned(
                zh,
                "已存在同名供应商，请换一个标识",
                "A provider with this ID already exists",
            ));
            cx.notify();
            return;
        }

        let key = self
            .providers
            .form
            .as_ref()
            .map(|form| form.key_input.update(cx, |input, cx| input.take(cx)))
            .unwrap_or_default();

        if let Some(cfg) = cfg.as_mut() {
            // 从既有配置出发，完整保留 headers / extra_body / auth_header /
            // provider_routing / model_catalog / allow_provider_pinning /
            // disable_reasoning_heuristics / 已有 api_key 以及保留模型的
            // context_window / input / reasoning_effort 等高级字段。
            let existing = editing
                .as_deref()
                .and_then(|old| cfg.providers.get(old).cloned())
                .unwrap_or_default();
            let mut entry = existing;
            entry.base_url = base_url.clone();
            if !key.is_empty() {
                entry.api_key = Some(key.clone());
            }
            let previous_models: std::collections::HashMap<
                String,
                jcode_base::config::NamedProviderModelConfig,
            > = entry
                .models
                .iter()
                .cloned()
                .map(|model| (model.id.clone(), model))
                .collect();
            let mut models = Vec::with_capacity(model_ids.len());
            for model_id in &model_ids {
                if let Some(previous) = previous_models.get(model_id) {
                    models.push(previous.clone());
                } else {
                    models.push(jcode_base::config::NamedProviderModelConfig {
                        id: model_id.clone(),
                        reasoning: Some(reasoning_enabled),
                        reasoning_effort: None,
                        context_window: None,
                        input: vec!["text".to_string(), "image".to_string()],
                    });
                }
            }
            entry.models = models;
            let keep_default = entry
                .default_model
                .as_deref()
                .is_some_and(|model| model_ids.iter().any(|id| id.as_str() == model));
            if !keep_default {
                entry.default_model = model_ids.first().cloned();
            }
            if editing.is_none() || reasoning_enabled != reasoning_initial {
                entry.supports_reasoning_effort = Some(reasoning_enabled);
            }
            if let Some(old) = editing.as_deref() {
                if old != id.as_str() {
                    cfg.providers.remove(old);
                    if cfg.provider.default_provider.as_deref() == Some(old) {
                        cfg.provider.default_provider = Some(id.clone());
                    }
                }
            }
            let default_model = entry.default_model.clone();
            cfg.providers.insert(id.clone(), entry);
            if set_default {
                cfg.provider.default_provider = Some(id.clone());
                cfg.provider.default_model = default_model;
            }
            if let Err(error) = cfg.save() {
                self.providers.error = Some(if zh {
                    format!("保存配置失败：{error}")
                } else {
                    format!("Could not save config: {error}")
                });
                cx.notify();
                return;
            }
            jcode_base::config::Config::invalidate_cache();
            self.providers.reload_from_config();
        } else {
            let mut snapshot = self.providers.snapshot.borrow_mut();
            if let Some(old) = editing.as_deref() {
                snapshot.providers.retain(|row| row.id.as_str() != old);
                if snapshot.default_provider.as_deref() == Some(old) {
                    snapshot.default_provider = Some(id.clone());
                }
            }
            snapshot.providers.retain(|row| row.id.as_str() != id.as_str());
            snapshot.providers.push(ProviderRow {
                id: id.clone(),
                base_url: base_url.clone(),
                models: model_ids.clone(),
            });
            snapshot.providers.sort_by(|a, b| a.id.cmp(&b.id));
            if set_default {
                snapshot.default_provider = Some(id.clone());
            }
        }

        self.providers.form = None;
        self.providers.error = None;
        self.providers.delete_pending = None;
        self.providers.expanded = true;
        self.refresh_provider_catalog_live(&id, cx);
        cx.notify();
    }

    fn set_default_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        let zh = jcode_desktop_i18n::is_zh();
        if live() {
            jcode_base::config::Config::invalidate_cache();
            let mut cfg = jcode_base::config::Config::load();
            let Some(entry) = cfg.providers.get(id).cloned() else {
                self.providers.error = Some(provider_owned(
                    zh,
                    "找不到该供应商的配置",
                    "That provider is no longer configured",
                ));
                cx.notify();
                return;
            };
            cfg.provider.default_provider = Some(id.to_string());
            cfg.provider.default_model = entry
                .default_model
                .clone()
                .or_else(|| entry.models.first().map(|model| model.id.clone()));
            if let Err(error) = cfg.save() {
                self.providers.error = Some(if zh {
                    format!("保存配置失败：{error}")
                } else {
                    format!("Could not save config: {error}")
                });
                cx.notify();
                return;
            }
            jcode_base::config::Config::invalidate_cache();
            self.providers.reload_from_config();
        } else {
            let mut snapshot = self.providers.snapshot.borrow_mut();
            if snapshot.providers.iter().any(|row| row.id.as_str() == id) {
                snapshot.default_provider = Some(id.to_string());
            }
        }
        self.providers.delete_pending = None;
        self.providers.error = None;
        self.refresh_provider_catalog_live(id, cx);
        cx.notify();
    }

    /// 删除需要连续两次点击同一「删除」胶囊，避免误删整段供应商配置。
    fn delete_provider_confirmed(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.providers.delete_pending.as_deref() != Some(id) {
            self.providers.delete_pending = Some(id.to_string());
            self.providers.error = None;
            cx.notify();
            return;
        }
        let zh = jcode_desktop_i18n::is_zh();
        if live() {
            jcode_base::config::Config::invalidate_cache();
            let mut cfg = jcode_base::config::Config::load();
            let removed = cfg.providers.remove(id);
            if cfg.provider.default_provider.as_deref() == Some(id) {
                cfg.provider.default_provider = None;
            }
            if let Some(removed) = removed.as_ref()
                && cfg.provider.default_model.is_some()
                && cfg.provider.default_model == removed.default_model
            {
                cfg.provider.default_model = None;
            }
            if let Err(error) = cfg.save() {
                self.providers.error = Some(if zh {
                    format!("保存配置失败：{error}")
                } else {
                    format!("Could not save config: {error}")
                });
                cx.notify();
                return;
            }
            jcode_base::config::Config::invalidate_cache();
            self.providers.reload_from_config();
        } else {
            let mut snapshot = self.providers.snapshot.borrow_mut();
            snapshot.providers.retain(|row| row.id.as_str() != id);
            if snapshot.default_provider.as_deref() == Some(id) {
                snapshot.default_provider = None;
            }
        }
        if self
            .providers
            .form
            .as_ref()
            .and_then(|form| form.editing.as_deref())
            == Some(id)
        {
            self.providers.form = None;
        }
        self.providers.delete_pending = None;
        self.providers.error = None;
        self.refresh_provider_catalog_live(id, cx);
        cx.notify();
    }

    fn toggle_hidden_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        let zh = jcode_desktop_i18n::is_zh();
        let (hidden, mut next) = {
            let snapshot = self.providers.snapshot.borrow();
            let hidden = snapshot
                .hidden_providers
                .iter()
                .any(|entry| entry.eq_ignore_ascii_case(id));
            let next = snapshot
                .hidden_providers
                .iter()
                .filter(|entry| !entry.eq_ignore_ascii_case(id))
                .cloned()
                .collect::<Vec<_>>();
            (hidden, next)
        };
        if !hidden {
            next.push(id.to_string());
        }
        if live() {
            jcode_base::config::Config::invalidate_cache();
            let mut cfg = jcode_base::config::Config::load();
            cfg.provider.hidden_providers = next;
            if let Err(error) = cfg.save() {
                self.providers.error = Some(if zh {
                    format!("保存配置失败：{error}")
                } else {
                    format!("Could not save config: {error}")
                });
                cx.notify();
                return;
            }
            jcode_base::config::Config::invalidate_cache();
            self.providers.reload_from_config();
        } else {
            self.providers.snapshot.borrow_mut().hidden_providers = next;
        }
        self.providers.error = None;
        self.refresh_provider_catalog_live(id, cx);
        cx.notify();
    }

    fn toggle_always_reply_zh(&mut self, cx: &mut Context<Self>) {
        let next = !self.providers.snapshot.borrow().always_reply_zh;
        self.set_feature_toggle(FeatureToggle::AlwaysReplyZh, next, cx);
    }

    fn toggle_kv_cache_notices(&mut self, cx: &mut Context<Self>) {
        let next = !self.providers.snapshot.borrow().kv_cache_miss_notices;
        self.set_feature_toggle(FeatureToggle::KvCacheNotices, next, cx);
    }

    fn set_feature_toggle(&mut self, toggle: FeatureToggle, enabled: bool, cx: &mut Context<Self>) {
        let zh = jcode_desktop_i18n::is_zh();
        if live() {
            jcode_base::config::Config::invalidate_cache();
            let mut cfg = jcode_base::config::Config::load();
            match toggle {
                FeatureToggle::AlwaysReplyZh => cfg.features.always_reply_zh = enabled,
                FeatureToggle::KvCacheNotices => cfg.features.kv_cache_miss_notices = enabled,
            }
            if let Err(error) = cfg.save() {
                self.providers.error = Some(if zh {
                    format!("保存配置失败：{error}")
                } else {
                    format!("Could not save config: {error}")
                });
                cx.notify();
                return;
            }
            jcode_base::config::Config::invalidate_cache();
            self.providers.reload_from_config();
        } else {
            let mut snapshot = self.providers.snapshot.borrow_mut();
            match toggle {
                FeatureToggle::AlwaysReplyZh => snapshot.always_reply_zh = enabled,
                FeatureToggle::KvCacheNotices => snapshot.kv_cache_miss_notices = enabled,
            }
        }
        self.providers.error = None;
        match toggle {
            FeatureToggle::AlwaysReplyZh => self.refresh_provider_catalog_live("config", cx),
            FeatureToggle::KvCacheNotices => {
                let panels: Vec<Entity<Panel>> = self
                    .slots
                    .iter()
                    .filter(|slot| !slot.closing)
                    .map(|slot| slot.panel.clone())
                    .collect();
                for panel in panels {
                    panel.update(cx, |_, cx| cx.notify());
                }
            }
        }
        cx.notify();
    }

    /// 保存后广播到所有打开的对话面板与编排面板，并让账户列表重新扫描。
    fn refresh_provider_catalog_live(&mut self, changed_provider: &str, cx: &mut Context<Self>) {
        if !live() {
            return;
        }
        crate::accounts::request_refresh();
        let session_ids: Vec<String> = self
            .slots
            .iter()
            .filter(|slot| !slot.closing)
            .filter_map(|slot| {
                let panel = slot.panel.read(cx);
                if panel.is_side_document()
                    || panel.is_pending_session()
                    || panel.session_id.contains("://")
                {
                    None
                } else {
                    Some(panel.session_id.clone())
                }
            })
            .collect();
        for session_id in session_ids {
            self.bridge.send(Command::AuthChanged {
                session_id: session_id.clone(),
                provider: changed_provider.to_string(),
            });
            self.bridge.send(Command::RefreshRuntime { session_id });
        }
        let orchestration: Vec<Entity<Panel>> = self
            .slots
            .iter()
            .filter(|slot| !slot.closing)
            .map(|slot| slot.panel.clone())
            .filter(|panel| panel.read(cx).session_id == crate::panel::orchestration::SESSION_ID)
            .collect();
        for panel in orchestration {
            panel.update(cx, |panel, cx| panel.refresh_orchestration(cx));
        }
    }
}

fn live() -> bool {
    !cfg!(test) && !crate::harness::screenshot_mode()
}

fn provider_text(zh: bool, zh_text: &'static str, en_text: &'static str) -> &'static str {
    if zh { zh_text } else { en_text }
}

fn provider_owned(zh: bool, zh_text: &'static str, en_text: &'static str) -> String {
    provider_text(zh, zh_text, en_text).to_string()
}

/// 模型 ID 支持逗号 / 分号 / 空格 / 换行批量粘贴，去重并保留顺序。
fn parse_model_ids(input: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for part in input.split(|ch: char| {
        ch == ','
            || ch == ';'
            || ch == '，'
            || ch == '；'
            || ch == '、'
            || ch.is_whitespace()
    }) {
        let id = part.trim();
        if !id.is_empty() && !ids.iter().any(|existing| existing.as_str() == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

fn is_local_base_url(base_url: &str) -> bool {
    let lower = base_url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    let host = rest.split('/').next().unwrap_or("");
    host.starts_with("localhost")
        || host.starts_with("127.0.0.1")
        || host.starts_with("[::1]")
}

/// 只显示主机部分，避免窄侧栏里整条地址挤爆行宽。
fn trimmed_host(base_url: &str) -> String {
    let url = base_url.trim();
    let lower = url.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        url
    };
    rest.split('/').next().unwrap_or(rest).to_string()
}

fn provider_pill(
    id: String,
    label: impl Into<gpui::SharedString>,
    kind: PillKind,
) -> gpui::Stateful<gpui::Div> {
    let debug = id.clone();
    let label: gpui::SharedString = label.into();
    div()
        .id(id)
        .debug_selector(move || debug.clone())
        .flex_none()
        .px_2p5()
        .py(px(3.0))
        .rounded_full()
        .cursor_pointer()
        .text_size(crate::ui_scale::px(10.0))
        .when(kind == PillKind::Primary, |el| {
            el.bg(Theme::global().ACCENT)
                .text_color(Theme::global().BG)
        })
        .when(kind == PillKind::Secondary, |el| {
            el.bg(Theme::global().TOOL_BG)
                .text_color(Theme::global().TEXT_DIM)
        })
        .when(kind == PillKind::Danger, |el| {
            el.bg(Theme::global().ERROR_BG)
                .text_color(Theme::global().ERROR)
        })
        .hover(move |el| match kind {
            PillKind::Primary => el.opacity(0.88),
            _ => el
                .bg(Theme::global().HEADER_BG)
                .text_color(Theme::global().TEXT),
        })
        .child(label)
}

fn toggle_pill(
    id: String,
    label: impl Into<gpui::SharedString>,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    let debug = id.clone();
    let label: gpui::SharedString = label.into();
    div()
        .id(id)
        .debug_selector(move || debug.clone())
        .flex_none()
        .px_2()
        .py(px(3.0))
        .rounded_full()
        .cursor_pointer()
        .text_size(crate::ui_scale::px(10.0))
        .when(active, |el| {
            el.bg(Theme::global().ACCENT_DIM)
                .text_color(Theme::global().ACCENT)
        })
        .when(!active, |el| {
            el.bg(Theme::global().TOOL_BG)
                .text_color(Theme::global().TEXT_FAINT)
        })
        .hover(|el| el.opacity(0.88))
        .child(label)
}

fn field_label(zh: bool, zh_text: &'static str, en_text: &'static str) -> gpui::Div {
    div()
        .text_size(crate::ui_scale::px(9.5))
        .line_height(crate::ui_scale::px(13.0))
        .text_color(Theme::global().TEXT_DIM)
        .child(provider_text(zh, zh_text, en_text))
}

fn input_field(theme: &Theme, input: Entity<PromptInput>) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded_md()
        .border_1()
        .border_color(theme.INPUT_BORDER)
        .bg(theme.INPUT_BG)
        .child(input)
}

fn secret_field(theme: &Theme, input: Entity<LoginInput>) -> gpui::Div {
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded_md()
        .border_1()
        .border_color(theme.INPUT_BORDER)
        .bg(theme.INPUT_BG)
        .child(input)
}
