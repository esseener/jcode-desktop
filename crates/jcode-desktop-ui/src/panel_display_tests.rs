use super::*;

#[test]
fn screenshot_selection_excludes_tool_metadata_but_keeps_user_content() {
    let item = Item::Tool {
        call_id: "private-call".into(),
        name: "agentgrep".into(),
        input: "private/path".into(),
        output: "private-output".into(),
        done: true,
        error: None,
    };
    let mut display = crate::config::DisplayConfig::default();
    assert!(!text_document::segments_with_display(&item, 0, false, true, &display).is_empty());
    display.screenshot_mode = true;
    assert!(text_document::segments_with_display(&item, 0, false, true, &display).is_empty());
    let user = Item::User("User content is not automatically redacted".into());
    assert!(!text_document::segments_with_display(&user, 1, false, false, &display).is_empty());
}

#[test]
fn compact_notification_selection_preserves_full_detail() {
    let notice = Item::Stopped(stop_reason::StopNotice::cancel_requested());
    let display = crate::config::DisplayConfig::default();
    let collapsed = text_document::segments_with_display(&notice, 0, false, false, &display);
    let expanded = text_document::segments_with_display(&notice, 0, false, true, &display);
    assert_eq!(collapsed, expanded);
    assert!(expanded[0].1.contains("Waiting for the runtime"));
}

#[gpui::test]
fn display_thinking_modes_filter_rows_without_mutating_history(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "display-test".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::Reasoning("old private reasoning".into()),
                Item::Assistant("answer".into()),
            ];
            panel.streaming_reasoning = "current reasoning".into();
            panel
        });
        panel.read_with(cx, |panel, _| {
            let mut display = crate::config::DisplayConfig::default();
            assert_eq!(panel.transcript_render_rows_with_display(&display).len(), 3);
            display.thinking_display = crate::config::ThinkingDisplay::Current;
            let current = panel.transcript_render_rows_with_display(&display);
            assert_eq!(current.len(), 2);
            assert_eq!(current[1].index, usize::MAX - 1);
            display.thinking_display = crate::config::ThinkingDisplay::Off;
            assert_eq!(panel.transcript_render_rows_with_display(&display).len(), 1);
            assert_eq!(panel.items.len(), 2);
            assert!(
                matches!(&panel.items[0], Item::Reasoning(text) if text == "old private reasoning")
            );
            display.thinking_display = crate::config::ThinkingDisplay::Full;
            assert_eq!(panel.transcript_render_rows_with_display(&display).len(), 3);
        });
    });
}

#[test]
fn every_display_preference_participates_in_derived_cache_key() {
    let base = TranscriptDerivedKey {
        items_revision: 1,
        applet_rows_version: 2,
        streaming: 3,
        expansions: 4,
        process_expansions: 5,
        display: crate::config::DisplayConfig::default(),
    };
    for setting in [
        "alignment",
        "compact_notifications",
        "show_agentgrep_output",
        "tool_call_details",
        "thinking_display",
        "diff_display",
        "debug_visual",
        "screenshot_mode",
        "collapse_process",
    ] {
        let mut next = base.clone();
        match setting {
            "alignment" => next.display.alignment = crate::config::TextAlignment::Right,
            "compact_notifications" => next.display.compact_notifications = false,
            "show_agentgrep_output" => next.display.show_agentgrep_output = true,
            "tool_call_details" => next.display.tool_call_details = true,
            "thinking_display" => {
                next.display.thinking_display = crate::config::ThinkingDisplay::Off
            }
            "diff_display" => next.display.diff_display = crate::config::DiffDisplay::File,
            "debug_visual" => next.display.debug_visual = true,
            "screenshot_mode" => next.display.screenshot_mode = true,
            "collapse_process" => next.display.collapse_process = true,
            _ => unreachable!(),
        }
        assert!(base != next, "{setting} must invalidate derived rows");
    }
}

fn process_test_tool(name: &str, done: bool, error: Option<&str>) -> Item {
    Item::Tool {
        call_id: format!("call-{name}"),
        name: name.to_owned(),
        input: r#"{"intent":"Do the thing","command":"ls"}"#.into(),
        output: "output".into(),
        done,
        error: error.map(str::to_owned),
    }
}

fn row_kind(panel: &Panel, row: &TranscriptRenderRow) -> String {
    match panel.row_item(row) {
        Item::User(_) => "user".into(),
        Item::Assistant(_) => "assistant".into(),
        Item::Reasoning(_) => "reasoning".into(),
        Item::Tool { name, .. } if name == PROCESS_GROUP_TOOL => "process".into(),
        Item::Tool { name, .. } => format!("tool:{name}"),
        _ => "other".into(),
    }
}

fn row_kinds(panel: &Panel, rows: &[TranscriptRenderRow]) -> Vec<String> {
    rows.iter().map(|row| row_kind(panel, row)).collect()
}

fn process_header(row: &TranscriptRenderRow) -> (String, String, String, bool, Option<String>) {
    match &row.source {
        TranscriptRowSource::Owned(item) => match item.as_ref() {
            Item::Tool {
                call_id,
                name,
                input,
                output,
                done,
                error,
            } if name == PROCESS_GROUP_TOOL => {
                (call_id.clone(), input.clone(), output.clone(), *done, error.clone())
            }
            other => panic!("expected process header, got {other:?}"),
        },
        TranscriptRowSource::Settled(index) => panic!("expected process header, got settled {index}"),
    }
}

#[gpui::test]
fn collapse_process_folds_runs_expands_and_preserves_disabled_behavior(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-test".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("question".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", true, None),
                process_test_tool("read", true, None),
                Item::Assistant("answer".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(row_kinds(panel, &rows), ["user", "process", "assistant"]);
            let (key, summary, stats, done, error) = process_header(&rows[1]);
            assert_eq!(key, process_group_key(1));
            assert_eq!(stats, "1:2:2:0");
            assert!(summary.contains("bash"), "{summary}");
            assert!(summary.contains("read"), "{summary}");
            assert!(done);
            assert_eq!(error, None);
        });
        panel.update(cx, |panel, _| {
            panel.process_expanded.insert(process_group_key(1));
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                [
                    "user",
                    "process",
                    "reasoning",
                    "tool:bash",
                    "tool:read",
                    "assistant"
                ]
            );
        });
        let mut disabled = crate::config::DisplayConfig::default();
        disabled.collapse_process = false;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&disabled);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "reasoning", "tool:bash", "tool:read", "assistant"]
            );
        });
    });
}

#[gpui::test]
fn collapse_process_consolidates_one_fold_per_turn_while_surfacing_cards(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let edit_tool = || Item::Tool {
            call_id: "call-edit".into(),
            name: "edit".into(),
            input: r#"{"file_path":"src/main.rs","old_string":"before","new_string":"after"}"#
                .into(),
            output: "Applied".into(),
            done: true,
            error: None,
        };
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-cards".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("turn 1".into()),
                Item::Reasoning("thinking 1".into()),
                process_test_tool("bash", true, None),
                Item::Assistant("checking file before edit".into()),
                edit_tool(),
                Item::Tool {
                    call_id: "call-ask".into(),
                    name: "user_response".into(),
                    input: r#"{"content":"Pick one"}"#.into(),
                    output: String::new(),
                    done: true,
                    error: None,
                },
                Item::Reasoning("thinking 2".into()),
                process_test_tool("read", true, None),
                Item::Assistant("turn 1 final answer".into()),
                Item::User("turn 2".into()),
                process_test_tool("agentgrep", true, None),
                Item::Assistant("turn 2 final answer".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                [
                    "user",
                    "process",
                    "tool:edit",
                    "tool:user_response",
                    "assistant",
                    "user",
                    "process",
                    "assistant",
                ],
                "each turn collapses to one process fold while keeping diff/interactive cards and final replies visible"
            );
            let (turn1_key, turn1_summary, turn1_stats, _, _) = process_header(&rows[1]);
            assert_eq!(turn1_key, process_group_key(1));
            assert_eq!(turn1_stats, "2:2:2:0");
            assert!(turn1_summary.contains("bash"), "{turn1_summary}");
            assert!(turn1_summary.contains("read"), "{turn1_summary}");
            let (turn2_key, turn2_summary, turn2_stats, _, _) = process_header(&rows[6]);
            assert_eq!(turn2_key, process_group_key(10));
            assert_eq!(turn2_stats, "0:1:1:0");
            assert!(turn2_summary.contains("agentgrep"), "{turn2_summary}");

            let inline_html = Item::Tool {
                call_id: "call-html".into(),
                name: jcode_sdk::api::inline_html::NAME.to_owned(),
                input: "{}".into(),
                output: String::new(),
                done: true,
                error: None,
            };
            assert!(!panel.row_is_process_collapsible(&inline_html, &display));
            let edit = edit_tool();
            assert!(
                !panel.row_is_process_collapsible(&edit, &display),
                "edit previews stay visible while diff display is not Off"
            );
            let mut diff_off = display.clone();
            diff_off.diff_display = crate::config::DiffDisplay::Off;
            assert!(panel.row_is_process_collapsible(&edit, &diff_off));
        });

        // Expanding turn 1 exposes its reasoning, tools, and intermediate narration
        // nested inside the process group without affecting turn 2.
        panel.update(cx, |panel, _| {
            panel.process_expanded.insert(process_group_key(1));
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                [
                    "user",
                    "process",
                    "reasoning",
                    "tool:bash",
                    "assistant",
                    "reasoning",
                    "tool:read",
                    "tool:edit",
                    "tool:user_response",
                    "assistant",
                    "user",
                    "process",
                    "assistant",
                ]
            );
            assert!(rows[2..7].iter().all(|row| row.in_process_group));
            assert!(!rows[1].in_process_group);
            assert!(!rows[7].in_process_group);
            assert!(!rows[9].in_process_group);
        });

        // An assistant explanation before a rich card with no later assistant
        // reply must remain visible outside the process fold.
        panel.update(cx, |panel, _| {
            panel.process_expanded.clear();
            *panel.items = vec![
                Item::User("chart".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("read", true, None),
                Item::Assistant("Here is the rendered view:".into()),
                Item::Tool {
                    call_id: "call-html".into(),
                    name: jcode_sdk::api::inline_html::NAME.to_owned(),
                    input: "{}".into(),
                    output: String::new(),
                    done: true,
                    error: None,
                },
            ];
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "process", "assistant", "tool:inline_html"]
            );
        });
    });
}

#[gpui::test]
fn collapse_process_headers_report_running_and_failed_work(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-states".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("question".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", false, None),
                Item::Assistant("answer".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(row_kinds(panel, &rows), ["user", "process", "assistant"]);
            let (_, summary, stats, done, error) = process_header(&rows[1]);
            assert!(!done, "running work stays visibly active in the header");
            assert_eq!(summary.contains("bash"), true, "{summary}");
            assert!(summary.contains("Do the thing"), "{summary}");
            assert_eq!(stats, "1:1:0:0");
            assert_eq!(error, None);
        });
        panel.update(cx, |panel, _| {
            *panel.items = vec![
                Item::User("question".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", true, Some("boom failed")),
                Item::Assistant("answer".into()),
            ];
            panel.process_expanded.clear();
            panel.process_collapsed.clear();
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "process", "reasoning", "tool:bash", "assistant"],
                "failed groups default to expanded so errors are not hidden"
            );
            let (_, summary, stats, done, error) = process_header(&rows[1]);
            assert_eq!(stats, "1:1:1:1");
            assert!(done);
            assert_eq!(error.as_deref(), Some("boom failed"));
            assert!(summary.contains("bash"), "{summary}");
        });
        panel.update(cx, |panel, _| {
            panel.process_collapsed.insert(process_group_key(1));
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(row_kinds(panel, &rows), ["user", "process", "assistant"]);
            let (_, _, _, _, error) = process_header(&rows[1]);
            assert_eq!(error.as_deref(), Some("boom failed"));
        });
    });
}

#[test]
fn assistant_contains_chinese_detects_common_cjk_ranges() {
    assert!(assistant_contains_chinese("我先帮你查一下配置"));
    assert!(assistant_contains_chinese("hello 世界"));
    assert!(assistant_contains_chinese("\u{3400}"));
    assert!(assistant_contains_chinese("\u{f900}"));
    assert!(assistant_contains_chinese("\u{20000}"));
    assert!(!assistant_contains_chinese("Final answer in English."));
    assert!(!assistant_contains_chinese(""));
    assert!(!assistant_contains_chinese("12345 !!!"));
}

#[gpui::test]
fn collapse_process_keeps_chinese_assistant_visible_between_tools(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-chinese-between-tools".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("问题".into()),
                Item::Reasoning("先想一想".into()),
                process_test_tool("bash", true, None),
                Item::Assistant("checking the file".into()),
                Item::Assistant("我正在查看这个文件".into()),
                process_test_tool("read", true, None),
                Item::Assistant("查看完成，结论如下".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "process", "assistant", "assistant"]
            );
            assert!(
                matches!(panel.row_item(&rows[2]), Item::Assistant(text) if text == "我正在查看这个文件"),
                "Chinese interim report stays visible outside the fold"
            );
            assert!(
                matches!(panel.row_item(&rows[3]), Item::Assistant(text) if text == "查看完成，结论如下")
            );
            assert!(!rows[2].in_process_group);
            assert!(!rows[3].in_process_group);
            let (key, summary, stats, _, _) = process_header(&rows[1]);
            assert_eq!(key, process_group_key(1));
            assert_eq!(stats, "1:2:2:0");
            assert!(
                summary.contains("1 update") || summary.contains("1 条过程说明"),
                "only the folded English note counts, got {summary}"
            );
            assert!(
                !summary.contains("2 updates") && !summary.contains("2 条过程说明"),
                "visible Chinese prose is not counted as a folded note, got {summary}"
            );
        });
        panel.update(cx, |panel, _| {
            panel.process_expanded.insert(process_group_key(1));
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                [
                    "user",
                    "process",
                    "reasoning",
                    "tool:bash",
                    "assistant",
                    "tool:read",
                    "assistant",
                    "assistant",
                ]
            );
            assert!(
                matches!(panel.row_item(&rows[2]), Item::Reasoning(text) if text == "先想一想"),
                "Chinese reasoning still folds"
            );
            assert!(
                matches!(panel.row_item(&rows[4]), Item::Assistant(text) if text == "checking the file")
            );
            assert!(rows[2..6].iter().all(|row| row.in_process_group));
            assert!(!rows[1].in_process_group);
            assert!(!rows[6].in_process_group);
            assert!(!rows[7].in_process_group);
        });
    });
}

#[gpui::test]
fn collapse_process_keeps_leading_chinese_preamble_above_fold(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-chinese-preamble".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("问题".into()),
                Item::Assistant("我先帮你查一下配置".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", true, None),
                Item::Assistant("配置已经查好了".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "assistant", "process", "assistant"]
            );
            assert!(
                matches!(panel.row_item(&rows[1]), Item::Assistant(text) if text == "我先帮你查一下配置")
            );
            assert!(
                matches!(panel.row_item(&rows[3]), Item::Assistant(text) if text == "配置已经查好了")
            );
            assert!(!rows[1].in_process_group);
            assert!(!rows[3].in_process_group);
            let (key, _, stats, _, _) = process_header(&rows[2]);
            assert_eq!(key, process_group_key(2));
            assert_eq!(stats, "1:1:1:0");
        });
        panel.update(cx, |panel, _| {
            panel.process_expanded.insert(process_group_key(2));
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                [
                    "user",
                    "assistant",
                    "process",
                    "reasoning",
                    "tool:bash",
                    "assistant",
                ]
            );
            assert!(!rows[1].in_process_group);
            assert!(rows[3].in_process_group);
            assert!(rows[4].in_process_group);
            assert!(!rows[5].in_process_group);
        });
    });
}

#[gpui::test]
fn collapse_process_promotes_only_non_chinese_before_diff_card(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let edit_tool = || Item::Tool {
            call_id: "call-edit".into(),
            name: "edit".into(),
            input: r#"{"file_path":"src/main.rs","old_string":"before","new_string":"after"}"#
                .into(),
            output: "Applied".into(),
            done: true,
            error: None,
        };
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-before-diff".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("改一下".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", true, None),
                Item::Assistant("我来修改这个文件".into()),
                edit_tool(),
                Item::Assistant("修改完成了".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "process", "assistant", "tool:edit", "assistant"]
            );
            assert!(
                matches!(panel.row_item(&rows[2]), Item::Assistant(text) if text == "我来修改这个文件"),
                "Chinese narration before a diff card is not promoted into the fold"
            );
            assert!(!rows[2].in_process_group);
            let (key, summary, stats, _, _) = process_header(&rows[1]);
            assert_eq!(key, process_group_key(1));
            assert_eq!(stats, "1:1:1:0");
            assert!(
                !summary.contains("update") && !summary.contains("过程说明"),
                "no folded note is reported for the visible Chinese prose, got {summary}"
            );
        });
        panel.update(cx, |panel, _| {
            *panel.items = vec![
                Item::User("edit it".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", true, None),
                Item::Assistant("editing the file now".into()),
                edit_tool(),
                Item::Assistant("Edit applied.".into()),
            ];
            panel.process_expanded.clear();
            panel.process_collapsed.clear();
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                ["user", "process", "tool:edit", "assistant"]
            );
            let (key, summary, stats, _, _) = process_header(&rows[1]);
            assert_eq!(key, process_group_key(1));
            assert_eq!(stats, "1:1:1:0");
            assert!(
                summary.contains("1 update") || summary.contains("1 条过程说明"),
                "the folded English note is reported, got {summary}"
            );
        });
        panel.update(cx, |panel, _| {
            panel.process_expanded.insert(process_group_key(1));
        });
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(
                row_kinds(panel, &rows),
                [
                    "user",
                    "process",
                    "reasoning",
                    "tool:bash",
                    "assistant",
                    "tool:edit",
                    "assistant",
                ]
            );
            assert!(
                matches!(panel.row_item(&rows[4]), Item::Assistant(text) if text == "editing the file now")
            );
            assert!(rows[4].in_process_group);
            assert!(!rows[5].in_process_group);
            assert!(!rows[6].in_process_group);
        });
    });
}

#[gpui::test]
fn collapse_process_keeps_pure_english_final_reply_visible(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "collapse-process-english-final".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            *panel.items = vec![
                Item::User("question".into()),
                Item::Reasoning("thinking".into()),
                process_test_tool("bash", true, None),
                Item::Assistant("Final answer in English.".into()),
            ];
            panel
        });
        let mut display = crate::config::DisplayConfig::default();
        display.collapse_process = true;
        panel.read_with(cx, |panel, _| {
            let rows = panel.transcript_render_rows_with_display(&display);
            assert_eq!(row_kinds(panel, &rows), ["user", "process", "assistant"]);
            assert!(
                matches!(panel.row_item(&rows[2]), Item::Assistant(text) if text == "Final answer in English.")
            );
            assert!(!rows[2].in_process_group);
            let (key, _, stats, _, _) = process_header(&rows[1]);
            assert_eq!(key, process_group_key(1));
            assert_eq!(stats, "1:1:1:0");
        });
    });
}

#[gpui::test]
fn text_scale_generation_change_invalidates_transcript_measurements(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        let panel = cx.new(|cx| {
            Panel::new(
                "text-scale-generation".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            )
        });
        panel.update(cx, |panel, _| {
            panel.last_text_scale_generation =
                crate::ui_scale::generation().wrapping_sub(1);
            panel.transcript_measurements.dirty = false;
            assert!(panel.sync_text_scale_generation());
            assert_eq!(
                panel.last_text_scale_generation,
                crate::ui_scale::generation()
            );
            assert!(panel.transcript_measurements.dirty);
            panel.transcript_measurements.dirty = false;
            assert!(!panel.sync_text_scale_generation());
        });
    });
}

#[gpui::test]
fn ctrl_wheel_does_not_scroll_transcript(cx: &mut gpui::TestAppContext) {
    struct ZoomPanelHost {
        panel: Entity<Panel>,
    }

    impl gpui::Render for ZoomPanelHost {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div()
                .size_full()
                .relative()
                .child(crate::ui_scale::wheel_capture_reset())
                .child(self.panel.clone())
                .child(crate::ui_scale::global_zoom_capture(|next, _, cx| {
                    crate::ui_scale::persist_text_scale_async(next, cx);
                    cx.refresh_windows();
                }))
                .children(crate::ui_scale::render_zoom_hud(window))
        }
    }

    let _guard = crate::DisplayScaleTestGuard::lock();
    crate::config::set_text_scale_memory(1.0);
    let (host, vcx) = cx.add_window_view(|_, cx| {
        let panel = cx.new(|cx| {
            let mut panel = Panel::new(
                "ctrl-wheel-zoom".into(),
                None,
                None,
                crate::harness::spawn_inert(),
                cx,
            );
            for n in 0..80 {
                panel.items.push(Item::Assistant(format!("message {n}")));
            }
            panel
        });
        ZoomPanelHost { panel }
    });
    let panel = host.read_with(vcx, |host, _| host.panel.clone());
    vcx.run_until_parked();
    panel.update(vcx, |_panel, cx| cx.notify());
    vcx.run_until_parked();
    let transcript = vcx.debug_bounds("transcript").expect("transcript painted");
    let before = panel.read_with(vcx, |panel, _| panel.test_scroll_offset_y());
    let mut modifiers = gpui::Modifiers::default();
    modifiers.control = true;
    assert!(crate::ui_scale::is_zoom_modifier(modifiers));
    vcx.simulate_event(gpui::ScrollWheelEvent {
        position: transcript.center(),
        delta: gpui::ScrollDelta::Lines(gpui::point(0.0, 3.0)),
        modifiers,
        touch_phase: gpui::TouchPhase::Moved,
    });
    vcx.run_until_parked();
    let (after, remaining, frame_started, stick_to_bottom) = panel.read_with(vcx, |panel, _| {
        (
            panel.test_scroll_offset_y(),
            panel.transcript_wheel_glide.remaining,
            panel.transcript_wheel_frame.is_some(),
            panel.stick_to_bottom,
        )
    });
    assert!(
        (crate::config::text_scale() - 1.1).abs() < 1e-4,
        "ctrl+wheel over transcript should zoom text_scale, got {}",
        crate::config::text_scale()
    );
    assert!(
        after <= before,
        "zoom wheel must not scroll transcript upward (before={before:?}, after={after:?})"
    );
    assert_eq!(remaining, 0.0, "zoom wheel must not start momentum");
    assert!(!frame_started);
    assert!(stick_to_bottom, "zoom wheel must keep follow mode");

    // At the upper zoom bound, further Ctrl+wheel ticks keep text size fixed
    // and must still be consumed before GPUI's list can scroll.
    crate::config::set_text_scale_memory(crate::config::MAX_TEXT_SCALE);
    vcx.update(|_, cx| cx.refresh_windows());
    vcx.run_until_parked();
    let before_at_max = panel.read_with(vcx, |panel, _| panel.test_scroll_offset_y());
    vcx.simulate_event(gpui::ScrollWheelEvent {
        position: transcript.center(),
        delta: gpui::ScrollDelta::Lines(gpui::point(0.0, 3.0)),
        modifiers,
        touch_phase: gpui::TouchPhase::Moved,
    });
    vcx.run_until_parked();
    let (after_at_max, remaining_at_max, frame_at_max, stick_at_max) =
        panel.read_with(vcx, |panel, _| {
            (
                panel.test_scroll_offset_y(),
                panel.transcript_wheel_glide.remaining,
                panel.transcript_wheel_frame.is_some(),
                panel.stick_to_bottom,
            )
        });
    assert_eq!(
        after_at_max, before_at_max,
        "zoom wheel at bound must not move the transcript"
    );
    assert_eq!(remaining_at_max, 0.0, "zoom wheel must not start momentum");
    assert!(!frame_at_max);
    assert!(stick_at_max, "zoom wheel must keep follow mode");
}
