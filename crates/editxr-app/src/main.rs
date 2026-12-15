//! `editxr` binary entry point.
//!
//! `open` reads a file through `editxr-fs`, decodes it into the canonical
//! rope and starts the interactive editor (`editxr-terminal` owns the event
//! loop, terminal setup and key handling).

#[cfg(unix)]
mod codex_foreground;

use std::process::ExitCode;

use editxr_app::config_loader::{load_open_configuration, ConfigEnv};
use editxr_app::{parse_cli_args, CliCommand, ImageKeyCommand, OpenOptions, Session};
use editxr_core::{reduce, AppCommand, CommandQueue, EditorState, WorkspaceTrust};

fn main() -> ExitCode {
    let args: Vec<String> = if let Ok(args) = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect()
    {
        args
    } else {
        eprintln!("editxr: command-line arguments must be valid UTF-8");
        return ExitCode::from(2);
    };
    match parse_cli_args(&args) {
        Ok(CliCommand::New) => new_untitled(),
        Ok(CliCommand::Version) => {
            println!("editxr {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Help) => {
            print_usage();
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Open {
            options,
            trust,
            allow_agent_writes,
            disable_reviewer_proposals,
            web,
            web_port,
        }) => open(
            &options,
            trust,
            allow_agent_writes,
            disable_reviewer_proposals,
            web,
            web_port,
        ),
        Ok(CliCommand::MigrateConfig {
            from_version,
            input,
            output,
        }) => match editxr_app::cli::migrate_config_file(&input, &output, from_version) {
            Ok(()) => {
                println!(
                    "migrated {} to schema 1.0 at {}",
                    input.display(),
                    output.display()
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("editxr: migration failed: {err}");
                ExitCode::from(1)
            }
        },
        Ok(CliCommand::ImageKey { subcommand }) => run_image_key(subcommand),
        #[cfg(unix)]
        Ok(CliCommand::CodexSpawn { args }) => run_codex(args),
        Ok(CliCommand::CopilotSpawn { args }) => run_copilot(&args),
        Ok(CliCommand::CopilotMcp {
            policy,
            workspace,
            file,
        }) => editxr_app::copilot_mcp::run(policy.as_deref(), workspace.as_deref(), &file),
        Ok(CliCommand::ClaudeSpawn { args }) => run_claude(&args),
        Ok(CliCommand::ClaudeHeadless {
            task_id,
            timeout_secs,
            args,
        }) => editxr_app::claude_headless::run_headless(&task_id, timeout_secs, &args),
        Ok(CliCommand::ClaudeMcp { workspace, file }) => {
            editxr_app::claude_mcp::run_claude_mcp(workspace.as_deref(), &file)
        }
        Ok(CliCommand::CopilotInstallTemplate { kind, output_dir }) => {
            match editxr_ipc::copilot::CopilotConfigManager::install_template(&output_dir, kind) {
                Ok(path) => {
                    println!("installed Copilot template at {}", path.display());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("editxr: template installation failed: {err}");
                    ExitCode::from(1)
                }
            }
        }
        Ok(CliCommand::McpAttach { socket, role }) => {
            editxr_app::mcp_attach::run_mcp_attach(socket.as_deref(), role)
        }
        Err(err) => report_cli_error(&args, &err),
    }
}

fn report_cli_error(args: &[String], err: &editxr_app::CliError) -> ExitCode {
    // MCP routes reserve stdout for protocol frames even on syntax errors.
    // Keep diagnostics single-line and avoid emitting usage text there.
    let is_mcp_stdio_route = (args.first().map(String::as_str) == Some("integrations")
        && args.get(2).map(String::as_str) == Some("mcp"))
        || (args.first().map(String::as_str) == Some("mcp")
            && args.get(1).map(String::as_str) == Some("--attach"));
    let clean: String = err
        .to_string()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    eprintln!("editxr: {clean}");
    if !is_mcp_stdio_route {
        print_usage();
    }
    ExitCode::from(2)
}

/// Replace editxr with the same absolute PATH candidate accepted by the doctor.
/// Claude retains its own permissions, signals and process exit status.
#[cfg(unix)]
fn run_claude(args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;

    let Some(executable) =
        editxr_ipc::claude::ClaudeDoctor::resolve_executable(std::path::Path::new("claude"))
    else {
        eprintln!("editxr: Claude executable not found on absolute PATH entries");
        return ExitCode::from(127);
    };
    let err = std::process::Command::new(executable).args(args).exec();
    eprintln!("editxr: could not launch Claude: {err}");
    ExitCode::from(match err.kind() {
        std::io::ErrorKind::NotFound => 127,
        std::io::ErrorKind::PermissionDenied => 126,
        _ => 1,
    })
}

#[cfg(not(unix))]
fn run_claude(_args: &[String]) -> ExitCode {
    eprintln!("editxr: Claude CLI spawn is supported on Unix only");
    ExitCode::from(1)
}

/// Launch the installed Codex CLI and preserve its exit status.
/// Permission flags are intentionally left to Codex's own policy.
#[cfg(unix)]
fn run_codex(args: Vec<String>) -> ExitCode {
    use std::os::fd::AsFd;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::{Arc, Mutex};

    let terminal = codex_terminal();
    let mut signals = match signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGQUIT,
    ]) {
        Ok(signals) => signals,
        Err(err) => {
            eprintln!("editxr: could not monitor Codex signals: {err}");
            return ExitCode::from(1);
        }
    };
    let handle = signals.handle();
    let mut command = std::process::Command::new("codex");
    // Keep Codex out of editxr's group so job-control signals reach it once.
    command.process_group(0);
    let mut child = match command.args(args).spawn() {
        Ok(child) => child,
        Err(err) => {
            eprintln!("editxr: could not launch Codex: {err}");
            return ExitCode::from(match err.kind() {
                std::io::ErrorKind::NotFound => 127,
                std::io::ErrorKind::PermissionDenied => 126,
                _ => 1,
            });
        }
    };
    let child_group = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    let Some(child_group) = child_group else {
        eprintln!("editxr: Codex process id is outside the supported range");
        let _ = child.kill();
        let _ = child.wait();
        return ExitCode::from(1);
    };
    if let Some(terminal) = terminal.as_ref() {
        // Terminal keyboard signals now reach Codex directly; signals sent to
        // editxr itself are still forwarded by the signal thread below.
        if let Err(err) = rustix::termios::tcsetpgrp(terminal.as_fd(), child_group) {
            eprintln!("editxr: could not give Codex the foreground terminal: {err}");
            let _ = child.kill();
            let _ = child.wait();
            restore_codex_terminal(Some(terminal));
            return ExitCode::from(1);
        }
        let _ = rustix::process::kill_process_group(child_group, rustix::process::Signal::CONT);
    }
    // Serialize signaling against try_wait's reap. The ordering is not
    // independently exercised by a deterministic test (untested by construction).
    let child_is_waitable = Arc::new(Mutex::new(true));
    let forwarder_child_state = Arc::clone(&child_is_waitable);
    let forwarder = std::thread::spawn(move || {
        for signal in signals.forever().filter_map(codex_signal) {
            let waitable = forwarder_child_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !*waitable {
                break;
            }
            // The signal is best-effort if Codex exited between its last poll
            // and delivery. The mutex prevents the child from being reaped
            // between the waitability check and this syscall.
            let _ = rustix::process::kill_process(child_group, signal);
        }
    });
    let status = loop {
        let mut waitable = child_is_waitable
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match child.try_wait() {
            Ok(Some(status)) => {
                *waitable = false;
                break Ok(status);
            }
            Ok(None) => {
                drop(waitable);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(err) => {
                *waitable = false;
                break Err(err);
            }
        }
    };
    handle.close();
    let _ = forwarder.join();
    if status.is_err() {
        // Do not reclaim the terminal while a child whose wait failed may
        // still be running. The normal/error/signal exit paths are reaped above.
        let _ = child.kill();
        let _ = child.wait();
    }
    if !restore_codex_terminal(terminal.as_ref()) {
        return ExitCode::from(1);
    }
    match status {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => ExitCode::from(
                u8::try_from(status.signal().map_or(1, |signal| 128 + signal)).unwrap_or(1),
            ),
        },
        Err(err) => {
            eprintln!("editxr: could not wait for Codex: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(unix)]
fn restore_codex_terminal(terminal: Option<&std::fs::File>) -> bool {
    terminal.is_none_or(|terminal| match codex_foreground::restore(terminal) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("editxr: could not restore the foreground terminal: {err}");
            false
        }
    })
}

#[cfg(unix)]
fn codex_terminal() -> Option<std::fs::File> {
    std::io::stdin()
        .is_terminal()
        .then(|| std::fs::File::open("/dev/tty").ok())
        .flatten()
        .filter(std::io::IsTerminal::is_terminal)
}

#[cfg(unix)]
fn codex_signal(signal: i32) -> Option<rustix::process::Signal> {
    match signal {
        signal_hook::consts::SIGINT => Some(rustix::process::Signal::INT),
        signal_hook::consts::SIGQUIT => Some(rustix::process::Signal::QUIT),
        _ => None,
    }
}

/// Replace editxr with Copilot from an absolute PATH entry on Unix.
/// Replacing the parent process preserves terminal signal delivery and Copilot's
/// exact exit status; relative PATH entries cannot select a project-local binary.
#[cfg(unix)]
fn run_copilot(args: &[String]) -> ExitCode {
    use std::os::unix::process::CommandExt;

    let mut found_permission_denied = false;
    for executable in copilot_path_candidates() {
        let err = std::process::Command::new(executable).args(args).exec();
        match err.kind() {
            std::io::ErrorKind::PermissionDenied => found_permission_denied = true,
            std::io::ErrorKind::NotFound => {}
            // ENOTDIR means this PATH component is a file, not a directory;
            // try the remaining candidates just as for ENOENT and EACCES.
            _ if is_not_directory_error(&err) => {}
            _ => {
                eprintln!("editxr: could not launch Copilot: {err}");
                return copilot_launch_error_code(err.kind());
            }
        }
    }
    let (kind, reason) = if found_permission_denied {
        (
            std::io::ErrorKind::PermissionDenied,
            "Copilot executable on PATH is not executable",
        )
    } else {
        (
            std::io::ErrorKind::NotFound,
            "Copilot executable not found on absolute PATH entries",
        )
    };
    eprintln!("editxr: could not launch Copilot: {reason}");
    copilot_launch_error_code(kind)
}

#[cfg(unix)]
fn is_not_directory_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::NotADirectory
}

/// Copilot process replacement is currently supported on Unix only.
#[cfg(not(unix))]
fn run_copilot(_args: &[String]) -> ExitCode {
    eprintln!("editxr: Copilot CLI spawn is supported on Unix only");
    ExitCode::from(1)
}

#[cfg(unix)]
fn copilot_launch_error_code(kind: std::io::ErrorKind) -> ExitCode {
    ExitCode::from(match kind {
        std::io::ErrorKind::NotFound => 127,
        std::io::ErrorKind::PermissionDenied => 126,
        _ => 1,
    })
}

#[cfg(unix)]
fn copilot_path_candidates() -> Vec<std::path::PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("copilot"))
        .collect()
}

/// `editxr image-key status|set` (#471, ADR-471 D8). The key is read with echo
/// off (or from piped stdin) and never appears on argv, stdout or stderr.
fn run_image_key(subcommand: ImageKeyCommand) -> ExitCode {
    use editxr_imagegen::credential::{read_key_from_reader, read_key_interactive};
    let helper = editxr_imagegen::CredentialHelper::system();
    match subcommand {
        ImageKeyCommand::Status => {
            println!("{}", helper.status());
            ExitCode::SUCCESS
        }
        ImageKeyCommand::Set => {
            let key = if std::io::stdin().is_terminal() {
                let mut env = editxr_core::theme::ColorEnv::from_process();
                env.no_color = std::env::var_os("NO_COLOR").is_some();
                let mode = editxr_core::theme::detect_color_mode(
                    &editxr_core::CapabilitySet::none(),
                    &env,
                );
                let style = editxr_core::modal_theme::modal_style(
                    &editxr_core::theme::Theme::charmtone_pantera(),
                    mode,
                    editxr_core::modal_theme::ModalRole::Body,
                );
                let prompt = editxr_terminal::styled_prompt(
                    "Image API key (input is hidden): ",
                    style.fg,
                    style.bg,
                );
                read_key_interactive(&prompt)
            } else {
                read_key_from_reader(std::io::stdin())
            };
            match key {
                Err(err) => {
                    eprintln!("editxr: {err}");
                    ExitCode::from(1)
                }
                Ok(key) => match helper.store(&key) {
                    Ok(()) => {
                        eprintln!("editxr: image key stored in the OS keychain");
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!(
                            "editxr: could not store the key ({err}); set {} instead",
                            editxr_imagegen::ENV_VAR
                        );
                        ExitCode::from(1)
                    }
                },
            }
        }
    }
}

fn new_untitled() -> ExitCode {
    if let Err(reason) = editxr_app::credit_proof::validate_env() {
        eprintln!("editxr: {reason}");
        return ExitCode::from(2);
    }
    if !std::io::stdout().is_terminal() {
        eprintln!("editxr: an untitled document requires a terminal");
        return ExitCode::from(2);
    }
    let session = Session::untitled();
    let document = editxr_document::DocumentState::default();
    let options = OpenOptions {
        path: std::path::PathBuf::new(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    if let Err(err) = editxr_app::run_interactive(session, &document, &options) {
        eprintln!("editxr: terminal error: {err}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

use std::io::IsTerminal;

#[allow(clippy::too_many_arguments)]
fn open_with_web(
    session: Session,
    document: &editxr_document::DocumentState,
    opts: &OpenOptions,
    config: editxr_core::ConfigManager,
    trust: WorkspaceTrust,
    allow_agent_writes: bool,
    disable_reviewer_proposals: bool,
    web_port: Option<u16>,
) -> ExitCode {
    if let Err(reason) = editxr_app::validate_web_startup_guards_for(
        cfg!(unix),
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
        document.rope().len_bytes(),
    ) {
        eprintln!("editxr: {reason}");
        return ExitCode::from(2);
    }
    let listener = match editxr_web::http::bind_loopback_no_reuseaddr(web_port.unwrap_or(0)) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("editxr: failed to bind web listener: {err}");
            return ExitCode::from(2);
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(err) => {
            eprintln!("editxr: failed to inspect web listener address: {err}");
            return ExitCode::from(2);
        }
    };
    let web_session = std::sync::Arc::new(editxr_web::session::SessionService::new());
    {
        use std::io::Write as _;
        let token = match web_session.mint_token() {
            Ok(token) => token,
            Err(err) => {
                eprintln!("editxr: failed to generate web session token: {err}");
                return ExitCode::from(2);
            }
        };
        let link = editxr_web::session::format_browser_link(port, &token);
        println!("{}", link.as_str());
        let _ = std::io::stdout().flush();
    }
    if let Err(e) = editxr_app::run_interactive_with_config_and_trust_and_web(
        session,
        document,
        opts,
        config,
        trust,
        editxr_app::write_grant_allowed(trust, allow_agent_writes),
        !disable_reviewer_proposals,
        Some((listener, web_session)),
    ) {
        eprintln!("editxr: terminal error: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Opens a file and launches the interactive terminal editor when running
/// in a terminal, or reports the buffer metadata when running headless or non-interactive.
///
/// Exit 1 rather than a panic on failure: a file that will not open is an
/// ordinary outcome with a message the user can act on, not a defect.
fn open(
    opts: &OpenOptions,
    trust: WorkspaceTrust,
    allow_agent_writes: bool,
    disable_reviewer_proposals: bool,
    web: bool,
    web_port: Option<u16>,
) -> ExitCode {
    if let Err(reason) = editxr_app::credit_proof::validate_env() {
        eprintln!("editxr: {reason}");
        return ExitCode::from(2);
    }
    if web {
        if let Err(reason) = editxr_app::validate_web_startup_guards_for(
            cfg!(unix),
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            0,
        ) {
            eprintln!("editxr: {reason}");
            return ExitCode::from(2);
        }
    }
    // #422: load user then workspace config (ADR-390-003) and resolve it under
    // the CLI trust tier (ADR-390-004). Problems are reported, never fatal.
    let config = load_open_configuration(opts, trust, &ConfigEnv::from_process());
    for problem in &config.problems {
        eprintln!("editxr: config: {problem}");
    }
    for diagnostic in config.manager.security_diagnostics() {
        eprintln!("editxr: {}: {}", diagnostic.code, diagnostic.message);
    }
    // `open` hands the document out; this type holds none (ADR-003, B6).
    let (session, document) = match Session::open(&opts.path) {
        Ok(opened) => opened,
        Err(e) => {
            eprintln!("editxr: {e}");
            return ExitCode::from(1);
        }
    };

    if web {
        return open_with_web(
            session,
            &document,
            opts,
            config.manager,
            trust,
            allow_agent_writes,
            disable_reviewer_proposals,
            web_port,
        );
    }

    if std::io::stdout().is_terminal() {
        if let Err(e) = editxr_app::run_interactive_with_config_and_trust_and_reviewer_policy(
            session,
            &document,
            opts,
            config.manager,
            trust,
            editxr_app::write_grant_allowed(trust, allow_agent_writes),
            !disable_reviewer_proposals,
        ) {
            eprintln!("editxr: terminal error: {e}");
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }

    // The document `open` handed out. This path prints statistics and exits
    // without entering the editor, so it is the only reader and nothing has
    // advanced past what `load` read.
    let rope = document.rope();
    println!("{}", session.path().display());
    println!("  bytes          {}", rope.len_bytes());
    let mut counter = editxr_app::TextStatsCounter::default();
    rope.for_each_line(|line| counter.feed(line));
    let text_stats = counter.finish();
    println!("  lines          {}", text_stats.lines);
    println!("  words          {}", text_stats.words);
    println!(
        "  encoding       UTF-8, BOM {}",
        if rope.encoding().has_bom() {
            "present"
        } else {
            "absent"
        }
    );
    println!("  line endings   {}", rope.line_endings().dominant());
    println!("  revision       {}", document.revision());
    println!("  saved revision {}", document.saved_revision());
    println!("  workspace trust selected {}", trust.as_str());
    println!("  config files   {}", config.sources.len());
    println!("  theme          {:?}", config.manager.active().theme);
    println!(
        "  state          {}",
        if document.is_clean() {
            "clean"
        } else {
            "modified"
        }
    );
    ExitCode::SUCCESS
}

fn print_usage() {
    println!("usage: editxr [--version] [--help]");
    println!("       editxr                  # new untitled document");
    println!("       editxr open <file> [--readonly] [--trust] [--allow-agent-writes]");
    println!("             [--disable-reviewer-proposals] [--web] [--web-port N]");
    println!("             [--line N] [--workspace DIR]");
    println!("       editxr migrate-config --from-version M.m <input> <new-output>");
    println!("       editxr integrations copilot mcp [--policy FILE] [--workspace DIR] FILE");
    println!("       editxr integrations copilot spawn [-- ARGS...]  # Unix only");
    println!("       editxr integrations claude spawn [-- ARGS...]   # Unix only");
    println!(
        "       editxr integrations claude headless [--task-id ID] [--timeout-secs N] [-- ARGS...]"
    );
    println!("       editxr integrations claude mcp [--workspace DIR] <file>");
    println!("       editxr mcp --attach [--socket PATH] [--role reviewer|proposer|editor]");
    println!("       editxr integrations copilot install-template <kind> --output-dir <directory>");
    println!(
        "       kinds: spec-reviewer, security-reviewer, test-designer, architecture-adversary"
    );
    println!(
        "       editxr image-key status      # is an image API key configured (never prints it)"
    );
    println!(
        "       editxr image-key set         # store the key from a hidden prompt, never argv"
    );
    #[cfg(unix)]
    println!("       editxr integrations codex spawn [-- ARGS...]");
    println!();
    println!("`open` starts the interactive editor on <file>.");
    println!("Ctrl+R toggles the raw/rendered view; Ctrl+T toggles the line-number gutter.");
    println!(
        "Linked crates: {}, {}, {}, {}, {}, editxr-document",
        editxr_core::CRATE_NAME,
        editxr_terminal::CRATE_NAME,
        editxr_ipc::CRATE_NAME,
        editxr_fs::CRATE_NAME,
        editxr_diagram::CRATE_NAME,
    );
    // Exercise the core loop shape once so the binary proves the wiring.
    let mut queue = CommandQueue::default();
    let mut state = EditorState::default();
    let _ = queue.push(AppCommand::Shutdown(
        editxr_core::command::ShutdownReason::UserRequest,
    ));
    while let Some(command) = queue.pop() {
        let _effects = reduce(&mut state, command);
    }
}
