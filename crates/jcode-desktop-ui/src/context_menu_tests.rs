//! Right-click context menus for the composer and the transcript.
use super::*;

const TRANSCRIPT_TEXT: &str = "Select this transcript text";

fn setup(cx: &mut gpui::TestAppContext) -> (Entity<Panel>, &mut gpui::VisualTestContext) {
    cx.update(crate::input::bind_keys);
    let (panel, vcx) = cx.add_window_view(|_, cx| {
        let mut panel = Panel::new(
            "context-menu-test".into(),
            None,
            None,
            crate::harness::spawn_inert(),
            cx,
        );
        *panel.items = vec![Item::Assistant(TRANSCRIPT_TEXT.into())];
        panel
    });
    vcx.run_until_parked();
    (panel, vcx)
}

fn right_click(vcx: &mut gpui::VisualTestContext, position: gpui::Point<gpui::Pixels>) {
    vcx.simulate_mouse_down(position, gpui::MouseButton::Right, Default::default());
    vcx.run_until_parked();
}

fn click_selector(vcx: &mut gpui::VisualTestContext, selector: &'static str) {
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} must be painted"));
    vcx.simulate_click(bounds.center(), Default::default());
    vcx.run_until_parked();
}

fn clipboard_text(vcx: &mut gpui::VisualTestContext) -> Option<String> {
    vcx.update(|_, cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
}

#[test]
fn context_menu_position_clamps_to_window() {
    let viewport = gpui::size(px(400.), px(300.));
    let clamped = crate::input::clamp_context_menu_position(
        gpui::point(px(390.), px(290.)),
        viewport,
        208.,
        142.,
    );
    assert!(clamped.x + px(208.) <= viewport.width);
    assert!(clamped.y + px(142.) <= viewport.height);
    let clamped = crate::input::clamp_context_menu_position(
        gpui::point(px(-50.), px(-50.)),
        viewport,
        208.,
        142.,
    );
    assert_eq!(clamped, gpui::point(px(8.), px(8.)));
}

#[gpui::test]
fn input_context_menu_copy_preserves_selection(cx: &mut gpui::TestAppContext) {
    let (panel, vcx) = setup(cx);
    panel.update(vcx, |panel, cx| {
        panel
            .input
            .update(cx, |input, cx| input.set_content("hello world".into(), cx));
    });
    vcx.run_until_parked();
    let composer = vcx.debug_bounds("prompt-input").unwrap();
    vcx.simulate_click(composer.center(), Default::default());
    vcx.run_until_parked();
    vcx.simulate_keystrokes("ctrl-a");
    vcx.run_until_parked();

    right_click(vcx, composer.center());
    assert!(vcx.debug_bounds("input-context-menu").is_some());
    assert!(vcx.debug_bounds("transcript-context-menu").is_none());
    panel.read_with(vcx, |panel, cx| {
        assert!(panel.input.read(cx).has_context_menu());
        assert!(!panel.has_transcript_context_menu());
        let snapshot = panel.input.read(cx).snapshot();
        assert_eq!(snapshot.selection_start, 0);
        assert_eq!(snapshot.selection_end, "hello world".len());
    });

    click_selector(vcx, "input-context-copy");
    assert_eq!(clipboard_text(vcx).as_deref(), Some("hello world"));
    assert!(vcx.debug_bounds("input-context-menu").is_none());
    panel.read_with(vcx, |panel, cx| {
        assert!(!panel.input.read(cx).has_context_menu());
        let snapshot = panel.input.read(cx).snapshot();
        assert_eq!(snapshot.selection_start, 0);
        assert_eq!(snapshot.selection_end, "hello world".len());
    });
}

#[gpui::test]
fn input_context_menu_select_all_then_cut(cx: &mut gpui::TestAppContext) {
    let (panel, vcx) = setup(cx);
    panel.update(vcx, |panel, cx| {
        panel
            .input
            .update(cx, |input, cx| input.set_content("cut me please".into(), cx));
    });
    vcx.run_until_parked();
    let composer = vcx.debug_bounds("prompt-input").unwrap();

    right_click(vcx, composer.center());
    click_selector(vcx, "input-context-select-all");
    panel.read_with(vcx, |panel, cx| {
        let snapshot = panel.input.read(cx).snapshot();
        assert_eq!(snapshot.selection_start, 0);
        assert_eq!(snapshot.selection_end, "cut me please".len());
    });

    right_click(vcx, composer.center());
    click_selector(vcx, "input-context-cut");
    assert_eq!(clipboard_text(vcx).as_deref(), Some("cut me please"));
    panel.read_with(vcx, |panel, cx| {
        assert_eq!(panel.input.read(cx).content.as_ref(), "");
    });
}

#[gpui::test]
fn transcript_context_menu_copy_select_all_and_paste_to_input(cx: &mut gpui::TestAppContext) {
    let (panel, vcx) = setup(cx);
    let leaf = vcx.debug_bounds("selectable-text-0-0").unwrap();

    right_click(vcx, leaf.center());
    assert!(vcx.debug_bounds("transcript-context-menu").is_some());
    assert!(vcx.debug_bounds("input-context-menu").is_none());
    panel.read_with(vcx, |panel, _cx| {
        assert!(panel.has_transcript_context_menu());
        assert!(panel.has_open_popup());
    });

    click_selector(vcx, "transcript-context-select-all");
    panel.read_with(vcx, |panel, cx| {
        assert!(
            panel.has_nonempty_transcript_selection(cx),
            "menu select-all must form a transcript selection"
        );
        assert!(!panel.has_transcript_context_menu());
    });
    vcx.update(|window, cx| {
        assert!(
            panel.read(cx).transcript_selection_is_focused(window, cx),
            "menu select-all keeps transcript focus for copy keys"
        );
    });

    right_click(vcx, leaf.center());
    click_selector(vcx, "transcript-context-copy");
    let copied = clipboard_text(vcx).expect("copy must write the clipboard");
    assert!(
        copied.contains(TRANSCRIPT_TEXT),
        "copied text must come from the transcript, got {copied:?}"
    );

    vcx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("pasted draft".to_string()));
    });
    right_click(vcx, leaf.center());
    click_selector(vcx, "transcript-context-paste");
    panel.read_with(vcx, |panel, cx| {
        let content = panel.input.read(cx).content.as_ref();
        assert!(
            content.contains("pasted draft"),
            "paste-to-input must insert clipboard text, got {content:?}"
        );
    });
    vcx.update(|window, cx| {
        assert!(
            panel
                .read(cx)
                .input
                .read(cx)
                .focus_handle
                .is_focused(window),
            "paste-to-input focuses the composer"
        );
    });
}

#[gpui::test]
fn context_menu_escape_and_backdrop_close_without_losing_text(cx: &mut gpui::TestAppContext) {
    let (panel, vcx) = setup(cx);
    panel.update(vcx, |panel, cx| {
        panel
            .input
            .update(cx, |input, cx| input.set_content("keep this draft".into(), cx));
    });
    vcx.run_until_parked();
    let composer = vcx.debug_bounds("prompt-input").unwrap();
    vcx.simulate_click(composer.center(), Default::default());
    vcx.run_until_parked();

    right_click(vcx, composer.center());
    assert!(vcx.debug_bounds("input-context-menu").is_some());
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("input-context-menu").is_none());
    panel.read_with(vcx, |panel, cx| {
        assert_eq!(
            panel.input.read(cx).content.as_ref(),
            "keep this draft",
            "Escape closes the menu instead of clearing the draft"
        );
    });

    let leaf = vcx.debug_bounds("selectable-text-0-0").unwrap();
    right_click(vcx, leaf.center());
    assert!(vcx.debug_bounds("transcript-context-menu").is_some());
    vcx.simulate_click(gpui::point(px(6.), px(6.)), Default::default());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("transcript-context-menu").is_none(),
        "clicking the backdrop closes the transcript menu"
    );
    panel.read_with(vcx, |panel, _| assert!(!panel.has_open_popup()));
}
