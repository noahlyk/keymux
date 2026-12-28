// The same pedantic opt-outs as the library, see src/lib.rs
#![allow(
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::doc_markdown,
    clippy::float_cmp,
    clippy::format_push_string,
    clippy::implicit_hasher,
    clippy::items_after_statements,
    clippy::many_single_char_names,
    clippy::map_unwrap_or,
    clippy::match_same_arms,
    clippy::missing_errors_doc,
    clippy::missing_fields_in_debug,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::needless_pass_by_value,
    clippy::redundant_closure_for_method_calls,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::uninlined_format_args,
    clippy::unused_self
)]

use anyhow::Result;
use clap::{CommandFactory, Parser};

mod adaptive_stats;
mod cli;
mod gamemode;

mod debug;
mod init;
pub mod keycode;
mod list;
mod toggle;

pub use keymux::{get_actual_user_uid, get_user_home_dir};

use cli::Cli;
use keymux::daemon::Daemon;

fn main() -> Result<()> {
    // Handle dynamic shell completions manually (clap_complete's dynamic feature doesn't support subcommands)
    if let Ok(shell_name) = std::env::var("COMPLETE") {
        handle_dynamic_completion(&shell_name);
        std::process::exit(0);
    }

    let cli = Cli::parse();

    if cli.version {
        print_version();
        return Ok(());
    }

    match &cli.command {
        Some(cli::Commands::Daemon { config, user }) => {
            tracing_subscriber::fmt()
                .with_target(false)
                .with_thread_ids(false)
                .with_file(false)
                .init();

            keymux::realtime::protect_process();
            keymux::realtime::lock_memory();
            let mut daemon = Daemon::new(config.clone(), user.clone())?;
            daemon.run()?;
        }
        Some(cli::Commands::WaitDaemon { timeout, then }) => {
            let limit = (*timeout > 0).then(|| std::time::Duration::from_secs(*timeout));
            if !keymux::ipc::wait_for_daemon(limit) {
                std::process::exit(1);
            }
            if !then.is_empty() {
                use std::os::unix::process::CommandExt;
                // Only returns if the exec failed
                let err = std::process::Command::new(std::env::current_exe()?)
                    .args(then)
                    .exec();
                anyhow::bail!("could not start `keymux {}`: {err}", then.join(" "));
            }
        }
        Some(cli::Commands::NiriDaemon) => {
            announce("niri-daemon");
            keymux::niri::run_niri_daemon()?;
        }
        #[cfg(feature = "overlay")]
        Some(cli::Commands::Overlay { dump, demo, always }) => {
            // Only the overlay that follows the daemon: a dump or a demo is a second,
            // short-lived one and must not take over its version file
            if !*dump && !*demo {
                announce("overlay");
            }
            if let Err(e) = keymux::overlay::run(*dump, *demo, *always) {
                if e.downcast_ref::<keymux::overlay::CannotDraw>().is_some() {
                    eprintln!("Error: {e:#}");
                    std::process::exit(keymux::overlay::EXIT_CANNOT_DRAW);
                }
                return Err(e);
            }
        }
        #[cfg(not(feature = "overlay"))]
        Some(cli::Commands::Overlay { .. }) => {
            anyhow::bail!("this keymux was built without the overlay feature");
        }
        Some(cli::Commands::HyprlandDaemon) => {
            announce("hyprland-daemon");
            keymux::hyprland::run_hyprland_daemon()?;
        }
        Some(cli::Commands::SwayDaemon) => {
            announce("sway-daemon");
            keymux::hyprland::run_sway_daemon()?;
        }
        Some(cli::Commands::I3Daemon) => {
            announce("i3-daemon");
            keymux::x11::run_i3_daemon()?;
        }
        Some(cli::Commands::BspwmDaemon) => {
            announce("bspwm-daemon");
            keymux::x11::run_bspwm_daemon()?;
        }
        Some(cli::Commands::Init { full, force }) => {
            init::run_init(*full, *force)?;
        }
        Some(cli::Commands::List) => {
            list::run_list()?;
        }
        Some(cli::Commands::Toggle { patterns, multi }) => {
            if !*multi && patterns.is_empty() {
                // Run interactive toggle menu
                toggle::run_toggle(false, None)?;
            } else if !*multi && !patterns.is_empty() {
                // Handle toggle patterns directly
                let config_path = keymux::config::Config::default_path()?;
                let mut config = keymux::config::Config::load_or_hint(&config_path)?;
                let keyboards = keymux::keyboard_id::find_all_keyboards();
                let items: Vec<_> = keyboards
                    .into_iter()
                    .map(|(id, kb)| (id, kb.name))
                    .collect();
                toggle::handle_toggle_patterns(
                    &mut config,
                    &config_path,
                    patterns.clone(),
                    &items,
                )?;
            } else {
                toggle::run_toggle(*multi, None)?;
            }
        }
        Some(cli::Commands::Enable { patterns, multi }) => {
            if !*multi && patterns.is_empty() {
                if let Some(sub) = Cli::command()
                    .get_subcommands()
                    .find(|c| c.get_name() == "enable")
                {
                    sub.clone().print_help().unwrap();
                }
                std::process::exit(0);
            }
            toggle::run_toggle(*multi, Some((true, patterns.clone())))?;
        }
        Some(cli::Commands::Disable { patterns, multi }) => {
            if !*multi && patterns.is_empty() {
                if let Some(sub) = Cli::command()
                    .get_subcommands()
                    .find(|c| c.get_name() == "disable")
                {
                    sub.clone().print_help().unwrap();
                }
                std::process::exit(0);
            }
            toggle::run_toggle(*multi, Some((false, patterns.clone())))?;
        }
        Some(cli::Commands::Gamemode { action }) => {
            gamemode::handle_gamemode_action(action);
        }
        Some(cli::Commands::Latency) => {
            match keymux::ipc::send_request(&keymux::ipc::IpcRequest::Latency) {
                Ok(keymux::ipc::IpcResponse::Text(text)) => print!("{text}"),
                Ok(other) => anyhow::bail!("unexpected answer: {other:?}"),
                Err(e) => anyhow::bail!("the daemon did not answer ({e}); is keymux running?"),
            }
        }
        Some(cli::Commands::Board { action }) => {
            run_board(action.as_ref())?;
        }
        Some(cli::Commands::Reload) => {
            run_reload()?;
        }
        Some(cli::Commands::Steno { action }) => {
            let config_path = keymux::config::Config::default_path()?;
            let config_dir = config_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            match action {
                cli::StenoAction::Setup => keymux::steno::setup::run_setup(config_dir)?,
                cli::StenoAction::Theory { theory } => {
                    keymux::steno::setup::run_theory(config_dir, theory.as_deref())?;
                }
                cli::StenoAction::Layout => {
                    keymux::steno::commands::layout(&config_path, config_dir)?;
                }
                // `keys` and `lookup` are one command; with no query, both open the
                // interactive lookup
                cli::StenoAction::Keys {
                    text: query,
                    show_keys,
                    fast,
                }
                | cli::StenoAction::Lookup {
                    query,
                    show_keys,
                    fast,
                } => {
                    let query = (!query.is_empty()).then(|| query.join(" "));
                    keymux::steno::commands::lookup(
                        &config_path,
                        config_dir,
                        query.as_deref(),
                        keymux::steno::commands::LookupOptions {
                            show_keys: *show_keys,
                            fast: *fast,
                            stroke_mode: false,
                        },
                    )?;
                }
                cli::StenoAction::Stroke { stroke } => {
                    keymux::steno::commands::lookup(
                        &config_path,
                        config_dir,
                        stroke.as_deref(),
                        keymux::steno::commands::LookupOptions {
                            stroke_mode: true,
                            ..Default::default()
                        },
                    )?;
                }
                cli::StenoAction::Read { strokes } => {
                    let text = (!strokes.is_empty()).then(|| strokes.join(" "));
                    keymux::steno::commands::read(&config_path, config_dir, text.as_deref())?;
                }
                cli::StenoAction::Add { stroke, text } => {
                    keymux::steno::commands::add(&config_path, config_dir, stroke, text)?;
                }
                cli::StenoAction::Validate {
                    files,
                    strict,
                    json,
                } => {
                    let code = match keymux::steno::validate_cli::command(
                        &config_path,
                        config_dir,
                        session_home().as_deref(),
                        files,
                        *strict,
                        *json,
                    ) {
                        Ok(code) => code,
                        Err(e) => {
                            eprintln!("keymux steno validate: {e:#}");
                            2
                        }
                    };
                    std::process::exit(code);
                }
                cli::StenoAction::Tape { follow, lines } => {
                    let (uid, _) = keymux::get_actual_user_uid();
                    let home = keymux::get_user_home_dir(uid)?;
                    keymux::steno::commands::tail_tape(&home, *lines, *follow)?;
                }
            }
        }
        Some(cli::Commands::Validate { config, strict }) => {
            keymux::config::validate_config(config.as_deref(), *strict)?;
        }
        Some(cli::Commands::Debug) => {
            debug::run_debug(None)?;
        }
        Some(cli::Commands::AdaptiveStats { config }) => {
            adaptive_stats::show_adaptive_stats(config.as_deref())?;
        }
        Some(cli::Commands::ClearStats) => {
            adaptive_stats::clear_adaptive_stats()?;
        }
        Some(cli::Commands::Completion { shell }) => {
            cli::generate_completions(*shell);
        }
        None => {
            cli::print_help();
        }
    }

    Ok(())
}

/// `keymux --version`: the version on the first line, exactly as clap printed it (packaging
/// compares that line), then a line for each running keymux process that is another build.
fn print_version() {
    println!("keymux {}", keymux::running::VERSION);
    for line in keymux::running::stale_report() {
        println!("{line}");
    }
}

/// A long-running helper records which build it is, for `keymux --version`. Not being able
/// to is no reason not to run.
fn announce(role: &str) {
    if let Err(e) = keymux::running::announce(role) {
        eprintln!(
            "keymux: could not write {}: {e}",
            keymux::running::version_file(role).display()
        );
    }
}

fn run_reload() -> Result<()> {
    use colored::Colorize;

    println!();
    println!(
        "{}",
        "═══════════════════════════════════════".bright_cyan()
    );
    println!("  {}", "Reload Configuration".bright_cyan().bold());
    println!(
        "{}",
        "═══════════════════════════════════════".bright_cyan()
    );
    println!();

    print!("  {} Sending reload request... ", "→".bright_blue());

    match keymux::ipc::send_request(&keymux::ipc::IpcRequest::Reload) {
        Ok(keymux::ipc::IpcResponse::Ok) => {
            println!("{}", "✓".bright_green().bold());
            println!();
            println!(
                "  {} {}",
                "✓".bright_green().bold(),
                "Configuration reloaded successfully!".green()
            );
            println!();
        }
        Ok(keymux::ipc::IpcResponse::Error(msg)) => {
            println!("{}", "✗".bright_red().bold());
            println!();
            println!("  {} {}", "✗".bright_red().bold(), msg.red());
            println!();
            anyhow::bail!("Config reload failed");
        }
        Ok(response) => {
            println!("{}", "✗".bright_red().bold());
            println!();
            println!(
                "  {} Unexpected response: {:?}",
                "✗".bright_red().bold(),
                response
            );
            println!();
            anyhow::bail!("Unexpected response from daemon");
        }
        Err(e) => {
            println!("{}", "✗".bright_red().bold());
            println!();
            println!(
                "  {} {}",
                "✗".bright_red().bold(),
                format!("Failed to connect to daemon: {}", e).red()
            );
            println!();
            println!(
                "  {} {}",
                "Tip:".bright_yellow().bold(),
                "Make sure the daemon is running (usually via systemd)".dimmed()
            );
            println!();
            anyhow::bail!("Failed to reload configuration");
        }
    }

    Ok(())
}

fn handle_dynamic_completion(shell_name: &str) {
    use keymux::keyboard_id::find_all_keyboards;

    // Check if this is a completion request (has _CLAP_COMPLETE_INDEX) or registration
    let is_completion = std::env::var("_CLAP_COMPLETE_INDEX").is_ok();

    // Get the binary path
    let bin_path = std::env::args_os()
        .next()
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let bin_name = bin_path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "keymux".to_string());

    if !is_completion {
        // Output registration script based on shell
        match shell_name {
            "bash" => {
                println!(
                    r#"_keymux_completion() {{
    local IFS=$'\013'
    local _CLAP_COMPLETE_INDEX=${{COMP_CWORD}}
    local _CLAP_COMPLETE_COMP_TYPE=${{COMP_TYPE:-${{COMP_TYPE:-9}}}}
    local _CLAP_COMPLETE_SPACE=true
    COMPREPLY= $( $COMPLETE_IFS="$IFS" _CLAP_COMPLETE_INDEX="$_CLAP_COMPLETE_INDEX" COMPLETE="bash" "{bin}" "${{COMP_WORDS[@]}}" 2>/dev/null )
    if [[ $? != 0 ]]; then
        unset COMPREPLY
    fi
}}
complete -o bashdefault -o default -F _keymux_completion {bin_name}
unset COMPLETE
"#,
                    bin = bin_path.display(),
                    bin_name = bin_name
                );
            }
            "zsh" => {
                println!(
                    r#"#compdef {bin_name}
_keymux() {{
    local -a completions
    local _CLAP_COMPLETE_INDEX=$(expr $CURRENT - 1)
    local line
    while IFS= read -r line; do
        completions+=("$line")
    done < <(COMPLETE=zsh _CLAP_COMPLETE_INDEX="$_CLAP_COMPLETE_INDEX" {bin} ${{words[@]}} 2>/dev/null)
    _describe 'values' completions || compadd "$@"
}}
unset COMPLETE
compdef _keymux {bin_name}
"#,
                    bin = bin_path.display(),
                    bin_name = bin_name
                );
            }
            "fish" => {
                println!(
                    r"function _keymux_completion
    set -l completions (COMPLETE=fish {bin} ${{argv}} 2>/dev/null)
    for comp in $completions
        echo $comp
    end
end
complete -c {bin_name} -f -a '(_keymux_completion)'
set -e COMPLETE
",
                    bin = bin_path.display(),
                    bin_name = bin_name
                );
            }
            _ => {
                eprintln!("Unsupported shell: {}", shell_name);
                std::process::exit(1);
            }
        }
        return;
    }

    // Handle actual completion request
    // skip(1) removes the binary name from args (argv[0])
    // But when called via shell function, binary name may also be in args (from ${words[@]})
    let mut args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| s != "--")
        .collect();

    // If first arg matches binary name, skip it too
    let bin_name_check = std::env::args_os()
        .next()
        .map(|p| {
            std::path::PathBuf::from(p)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default();

    if let Some(first) = args.first() {
        if first == &bin_name_check || first == "keymux" {
            args.remove(0);
        }
    }

    let mut completions: Vec<String> = Vec::new();

    fn escape_for_zsh(value: &str) -> String {
        value.replace(':', "\\:")
    }

    match args.len() {
        0 => {
            // Get subcommands dynamically from clap
            completions = cli::get_subcommands()
                .iter()
                .map(|(cmd, desc)| format!("{}:{}", escape_for_zsh(cmd), escape_for_zsh(desc)))
                .collect();
        }
        1 => {
            // One arg provided - could be subcommand name or argument to subcommand
            let first_arg = args.first().cloned().unwrap_or_default();

            // Check if it's a subcommand that takes keyboard arguments
            match first_arg.as_str() {
                "toggle" | "enable" | "disable" => {
                    completions.push("*:all keyboards".to_string());
                    for (id, kb) in find_all_keyboards() {
                        let id_str = id.to_string();
                        let short_id = id_str.split('@').next().unwrap_or(&id_str).to_string();
                        let clean_id = short_id;
                        completions.push(format!(
                            "{}:{}",
                            escape_for_zsh(&clean_id),
                            escape_for_zsh(&kb.name)
                        ));
                    }
                }
                "gamemode" => {
                    completions = vec![
                        "window:Temporary override for the focused window".to_string(),
                        "global:System-wide game mode override".to_string(),
                    ];
                }
                _ => {
                    // Get subcommands dynamically from clap
                    let subcommands = cli::get_subcommands();
                    if first_arg.is_empty() {
                        completions = subcommands
                            .iter()
                            .map(|(cmd, desc)| {
                                format!("{}:{}", escape_for_zsh(cmd), escape_for_zsh(desc))
                            })
                            .collect();
                    } else {
                        completions = subcommands
                            .iter()
                            .filter(|(cmd, _)| cmd.starts_with(&first_arg))
                            .map(|(cmd, desc)| {
                                format!("{}:{}", escape_for_zsh(cmd), escape_for_zsh(desc))
                            })
                            .collect();
                    }
                }
            }
        }
        _ => {
            if let Some(first_arg) = args.first() {
                match first_arg.as_str() {
                    "toggle" | "enable" | "disable" => {
                        completions.push("*:all keyboards".to_string());
                        for (id, kb) in find_all_keyboards() {
                            let id_str = id.to_string();
                            let short_id = id_str.split('@').next().unwrap_or(&id_str).to_string();
                            let clean_id = short_id;
                            completions.push(format!(
                                "{}:{}",
                                escape_for_zsh(&clean_id),
                                escape_for_zsh(&kb.name)
                            ));
                        }
                    }
                    "gamemode" => {
                        completions = vec![
                            "window:Temporary override for the focused window".to_string(),
                            "global:System-wide game mode override".to_string(),
                        ];
                    }
                    _ => {}
                }
            }
        }
    }

    // Only filter when completing keyboard patterns (args.len() > 1)
    let current_input = args.last().cloned().unwrap_or_default();
    if args.len() > 1
        && !current_input.is_empty()
        && !current_input.starts_with('-')
        && !completions.is_empty()
    {
        completions.retain(|c| c.to_lowercase().contains(&current_input.to_lowercase()));
    }

    let ifs = std::env::var("COMPLETE_IFS").unwrap_or_else(|_| "\n".to_string());
    println!("{}", completions.join(&ifs));
}

/// The session user's home directory, for the `~/` in a layer's `dictionaries`.
fn session_home() -> Option<std::path::PathBuf> {
    let (uid, _) = keymux::get_actual_user_uid();
    keymux::get_user_home_dir(uid).ok()
}

/// `keymux board`: ask the daemon, or make a block from a dump.
fn run_board(action: Option<&cli::BoardAction>) -> anyhow::Result<()> {
    use keymux::ipc::{BoardRequest, IpcRequest, IpcResponse};
    let request = match action {
        None | Some(cli::BoardAction::Status) => BoardRequest::Status,
        Some(cli::BoardAction::Sync { .. }) => BoardRequest::SyncNow,
        Some(cli::BoardAction::Forget { serial }) => BoardRequest::Forget(serial.clone()),
        Some(cli::BoardAction::Block { dump }) => {
            let text = std::fs::read_to_string(dump)
                .map_err(|e| anyhow::anyhow!("{}: {e}", dump.display()))?;
            let config_path = keymux::config::Config::default_path()?;
            let config = keymux::config::Config::load_or_hint(&config_path)?;
            let block = keymux::lykboard::block::from_dump(&text, &config)
                .map_err(|e| anyhow::anyhow!("{}: {e}", dump.display()))?;
            let indented: Vec<String> = block
                .lines()
                .map(|line| format!("    {line}").trim_end().to_string())
                .collect();
            println!("    lykboard: {},", indented.join("\n").trim_start());
            return Ok(());
        }
    };
    match keymux::ipc::send_request(&IpcRequest::Board(request)) {
        Ok(IpcResponse::Text(text)) => print!("{text}"),
        Ok(IpcResponse::Error(e)) => anyhow::bail!("{e}"),
        Ok(other) => anyhow::bail!("unexpected answer: {other:?}"),
        Err(e) => {
            anyhow::bail!("the daemon did not answer ({e}); is keymux running (and new enough)?")
        }
    }
    Ok(())
}
