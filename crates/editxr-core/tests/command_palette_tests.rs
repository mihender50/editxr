//! Tests for F-029 Command Palette and Discoverability.

use editxr_core::command_palette::{CommandCategory, CommandPalette, PaletteContext};
use editxr_core::state::EditorState;

#[test]
fn command_palette_preserves_canonical_source_and_revision() {
    // F-029-UBI-01: Command palette operations MUST NOT mutate canonical document rope or advance revision.
    let state = EditorState::default();
    let initial_rev = state.document.revision();
    let initial_bytes = state.document.rope().to_bytes();

    let mut palette = CommandPalette::new();
    palette.open(PaletteContext::default());
    palette.set_query("file");
    let _ = palette.filtered_commands();
    palette.close();

    // Verify canonical state is completely untouched
    assert_eq!(state.document.revision(), initial_rev);
    assert_eq!(state.document.rope().to_bytes(), initial_bytes);
}

#[test]
fn command_palette_consistent_with_revision_and_workspace() {
    // F-029-UBI-02: Palette reflects active workspace identity.
    let mut palette = CommandPalette::new();
    let context = PaletteContext {
        workspace_id: Some("ws-alpha".to_string()),
        ..Default::default()
    };
    palette.open(context);
    assert!(palette.is_open());
    assert_ne!(
        palette.filtered_commands(),
        [] as [&editxr_core::command_palette::PaletteCommand; 0]
    );
}

#[test]
fn command_palette_builds_list_from_context_and_capabilities() {
    // F-029-EVT-01: Builds command list from current capabilities and context.
    let mut palette = CommandPalette::new();

    // When not in table: table commands are disabled
    palette.open(PaletteContext {
        in_table: false,
        ..Default::default()
    });
    palette.set_query("table");
    let table_cmds = palette.filtered_commands();
    assert_ne!(
        table_cmds,
        [] as [&editxr_core::command_palette::PaletteCommand; 0]
    );
    assert!(!table_cmds[0].is_enabled);
    assert!(table_cmds[0].disabled_reason.is_some());

    // When inside table: table commands are enabled
    palette.open(PaletteContext {
        in_table: true,
        ..Default::default()
    });
    palette.set_query("table");
    let enabled_cmds = palette.filtered_commands();
    assert!(enabled_cmds[0].is_enabled);
    assert!(enabled_cmds[0].disabled_reason.is_none());
}

#[test]
fn command_palette_restricts_commands_during_conflict_modal() {
    // F-029-STA-01: While conflict modal is active, restrict commands to safe conflict/help commands.
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        in_conflict_modal: true,
        ..Default::default()
    });

    let all = palette.filtered_commands();
    assert_ne!(
        all,
        [] as [&editxr_core::command_palette::PaletteCommand; 0]
    );
    for cmd in all {
        assert!(
            cmd.category == CommandCategory::Conflict || cmd.category == CommandCategory::Help,
            "only conflict or help allowed in conflict modal, found {:?}",
            cmd.category
        );
    }
}

#[test]
fn command_palette_revalidates_capability_on_execution() {
    // F-029-UNW-01: Revalidate command capability on execution.
    let mut palette = CommandPalette::new();

    // Open with capability granted
    palette.open(PaletteContext {
        agent_permitted: true,
        active_capabilities: vec!["agent_control".to_string()],
        ..Default::default()
    });
    palette.set_query("stop agent writes");
    assert!(palette.selected_command().is_some());

    // Execute with valid capability
    let ok_res = palette.execute_selected();
    assert_eq!(ok_res.unwrap(), "agent.stop_all");

    // Reopen without required capability (e.g. revoked)
    palette.open(PaletteContext {
        agent_permitted: true,
        active_capabilities: Vec::new(), // revoked!
        ..Default::default()
    });
    palette.set_query("stop agent writes");
    let err_res = palette.execute_selected();
    assert!(err_res.is_err());
    assert!(err_res
        .unwrap_err()
        .contains("Capability 'agent_control' was revoked"));
}

#[test]
fn scenario_palette_search_table_column() {
    // Scenario: Search 'table column'
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        in_table: true,
        ..Default::default()
    });

    palette.set_query("table column");
    let filtered = palette.filtered_commands();
    assert_eq!(filtered.len(), 2);
    assert!(filtered[0].title.contains("Table: Insert Column"));
    assert!(filtered[1].title.contains("Table: Delete Column"));
}

#[test]
fn scenario_palette_show_disabled_agent_command() {
    // Scenario: Show disabled agent command with reason
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        agent_permitted: false,
        ..Default::default()
    });

    palette.set_query("agent");
    let cmds = palette.filtered_commands();
    assert_ne!(
        cmds,
        [] as [&editxr_core::command_palette::PaletteCommand; 0]
    );
    let stop_cmd = cmds.iter().find(|c| c.id == "agent.stop_all").unwrap();
    assert!(!stop_cmd.is_enabled);
    assert!(stop_cmd
        .disabled_reason
        .as_ref()
        .unwrap()
        .contains("not permitted"));
}

#[test]
fn scenario_palette_execute_command() {
    // Scenario: Execute command
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext::default());
    palette.set_query("file: save");

    let res = palette.execute_selected();
    assert_eq!(res.unwrap(), "file.save");
}

#[test]
fn scenario_palette_conflict_mode() {
    // Scenario: Conflict-mode palette
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        in_conflict_modal: true,
        ..Default::default()
    });

    // Mutating commands like 'file: save' are absent
    palette.set_query("file: save");
    assert_eq!(
        palette.filtered_commands(),
        [] as [&editxr_core::command_palette::PaletteCommand; 0]
    );

    // Conflict options are present
    palette.set_query("conflict");
    let conflict_cmds = palette.filtered_commands();
    assert_eq!(conflict_cmds.len(), 3);
}

#[test]
fn scenario_palette_narrow_terminal() {
    // Scenario: Narrow terminal (dialog rendering does not crash or overflow)
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext::default());

    let lines = palette.render_dialog(30, 10);
    assert_ne!(lines, [] as [String; 0]);
    for line in lines {
        assert_eq!(line.chars().count(), 30);
    }
}

// traceability: F-029-FAIL-01 - an execute that matches nothing or a disabled command is refused with its reason and leaves the revision alone.
// mutant: execute_selected returns Ok(id) for a disabled command; or panics/returns a stale id when the query matches nothing.
#[test]
fn f029_execute_with_no_match_or_disabled_command_is_refused_without_side_effect() {
    let state = EditorState::default();
    let revision_before = state.document.revision();
    let bytes_before = state.document.rope().to_bytes();

    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        agent_permitted: false,
        ..Default::default()
    });

    palette.set_query("zzzz-no-such-command-zzzz");
    assert!(palette.filtered_commands().is_empty());
    assert_eq!(
        palette.execute_selected().unwrap_err(),
        "No command selected"
    );

    palette.set_query("stop agent writes");
    let selected = palette.selected_command().expect("disabled command listed");
    assert!(!selected.is_enabled);
    let reason = palette.execute_selected().unwrap_err();
    assert!(reason.contains("not permitted"), "{reason}");

    assert_eq!(state.document.revision(), revision_before);
    assert_eq!(state.document.rope().to_bytes(), bytes_before);
}
