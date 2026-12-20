//! Width allocation follows live columns, not surfaces retained for closing fades.
use super::*;

#[gpui::test]
fn lone_default_panel_fills_canvas_after_its_neighbor_closes(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut w = Workspace::for_test(learning::Coach::new(), cx);
        w.push_test_panel("left", cx);
        w.push_test_panel("right", cx);
        w.active = 1;
        w
    });
    vcx.run_until_parked();
    workspace.update_in(vcx, |w, window, cx| {
        w.close_panel(&ClosePanel, window, cx);
        assert_eq!(w.slots[0].width_fraction, 1.0);
        assert_eq!(w.active, 0);
        assert!(w.slots[1].closing);
        // Settle the same animations as the live host without wall-clock sleeps.
        w.remove_finished_closing_panels(Instant::now() + Duration::from_secs(60), window, cx);
        w.slots[0].animated_width = AnimatedValue::new(1.0, Duration::ZERO);
        cx.notify();
    });
    vcx.run_until_parked();
    let panel = vcx.debug_bounds("panel-0").unwrap();
    let canvas = vcx.debug_bounds("workspace-canvas").unwrap();
    assert!(
        panel.size.width > canvas.size.width * 0.9,
        "lone panel must fill the canvas: {panel:?} in {canvas:?}"
    );
}

#[gpui::test]
fn reopening_during_last_panel_fade_still_gets_full_width(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) = cx.add_window_view(|_, cx| {
        let mut w = Workspace::for_test(learning::Coach::new(), cx);
        w.push_test_panel("closing", cx);
        w.slots[0].close_progress = AnimatedValue::new(1.0, Duration::from_secs(60));
        w
    });
    workspace.update_in(vcx, |w, window, cx| {
        w.close_panel(&ClosePanel, window, cx);
        w.open_local_draft(None, cx);
        assert_eq!(w.slots.len(), 2, "old surface stays mounted for its fade");
        let live = w
            .row_indices(0)
            .filter(|&i| !w.slots[i].closing)
            .collect::<Vec<_>>();
        assert_eq!(live.len(), 1);
        assert_eq!(w.slots[live[0]].width_fraction, 1.0);
        w.open_local_draft(None, cx);
        let live = w
            .row_indices(0)
            .filter(|&i| !w.slots[i].closing)
            .collect::<Vec<_>>();
        assert_eq!(live.len(), 2);
        for i in live {
            assert_eq!(
                w.slots[i].width_fraction, DEFAULT_WIDTH,
                "only live columns share the canvas"
            );
        }
    });
}

#[gpui::test]
fn closing_neighbor_preserves_custom_lone_panel_width(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    for width in [0.25, 0.75, 1.0] {
        workspace.update_in(vcx, |w, window, cx| {
            w.slots.clear();
            w.push_test_panel("custom", cx);
            w.push_test_panel("neighbor", cx);
            w.slots[0].width_fraction = width;
            w.active = 1;
            w.close_panel(&ClosePanel, window, cx);
            assert_eq!(w.slots[0].width_fraction, width);
        });
    }
}

#[gpui::test]
fn new_row_lone_session_fills_row_even_when_other_rows_are_populated(
    cx: &mut gpui::TestAppContext,
) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    workspace.update_in(vcx, |w, _window, cx| {
        w.push_test_panel("row0", cx);
        w.slots[0].width_fraction = 1.0;
        w.active_row = 1;
        w.open_local_draft(None, cx);
        let lone = w.row_indices(1).next().expect("draft on new row");
        assert_eq!(w.slots[lone].row, 1);
        assert_eq!(
            w.slots[lone].width_fraction, 1.0,
            "a lone session on a fresh row fills its row, not half of it"
        );
        assert_eq!(w.slots[0].width_fraction, 1.0);
        // A second live panel on that row demotes both to the split width,
        // without touching the lone panel on the other row.
        w.open_local_draft(None, cx);
        for index in w.row_indices(1) {
            assert_eq!(w.slots[index].width_fraction, DEFAULT_WIDTH);
        }
        assert_eq!(w.slots[0].width_fraction, 1.0);
    });
}

#[gpui::test]
fn moving_panel_between_rows_normalizes_both_rows(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    workspace.update_in(vcx, |w, window, cx| {
        w.push_test_panel("a", cx);
        w.push_test_panel("b", cx);
        w.active_row = 1;
        w.push_test_panel("c", cx);
        w.slots[2].width_fraction = 1.0;
        w.active_row = 0;
        w.active = 1;
        w.move_panel_to_row(1, window, cx);
        // Source row lost its neighbour and expands; the moved panel joins
        // row 1, so its former lone full-width panel steps back to a half.
        assert_eq!(w.slots[0].width_fraction, 1.0, "row 0 lone panel");
        assert_eq!(w.slots[1].width_fraction, DEFAULT_WIDTH, "moved panel");
        assert_eq!(w.slots[2].width_fraction, DEFAULT_WIDTH, "row 1 demoted");
        // Moving back restores the 50/50 source row and leaves row 1's
        // survivor alone at full width again.
        w.move_panel_to_row(-1, window, cx);
        assert_eq!(w.slots[0].width_fraction, DEFAULT_WIDTH);
        assert_eq!(w.slots[1].width_fraction, DEFAULT_WIDTH);
        assert_eq!(w.slots[2].width_fraction, 1.0, "row 1 lone again");
    });
}

#[gpui::test]
fn moving_panel_off_custom_width_row_preserves_custom_width(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    workspace.update_in(vcx, |w, window, cx| {
        w.push_test_panel("custom", cx);
        w.push_test_panel("leaving", cx);
        w.slots[0].width_fraction = 0.25;
        w.active = 1;
        w.move_panel_to_row(1, window, cx);
        assert_eq!(
            w.slots[0].width_fraction, 0.25,
            "a deliberate lone width is not forced to full width"
        );
        assert_eq!(
            w.slots[1].width_fraction, 1.0,
            "the moved default panel is lone (and full width) on its new row"
        );
    });
}

#[gpui::test]
fn restored_lone_default_panel_expands_but_custom_width_survives(
    cx: &mut gpui::TestAppContext,
) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    workspace.update_in(vcx, |w, window, cx| {
        w.push_test_panel("default", cx);
        w.active_row = 1;
        w.push_test_panel("custom", cx);
        let mut snapshot = w.snapshot(window, cx).unwrap();
        // Simulate a snapshot saved while neighbours still existed (or were
        // dropped during restore): lone rows come back at the split width.
        snapshot.slots[0].width_fraction = 0.505;
        assert_eq!(snapshot.slots[0].row, 0);
        snapshot.slots[1].width_fraction = 0.25;
        let snapshot = WorkspaceSnapshot::decode(&snapshot.encode().unwrap()).unwrap();
        w.apply_snapshot(snapshot, cx);
        assert_eq!(w.slots.len(), 2);
        assert_eq!(w.slots[0].row, 0);
        assert_eq!(
            w.slots[0].width_fraction, 1.0,
            "restored lone default panel fills its row"
        );
        assert_eq!(w.slots[1].row, 1);
        assert_eq!(w.slots[1].width_fraction, 0.25, "custom width preserved");
    });
}

#[gpui::test]
fn closing_on_another_row_expands_that_rows_survivor(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    workspace.update_in(vcx, |w, window, cx| {
        w.push_test_panel("other-row", cx);
        w.slots[0].width_fraction = 1.0;
        w.active_row = 1;
        w.push_test_panel("survivor", cx);
        w.push_test_panel("closing", cx);
        w.slots[1].width_fraction = 0.505;
        w.active = 2;
        w.close_panel(&ClosePanel, window, cx);
        assert_eq!(
            w.slots[1].width_fraction, 1.0,
            "closing on row 1 expands row 1's survivor (within float tolerance)"
        );
        assert_eq!(w.slots[0].width_fraction, 1.0);
        assert!(w.slots[2].closing);
    });
}

#[gpui::test]
fn removing_finished_closing_panel_expands_row_survivor(cx: &mut gpui::TestAppContext) {
    let (workspace, vcx) =
        cx.add_window_view(|_, cx| Workspace::for_test(learning::Coach::new(), cx));
    workspace.update_in(vcx, |w, window, cx| {
        w.push_test_panel("survivor", cx);
        w.push_test_panel("finished", cx);
        w.slots[1].closing = true;
        w.slots[1].close_progress = AnimatedValue::new(0.0, Duration::ZERO);
        w.active = 0;
        w.remove_finished_closing_panels(Instant::now() + Duration::from_secs(60), window, cx);
        assert_eq!(w.slots.len(), 1);
        assert_eq!(w.slots[0].width_fraction, 1.0);
    });
}
