# tests/

Workspace-level integration tests (spec §32.4): real Unix sockets, temp files,
the file watcher, temp Git repositories/worktrees, and PTY where required.
Race scenarios from §32.6 live here. Crate-local unit and property tests stay
inside each crate.
