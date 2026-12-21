//! Tests for the workspace quota pill and popover (`workspace_quota_bar.rs`).
use super::quota_bar::{
    freshness_label_at, headline_account, localized_window_name_with, quota_pill_width_tier,
    short_brand,
};
use super::*;

fn limit(name: &str, usage_percent: f32, reset_in: Option<&str>) -> accounts::UsageLimit {
    accounts::UsageLimit {
        name: name.into(),
        usage_percent,
        reset_in: reset_in.map(str::to_string),
    }
}

fn report(
    provider_name: &str,
    limits: Vec<accounts::UsageLimit>,
    extra_info: Vec<(&str, &str)>,
) -> accounts::UsageReport {
    accounts::UsageReport {
        provider_name: provider_name.into(),
        account_label: None,
        limits,
        extra_info: extra_info
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        banked_reset: None,
    }
}

fn account(
    id: &str,
    display_name: &str,
    status: &str,
    limits: Vec<accounts::UsageLimit>,
    usage_reports: Vec<accounts::UsageReport>,
) -> accounts::Account {
    accounts::Account {
        id: id.into(),
        display_name: display_name.into(),
        status: status.into(),
        auth_kind: "OAuth".into(),
        method: String::new(),
        limits,
        usage_reports,
    }
}

/// OpenAI at 7% monthly, Claude at 82% (5h) with a banked reset,
/// Antigravity connected without numeric limits, and an expired Copilot.
fn seed_accounts() -> Vec<accounts::Account> {
    vec![
        account(
            "openai",
            "OpenAI",
            "available",
            vec![limit("Monthly window", 7.0, Some("in 20 days"))],
            Vec::new(),
        ),
        account(
            "claude",
            "Claude",
            "available",
            Vec::new(),
            vec![accounts::UsageReport {
                banked_reset: Some(accounts::BankedReset {
                    provider: accounts::ResetProvider::Claude,
                    account_label: None,
                    available_count: 1,
                    limit_reached: true,
                    next_available_at: None,
                }),
                ..report(
                    "Claude",
                    vec![
                        limit("5 hour", 82.0, Some("in 2h")),
                        limit("Weekly", 30.0, Some("in 3d")),
                    ],
                    vec![("Plan", "Max")],
                )
            }],
        ),
        account(
            "antigravity",
            "Antigravity",
            "available",
            Vec::new(),
            vec![report(
                "Antigravity",
                Vec::new(),
                vec![
                    ("Account", "user@example.com"),
                    ("Tracking", "Verbose tracking disclaimer that stays hidden"),
                ],
            )],
        ),
        account("copilot", "Copilot", "expired", Vec::new(), Vec::new()),
    ]
}

fn seeded_window<'a>(
    cx: &'a mut gpui::TestAppContext,
) -> (gpui::Entity<Workspace>, &'a mut gpui::VisualTestContext) {
    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut workspace = Workspace::for_test(learning::Coach::new(), cx);
        workspace.set_test_accounts(seed_accounts());
        workspace.push_test_panel("First", cx);
        workspace
    });
    (workspace, vcx)
}

#[test]
fn pill_width_tiers_reserve_full_compact_and_hidden_slots() {
    assert_eq!(quota_pill_width_tier(0.0), 0.0);
    assert_eq!(quota_pill_width_tier(159.0), 0.0);
    assert_eq!(quota_pill_width_tier(160.0), 66.0);
    assert_eq!(quota_pill_width_tier(259.0), 66.0);
    assert_eq!(quota_pill_width_tier(260.0), 106.0);
    assert_eq!(quota_pill_width_tier(1200.0), 106.0);
}

#[test]
fn headline_prefers_active_credential_over_higher_percent() {
    let accounts = seed_accounts();
    let headline = headline_account(&accounts, Some("openai")).unwrap();
    assert_eq!(headline.id, "openai");
}

#[test]
fn headline_falls_back_to_highest_percent_then_first_connected_or_expired() {
    let accounts = seed_accounts();
    // No active credential: Claude's 82% wins over OpenAI's 7%.
    assert_eq!(headline_account(&accounts, None).unwrap().id, "claude");
    // An unknown active id does not change the fallback.
    assert_eq!(
        headline_account(&accounts, Some("missing")).unwrap().id,
        "claude"
    );

    // Ties keep the first account in slice order.
    let tied = vec![
        account(
            "one",
            "One",
            "available",
            vec![limit("Daily", 50.0, None)],
            Vec::new(),
        ),
        account(
            "two",
            "Two",
            "available",
            vec![limit("Daily", 50.0, None)],
            Vec::new(),
        ),
    ];
    assert_eq!(headline_account(&tied, None).unwrap().id, "one");

    // No numeric limits anywhere: first connected or expired account wins,
    // skipping not-configured rows.
    let quiet = vec![
        account("off", "Off", "not_configured", Vec::new(), Vec::new()),
        account("gone", "Gone", "expired", Vec::new(), Vec::new()),
        account("on", "On", "available", Vec::new(), Vec::new()),
    ];
    assert_eq!(headline_account(&quiet, None).unwrap().id, "gone");
    assert!(headline_account(&[], None).is_none());
}

#[test]
fn headline_prefers_active_account_with_error_over_numeric_fallback() {
    let mut accounts = seed_accounts();
    accounts.push(account(
        "broken",
        "Broken",
        "available",
        Vec::new(),
        vec![report(
            "Broken",
            Vec::new(),
            vec![("Usage error", "service unavailable")],
        )],
    ));
    let headline = headline_account(&accounts, Some("broken")).unwrap();
    assert_eq!(headline.id, "broken");
}

#[test]
fn window_names_localize_for_chinese_and_preserve_english() {
    assert_eq!(localized_window_name_with("5 hour", true), "5 小时窗口");
    assert_eq!(localized_window_name_with("Weekly", true), "每周窗口");
    assert_eq!(
        localized_window_name_with("Monthly window", true),
        "月度窗口"
    );
    assert_eq!(localized_window_name_with("Session", true), "会话窗口");
    assert_eq!(localized_window_name_with("Daily", true), "每日窗口");
    assert_eq!(localized_window_name_with("7 days", true), "7 天窗口");
    assert_eq!(
        localized_window_name_with("Gemini · 7 days", true),
        "Gemini · 7 天"
    );
    assert_eq!(
        localized_window_name_with("Gemini · 5 hours", true),
        "Gemini · 5 小时"
    );
    assert_eq!(
        localized_window_name_with("Claude & GPT · 7 days", true),
        "Claude & GPT · 7 天"
    );
    assert_eq!(localized_window_name_with("Mystery", true), "Mystery");
    assert_eq!(localized_window_name_with("5 hour", false), "5 hour");
    assert_eq!(localized_window_name_with("Weekly", false), "Weekly");
    assert_eq!(
        localized_window_name_with("Gemini · 7 days", false),
        "Gemini · 7 days"
    );
}

#[test]
fn freshness_labels_cover_waiting_recent_minutes_and_hours() {
    let now = 1_700_000_000_000;
    assert_eq!(freshness_label_at(None, now, true), "等待同步…");
    assert_eq!(freshness_label_at(None, now, false), "Waiting to sync…");
    assert_eq!(freshness_label_at(Some(now - 1_000), now, true), "刚刚更新");
    assert_eq!(
        freshness_label_at(Some(now - 5 * 60_000), now, true),
        "5 分钟前"
    );
    assert_eq!(
        freshness_label_at(Some(now - 5 * 60_000), now, false),
        "5m ago"
    );
    assert_eq!(
        freshness_label_at(Some(now - 2 * 3_600_000), now, true),
        "2 小时前"
    );
}

#[test]
fn short_brands_match_pill_examples() {
    let accounts = seed_accounts();
    assert_eq!(short_brand(&accounts[0]), "OpenAI");
    assert_eq!(short_brand(&accounts[1]), "Claude");
    assert_eq!(short_brand(&accounts[3]), "Copilot");
}

#[gpui::test]
fn quota_pill_width_method_hides_when_empty_in_tests(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut workspace = Workspace::for_test(learning::Coach::new(), cx);
        workspace.push_test_panel("First", cx);
        workspace
    });
    assert_eq!(
        workspace.read_with(vcx, |w, cx| w.quota_pill_width(1200.0, cx)),
        0.0
    );
    vcx.update(|_, cx| workspace.update(cx, |w, _| w.set_test_accounts(seed_accounts())));
    assert_eq!(
        workspace.read_with(vcx, |w, cx| w.quota_pill_width(1200.0, cx)),
        106.0
    );
    assert_eq!(
        workspace.read_with(vcx, |w, cx| w.quota_pill_width(200.0, cx)),
        66.0
    );
    assert_eq!(
        workspace.read_with(vcx, |w, cx| w.quota_pill_width(100.0, cx)),
        0.0
    );
}

#[gpui::test]
fn quota_pill_sits_between_tabs_and_new_session_with_hover_tooltip(cx: &mut gpui::TestAppContext) {
    let (_workspace, vcx) = seeded_window(cx);
    let handle = vcx.update(|window, _| window.window_handle());
    vcx.simulate_window_resize(handle, gpui::size(px(1200.0), px(700.0)));
    vcx.run_until_parked();

    let pill = vcx.debug_bounds("quota-monitor-pill").unwrap();
    let tabs = vcx.debug_bounds("live-session-tabs").unwrap();
    let plus = vcx.debug_bounds("tab-new-session").unwrap();
    assert!(
        vcx.debug_bounds("workspace-tab-row").is_some(),
        "pill renders inside the tab row"
    );
    assert!(tabs.right() <= pill.left(), "tabs={tabs:?} pill={pill:?}");
    assert!(pill.right() <= plus.left(), "pill={pill:?} plus={plus:?}");
    assert!(pill.size.width > px(0.0));

    // Hovering the closed pill shows the quick-overview tooltip.
    assert!(vcx.debug_bounds("quota-monitor-tooltip").is_none());
    vcx.simulate_mouse_move(pill.center(), None, gpui::Modifiers::default());
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-tooltip").is_some());
}

#[gpui::test]
fn quota_popover_opens_filters_refreshes_and_closes(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) = seeded_window(cx);
    let handle = vcx.update(|window, _| window.window_handle());
    vcx.simulate_window_resize(handle, gpui::size(px(1200.0), px(700.0)));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_none());

    let pill = vcx.debug_bounds("quota-monitor-pill").unwrap();
    vcx.simulate_click(pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_some());
    assert!(vcx.debug_bounds("quota-popover-filters").is_some());
    assert!(vcx.debug_bounds("quota-filter-all").is_some());
    assert!(vcx.debug_bounds("quota-filter-claude").is_some());
    // Quota card (with reset), quiet connected card, and expired card.
    assert!(vcx.debug_bounds("quota-account-claude").is_some());
    assert!(vcx.debug_bounds("quota-account-openai").is_some());
    assert!(vcx.debug_bounds("quota-account-antigravity").is_some());
    assert!(vcx.debug_bounds("quota-account-copilot").is_some());
    assert!(vcx.debug_bounds("quota-reset-claude-0").is_some());

    // Filtering to Claude narrows the list to that login only.
    let chip = vcx.debug_bounds("quota-filter-claude").unwrap();
    vcx.simulate_click(chip.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-account-claude").is_some());
    assert!(vcx.debug_bounds("quota-account-openai").is_none());
    assert!(vcx.debug_bounds("quota-account-antigravity").is_none());
    assert!(vcx.debug_bounds("quota-account-copilot").is_none());
    assert_eq!(
        workspace.read_with(vcx, |w, _| w.quota_bar.selected_provider.clone()),
        Some("claude".to_string())
    );

    // Back to all providers.
    let all = vcx.debug_bounds("quota-filter-all").unwrap();
    vcx.simulate_click(all.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-account-openai").is_some());

    // Manual refresh records a request and flips the button to busy state.
    let refresh = vcx.debug_bounds("quota-popover-refresh").unwrap();
    vcx.simulate_click(refresh.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(workspace.read_with(vcx, |w, _| {
        w.quota_bar.manual_refresh_requested_at.is_some()
    }));

    // Escape closes the popover.
    let focus = workspace.read_with(vcx, |w, _| w.focus_handle.clone());
    vcx.update(|window, cx| window.focus(&focus, cx));
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_none());
    assert!(!workspace.read_with(vcx, |w, _| w.quota_bar.open));

    // The pill reopens it, and the close button dismisses it again.
    let pill = vcx.debug_bounds("quota-monitor-pill").unwrap();
    vcx.simulate_click(pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_some());
    let close = vcx.debug_bounds("quota-popover-close").unwrap();
    vcx.simulate_click(close.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_none());

    // Reopen once more: Manage accounts closes the popover.
    let pill = vcx.debug_bounds("quota-monitor-pill").unwrap();
    vcx.simulate_click(pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_some());
    let manage = vcx.debug_bounds("quota-popover-manage-accounts").unwrap();
    vcx.simulate_click(manage.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_none());
    assert!(!workspace.read_with(vcx, |w, _| w.quota_bar.open));
}

#[gpui::test]
fn quota_pill_hides_at_narrow_window_width(cx: &mut gpui::TestAppContext) {
    let (_workspace, vcx) = seeded_window(cx);
    let handle = vcx.update(|window, _| window.window_handle());
    vcx.simulate_window_resize(handle, gpui::size(px(1200.0), px(700.0)));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-pill").is_some());

    vcx.simulate_window_resize(handle, gpui::size(px(380.0), px(600.0)));
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("quota-monitor-pill").is_none(),
        "narrow windows keep the tab row usable"
    );
    assert!(vcx.debug_bounds("tab-new-session").is_some());
}

#[gpui::test]
fn single_panel_quota_pill_shows_wide_and_hides_narrow(cx: &mut gpui::TestAppContext) {
    let (_workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut workspace = Workspace::for_test(learning::Coach::new(), cx);
        workspace.single_panel = true;
        workspace.set_test_accounts(seed_accounts());
        workspace.open_startup_draft(cx);
        workspace
    });
    let handle = vcx.update(|window, _| window.window_handle());
    vcx.simulate_window_resize(handle, gpui::size(px(900.0), px(700.0)));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-pill").is_some());

    vcx.simulate_window_resize(handle, gpui::size(px(320.0), px(600.0)));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-pill").is_none());
}

#[gpui::test]
fn magpie_relay_surfaces_in_quota_popover_and_stays_isolated_from_accounts(
    cx: &mut gpui::TestAppContext,
) {
    let mut accounts = accounts::parse(
        r#"{"providers":[
            {"id":"openai","display_name":"OpenAI","status":"available","auth_kind":"OAuth"},
            {"id":"antigravity","display_name":"Antigravity","status":"available","auth_kind":"OAuth"}
        ]}"#,
    )
    .unwrap();
    accounts::merge_usage_for_tests(
        &mut accounts,
        r#"{"providers":[
            {
                "provider_name": "Antigravity (q***4@gmail.com) [Magpie] ✦",
                "limits": [
                    {"name": "Gemini · 7 days", "usage_percent": 47.8, "reset_in": "3d 1h"},
                    {"name": "Claude & GPT · 7 days", "usage_percent": 50.6, "reset_in": "2d 1h"}
                ],
                "extra_info": [
                    ["Magpie relay", "magpie"],
                    ["Magpie provider", "agy-cli"],
                    ["Magpie kind", "subscription"],
                    ["Plan", "Google AI Ultra"]
                ]
            },
            {
                "provider_name": "Antigravity (o***n@gmail.com) [Magpie]",
                "limits": [
                    {"name": "Gemini · 7 days", "usage_percent": 99.5, "reset_in": "5d 23h"}
                ],
                "extra_info": [
                    ["Magpie relay", "magpie"],
                    ["Magpie provider", "agy-cli"],
                    ["Magpie kind", "subscription"],
                    ["Notice", "agy's sign-in is due to be renewed."]
                ]
            },
            {
                "provider_name": "OpenCode Go [Magpie]",
                "limits": [
                    {"name": "5 hours", "usage_percent": 1.0, "reset_in": "3h 5m"}
                ],
                "extra_info": [
                    ["Magpie relay", "magpie"],
                    ["Magpie provider", "opencode-go"],
                    ["Magpie kind", "plan"]
                ]
            },
            {
                "provider_name": "A6免费 (sk-R…hAwI) [Magpie]",
                "limits": [],
                "extra_info": [
                    ["Magpie relay", "magpie"],
                    ["Magpie provider", "a6"],
                    ["Magpie kind", "balance"],
                    ["Balance", "$3.84"]
                ]
            }
        ]}"#,
    );

    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut workspace = Workspace::for_test(learning::Coach::new(), cx);
        workspace.set_test_accounts(accounts.clone());
        workspace.push_test_panel("MagpieSession", cx);
        workspace.test_panel(0).unwrap().update(cx, |panel, _| {
            panel.provider = Some("magpie".into());
            panel.auth_method = Some("openai-compatible:magpie".into());
            panel.model = Some("opencode-go/glm-5".into());
        });
        workspace
    });
    let handle = vcx.update(|window, _| window.window_handle());
    vcx.simulate_window_resize(handle, gpui::size(px(1200.0), px(700.0)));
    vcx.run_until_parked();

    let pill = vcx.debug_bounds("quota-monitor-pill").unwrap();
    vcx.simulate_click(pill.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-monitor-popover").is_some());
    assert!(vcx.debug_bounds("quota-filter-magpie").is_some());
    assert!(vcx.debug_bounds("quota-account-magpie").is_some());
    assert!(vcx.debug_bounds("quota-magpie-upstream-0").is_some());
    assert!(vcx.debug_bounds("quota-magpie-upstream-3").is_some());

    let chip = vcx.debug_bounds("quota-filter-magpie").unwrap();
    vcx.simulate_click(chip.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("quota-account-magpie").is_some());
    assert!(vcx.debug_bounds("quota-account-antigravity").is_none());

    // Sidebar account management must never include the synthetic Magpie relay.
    let close = vcx.debug_bounds("quota-popover-close").unwrap();
    vcx.simulate_click(close.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    workspace.update(vcx, |w, cx| {
        w.sidebar_view = SidebarView::Accounts;
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("account-openai").is_some());
    assert!(vcx.debug_bounds("account-antigravity").is_some());
    assert!(vcx.debug_bounds("account-magpie").is_none());
}
