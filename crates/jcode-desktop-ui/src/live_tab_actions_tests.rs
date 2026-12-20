use super::*;

#[gpui::test]
fn title_actions_fit_and_rename_does_not_select_or_close(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut w = Workspace::for_test(learning::Coach::new(), cx);
        w.push_test_panel("session_fox_original", cx);
        w.push_test_panel("session_owl_neighbor", cx);
        w
    });
    let handle = vcx.update(|window, _| window.window_handle());
    for width in [1440., 800., 640.] {
        vcx.simulate_window_resize(handle, gpui::size(px(width), px(600.)));
        vcx.run_until_parked();
        let tab = vcx.debug_bounds("live-session-tab-0").unwrap();
        let title = vcx.debug_bounds("live-session-tab-0-title").unwrap();
        let rename = vcx.debug_bounds("rename-session-button").unwrap();
        let close = vcx.debug_bounds("close-session-button-0").unwrap();
        // Actions float over the title's faded end instead of reserving
        // width, so the title reaches the tab's right padding.
        assert!(title.right() >= rename.left());
        assert!(title.right() <= tab.right());
        assert!(rename.right() <= close.left());
        assert!(close.right() <= tab.right());
        vcx.update(|window, cx| window.simulate_mouse_move(tab.center(), cx));
        vcx.run_until_parked();
        vcx.simulate_click(rename.center(), gpui::Modifiers::default());
        vcx.run_until_parked();
        workspace.read_with(vcx, |w, _| {
            assert_eq!(w.active, 0);
            assert_eq!(w.slots.len(), 2);
            assert!(w.slots.iter().all(|slot| !slot.closing));
            assert!(w.rename_editor.is_some());
        });
        vcx.update(|_, cx| workspace.update(cx, |w, cx| w.close_rename_editor(cx)));
        vcx.run_until_parked();
    }
}

#[gpui::test]
fn hovered_inactive_tab_close_targets_that_tab_only(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut w = Workspace::for_test(learning::Coach::new(), cx);
        w.push_test_panel("session_fox_original", cx);
        w.push_test_panel("session_owl_neighbor", cx);
        w
    });
    vcx.run_until_parked();
    let close = vcx.debug_bounds("close-session-button-1").unwrap();
    vcx.update(|window, cx| window.simulate_mouse_move(close.center(), cx));
    vcx.run_until_parked();
    vcx.simulate_click(close.center(), gpui::Modifiers::default());
    vcx.run_until_parked();
    workspace.read_with(vcx, |w, cx| {
        let surviving: Vec<_> = w
            .slots
            .iter()
            .filter(|slot| !slot.closing)
            .map(|slot| slot.panel.read(cx).session_id.as_str())
            .collect();
        assert_eq!(surviving, ["session_fox_original"]);
        assert!(w.rename_editor.is_none());
    });
}

#[gpui::test]
fn tab_action_and_new_session_icons_are_centered_in_their_buttons(
    cx: &mut gpui::TestAppContext,
) {
    let (_workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut w = Workspace::for_test(learning::Coach::new(), cx);
        w.push_test_panel("session_fox_original", cx);
        w.push_test_panel("session_owl_neighbor", cx);
        w
    });
    vcx.run_until_parked();
    // Vector glyphs must sit on the button's exact center; the old font
    // characters drifted below center under Windows line-height metrics.
    let mut pairs = vec![
        ("close-session-button-0", "close-session-icon-0"),
        ("tab-new-session", "tab-new-session-plus-icon"),
    ];
    // The self-drawn close-window button only renders without native
    // caption buttons (for example on macOS), so check it when present.
    if vcx.debug_bounds("tab-close-window").is_some() {
        pairs.push(("tab-close-window", "tab-close-window-icon"));
    }
    for (button_selector, icon_selector) in pairs {
        let button = vcx.debug_bounds(button_selector).unwrap();
        let icon = vcx.debug_bounds(icon_selector).unwrap();
        assert!(
            (icon.center().x - button.center().x).abs() <= px(0.5),
            "{icon_selector} x-center {:?} vs {button_selector} {:?}",
            icon.center(),
            button.center()
        );
        assert!(
            (icon.center().y - button.center().y).abs() <= px(0.5),
            "{icon_selector} y-center {:?} vs {button_selector} {:?}",
            icon.center(),
            button.center()
        );
        assert!(icon.left() >= button.left() && icon.right() <= button.right());
        assert!(icon.top() >= button.top() && icon.bottom() <= button.bottom());
    }
}

#[test]
fn translucent_hover_backing_reserves_the_action_footprint_from_the_title() {
    // Two pills (rename + close) plus the fade strip and a safety gap.
    assert_eq!(hover_action_title_reserve(true, true, true, true), 60.0);
    assert_eq!(hover_action_title_reserve(true, true, true, false), 40.0);
    // An opaque backing can hide glyphs under the floating actions, so the
    // title keeps its full width exactly as the existing layout tests expect.
    assert_eq!(hover_action_title_reserve(true, false, true, true), 0.0);
    assert_eq!(hover_action_title_reserve(false, true, true, true), 0.0);
    assert_eq!(hover_action_title_reserve(true, true, false, true), 0.0);
}
