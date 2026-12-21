//! Native recovery actions. Route changes never pass through the composer.
use super::*;
use gpui::AnyElement;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryKind {
    Auth,
    AccessCheck,
    Model,
    Quota,
    Failover,
    Other,
}

fn classification_text(message: &str) -> String {
    if !message.contains('\n') {
        return message.to_ascii_lowercase();
    }
    // Exclude request metadata and troubleshooting hints (such as `model: ...`
    // or `Local endpoint hint: ... selected model is loaded`) so unrelated 400
    // or 503 responses are not misclassified as unavailable-model errors.
    message
        .lines()
        .filter_map(|line| {
            let lower = line.trim().to_ascii_lowercase();
            if lower.starts_with("endpoint:")
                || lower.starts_with("model:")
                || lower.starts_with("auth:")
                || lower.starts_with("local endpoint hint:")
                || lower.starts_with("ollama hint:")
                || lower.starts_with("lm studio hint:")
                || lower.starts_with("hint:")
            {
                None
            } else {
                Some(lower)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn recovery_kind(message: &str) -> RecoveryKind {
    if jcode_base::provider::parse_failover_prompt_message(message).is_some() {
        return RecoveryKind::Failover;
    }
    let message = classification_text(message);
    if message.contains("no tokens/providers left") {
        return RecoveryKind::Quota;
    }
    if jcode_sdk::turn_retry::model_access_check_failed_lowercase(&message)
        && jcode_sdk::classify_failure(&message, None) == jcode_sdk::FailureKind::Transient
    {
        return RecoveryKind::AccessCheck;
    }
    if [
        "token refresh failed",
        "refresh token was previously rejected",
        "jcode login",
        "refresh_token_invalidated",
        "re-authenticate",
        "invalid_grant",
        "invalid x-api-key",
        "incorrect api key",
        "api key not valid",
        "no refresh token",
        "credentials have been revoked",
        "run /login",
        "unauthorized",
        "authentication",
        "not authenticated",
        "invalid api key",
        "invalid_api_key",
        "api key missing",
        "missing api key",
        "invalid credentials",
        "missing credentials",
        "token expired",
        "expired token",
        "login required",
        "log in",
        "sign in",
        "403 forbidden",
        "http 403",
        "status: 403",
        "status 403",
        "not logged in",
        "http 401",
        "status: 401",
        "status 401",
        "returned 401",
    ]
    .iter()
    .any(|term| message.contains(term))
    {
        RecoveryKind::Auth
    } else if [
        "quota",
        "rate limit",
        "rate_limit",
        "rate-limit",
        "http 429",
        "status: 429",
        "status 429",
        "returned 429",
        "too many requests",
        "insufficient credits",
        "insufficient balance",
        "billing",
        "usage limit",
    ]
    .iter()
    .any(|term| message.contains(term))
    {
        RecoveryKind::Quota
    } else if message.contains("model")
        && [
            "not currently usable",
            "choose another model",
            "not found",
            "not_found",
            "not_supported",
            "deprecated",
            "retired",
            "unavailable",
            "not available",
            "not supported",
            "unsupported",
            "invalid",
            "access",
            "permission",
            "unknown",
            "does not exist",
        ]
        .iter()
        .any(|term| message.contains(term))
    {
        RecoveryKind::Model
    } else {
        RecoveryKind::Other
    }
}

// Provider errors can embed arbitrary CLI commands, nested causes and setup
// instructions. Present a native summary rather than attempting a brittle
// command-by-command rewrite. Copy details retains the complete original.
pub(super) fn native_error_message(message: &str) -> String {
    let zh = jcode_desktop_i18n::is_zh();
    if let Some(offer) = jcode_base::provider::parse_failover_prompt_message(message) {
        if zh {
            return format!(
                "{} 当前不可用。切换到 {} 将重新发送约 {} 个输入 token（约 {} 个字符）。请点击“选择模型”查看并确认路由。尚未切换任何模型。",
                offer.from_label,
                offer.to_label,
                offer.estimated_input_tokens,
                offer.estimated_input_chars,
            );
        }
        return format!(
            "{} is unavailable. Switching to {} would resend about {} input tokens (~{} characters). Choose model to review and confirm a route. No model has been switched.",
            offer.from_label,
            offer.to_label,
            offer.estimated_input_tokens,
            offer.estimated_input_chars,
        );
    }
    match recovery_kind(message) {
        RecoveryKind::AccessCheck => {
            if zh {
                "服务商无法验证模型访问权限。你的模型未发生变化，请稍后重试。"
            } else {
                "The provider couldn't verify model access. Your model hasn't changed. Try again shortly."
            }
        }
        RecoveryKind::Auth => {
            if zh {
                "账户身份验证失败。请重新登录或选择其他模型。"
            } else {
                "Account authentication failed. Log in again or choose another model."
            }
        }
        RecoveryKind::Model => {
            if zh {
                "当前账户无法使用此模型。请选择其他模型。"
            } else {
                "This model is unavailable for the current account. Choose another model."
            }
        }
        RecoveryKind::Quota => {
            if zh {
                "已达到服务商的用量或速率限制。请选择其他模型，或登录其他账户。"
            } else {
                "The provider's usage or rate limit was reached. Choose another model or log in to a different account."
            }
        }
        RecoveryKind::Failover => unreachable!("parsed above"),
        RecoveryKind::Other => {
            let summary = crate::friendly_error::summarize(message);
            if zh {
                let localized = match summary.as_str() {
                    "Can't reach the Jcode runtime." => Some("无法连接到 Jcode 运行时。"),
                    "The Jcode runtime isn't running." => Some("Jcode 运行时未运行。"),
                    "Can't access the Jcode runtime. It may belong to another user." => {
                        Some("无法访问 Jcode 运行时，它可能属于其他用户。")
                    }
                    "Lost connection to the Jcode runtime." => {
                        Some("与 Jcode 运行时的连接已断开。")
                    }
                    "The request timed out." => Some("请求超时。"),
                    _ => None,
                };
                if let Some(localized) = localized {
                    return localized.to_string();
                }
            }
            return summary;
        }
    }
    .to_string()
}

/// A compact pill which copies the complete original text.
pub(super) fn copy_pill(id: &'static str, index: usize, text: String) -> gpui::Stateful<gpui::Div> {
    action_pill(id, index, crate::tr("Copy")).on_click(move |_, _, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        cx.stop_propagation();
    })
}

fn action_pill(id: &'static str, index: usize, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id((id, index))
        .debug_selector(move || id.into())
        .flex_none()
        .px_2p5()
        .py(px(2.))
        .rounded_full()
        .bg(Theme::global().ACCENT_DIM)
        .text_size(crate::ui_scale::px(11.))
        .text_color(Theme::global().TEXT)
        .cursor_pointer()
        .hover(|el| el.opacity(0.8))
        .child(label)
}

impl Panel {
    fn can_resume_error(&self, index: usize, message: &str) -> bool {
        let confirmed_failure = match self.items.get(index) {
            Some(Item::Error(current)) => current == message,
            Some(Item::Stopped(notice)) => {
                notice.shows_error() && !notice.provisional && notice.detail == message
            }
            _ => false,
        };
        let retryable = match jcode_sdk::classify_failure(message, None) {
            jcode_sdk::FailureKind::Transient => true,
            jcode_sdk::FailureKind::RateLimited { retry_after } => {
                retry_after.is_none_or(|wait| wait <= jcode_sdk::turn_retry::MAX_RATE_LIMIT_WAIT)
            }
            jcode_sdk::FailureKind::Permanent => false,
        };
        retryable
            && matches!(self.status.as_str(), "idle" | "connected")
            && !self.activity_active()
            && !self.is_pending_session()
            && self.pending_users.is_empty()
            // Queued user requests take priority over a synthetic continuation.
            && !self.has_queued_prompts()
            && confirmed_failure
            && self.items[index + 1..]
                .iter()
                .all(|item| matches!(item, Item::ResponseStats(_)))
    }

    fn resume_failed_turn(&mut self, index: usize, message: &str, cx: &mut Context<Self>) {
        // Recheck at click time: the runtime may have started retrying since
        // this pill was painted. Never replay the original user payload.
        if self.can_resume_error(index, message) {
            self.submit_or_queue(
                "Continue the task from where you left off. Do not repeat tool calls or edits that already completed.".into(),
                Vec::new(),
                false,
                cx,
            );
        }
    }

    pub(crate) fn toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !cfg!(test) {
            if let Some(dismissed) = self.model_popover_click_dismissed.take()
                && dismissed.elapsed() < Duration::from_millis(350)
            {
                self.model_popover = None;
                self.focus_input(window, cx);
                cx.notify();
                return;
            }
            if self.model_popover.is_some() {
                self.close_model_popover(cx);
            } else {
                self.open_model_popover(cx);
            }
            self.focus_input(window, cx);
            cx.notify();
            return;
        }
        if self.recovery_picker_open {
            self.recovery_picker_open = false;
        } else if self.model_picker_open {
            self.close_model_picker(cx);
        } else {
            self.open_recovery_models(cx);
        }
        self.focus_input(window, cx);
        cx.notify();
    }

    pub(super) fn open_recovery_models(&mut self, cx: &mut Context<Self>) {
        self.login = None;
        if self.available_models.is_empty() {
            self.recovery_picker_open = true;
        } else {
            self.open_model_picker(cx);
        }
        self.focus_pending = true;
        cx.notify();
    }

    pub(super) fn render_recovery_model_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::global();
        let refreshing = self.models_refreshing;
        let refresh_notice = self.active_models_refresh_notice().cloned();
        div()
            .debug_selector(|| "recovery-model-picker".into())
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .bg(Theme::global().HEADER_BG)
            .text_size(crate::ui_scale::px(12.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.recovery_picker_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(crate::tr("Choose a model"))
                    .child(
                        div()
                            .id("recovery-model-close")
                            .debug_selector(|| "recovery-model-close".into())
                            .cursor_pointer()
                            .child(crate::tr("Close"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recovery_picker_open = false;
                                cx.notify();
                            })),
                    ),
            )
            .when(self.available_models.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .id("recovery-connect-account")
                                .debug_selector(|| "recovery-connect-account".into())
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|el| el.bg(Theme::global().ACCENT_DIM))
                                .child(crate::tr("Connect account"))
                                .on_click(cx.listener(|this, _, _, cx| this.open_login_picker(cx))),
                        )
                        .child(
                            {
                                let mut pill = div()
                                    .id("recovery-refresh-models")
                                    .debug_selector(|| "recovery-refresh-models".into())
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(|el| el.bg(Theme::global().ACCENT_DIM));
                                if refreshing {
                                    pill = pill
                                        .bg(theme.ACCENT_DIM)
                                        .text_color(theme.ACCENT);
                                }
                                pill.child(if refreshing {
                                    crate::tr("Refreshing…")
                                } else {
                                    crate::tr("Refresh choices")
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.request_models_refresh(cx);
                                }))
                            },
                        ),
                )
                .when(refresh_notice.is_some(), |el| {
                    let notice = refresh_notice.as_ref().expect("checked above");
                    el.child(
                        div()
                            .debug_selector(|| "recovery-refresh-notice".into())
                            .text_size(crate::ui_scale::px(11.))
                            .text_color(if notice.ok { theme.ACCENT } else { theme.ERROR })
                            .child(notice.text.clone()),
                    )
                })
            })
            .into_any_element()
    }

    pub(super) fn render_recovery_error(
        &self,
        index: usize,
        message: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = recovery_kind(message);
        let details = message.to_string();
        div()
            .debug_selector(|| "recovery-error".into())
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_xl()
            .bg(Theme::global().ERROR_BG)
            .text_size(crate::ui_scale::px(12.))
            .text_color(Theme::global().ERROR)
            .child(text_selection::plain(
                self.transcript_selection.clone(),
                format!("{index}-error"),
                native_error_message(message),
                window,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1p5()
                    .child(copy_pill("recovery-copy", index, details))
                    .when(self.can_resume_error(index, message), |el| {
                        let message = message.to_owned();
                        el.child(action_pill("recovery-resume", index, crate::tr("Resume")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.resume_failed_turn(index, &message, cx);
                                cx.stop_propagation();
                            }),
                        ))
                    })
                    .when(
                        !matches!(kind, RecoveryKind::Other | RecoveryKind::AccessCheck),
                        |el| {
                            el.child(
                                action_pill("recovery-choose-model", index, crate::tr("Choose model"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.open_recovery_models(cx);
                                        cx.stop_propagation();
                                    })),
                            )
                        },
                    )
                    .when(
                        matches!(kind, RecoveryKind::Auth | RecoveryKind::Quota),
                        |el| {
                            el.child(action_pill("recovery-login", index, crate::tr("Log in")).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.open_login_picker(cx);
                                    cx.stop_propagation();
                                }),
                            ))
                        },
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod recovery_kind_tests {
    use super::*;

    #[test]
    fn aggregate_failover_exhaustion_maps_to_quota() {
        let message = "No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Use `/usage` to check limits and `/login <provider>` to re-authenticate.";
        assert_eq!(recovery_kind(message), RecoveryKind::Quota);
        assert_ne!(recovery_kind(message), RecoveryKind::Auth);
    }

    #[test]
    fn genuine_auth_errors_still_map_to_auth() {
        for message in [
            "401 Unauthorized",
            "invalid api key",
            "token expired",
            "403 Forbidden: invalid credentials",
        ] {
            assert_eq!(recovery_kind(message), RecoveryKind::Auth, "{message}");
        }
    }
}

#[cfg(test)]
#[path = "panel_recovery_tests.rs"]
mod tests;
