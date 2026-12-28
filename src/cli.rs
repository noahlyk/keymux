use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;

/// Shell completion generator
pub fn generate_completions(shell: Shell) {
    use clap::builder::styling::{AnsiColor, Styles};

    use clap_complete::generate;
    use std::io;

    let styles = Styles::styled()
        .header(AnsiColor::Yellow.on_default().bold())
        .usage(AnsiColor::Yellow.on_default().bold())
        .literal(AnsiColor::Cyan.on_default().bold())
        .placeholder(AnsiColor::Cyan.on_default())
        .error(AnsiColor::Red.on_default().bold())
        .valid(AnsiColor::Green.on_default().bold())
        .invalid(AnsiColor::Red.on_default().bold());

    let mut cmd = get_clap_command().styles(styles);
    let bin_name = cmd.get_name().to_string();
    generate(shell, &mut cmd, bin_name, &mut io::stdout());
}

/// Get the clap Command with styles applied for colorized help
fn get_clap_command() -> clap::Command {
    use clap::builder::styling::{AnsiColor, Styles};

    let styles = Styles::styled()
        .header(AnsiColor::Yellow.on_default().bold())
        .usage(AnsiColor::Yellow.on_default().bold())
        .literal(AnsiColor::Cyan.on_default().bold())
        .placeholder(AnsiColor::Cyan.on_default())
        .error(AnsiColor::Red.on_default().bold())
        .valid(AnsiColor::Green.on_default().bold())
        .invalid(AnsiColor::Red.on_default().bold());

    Cli::command().styles(styles)
}

/// Get visible subcommands with their descriptions for completions
pub fn get_subcommands() -> Vec<(String, String)> {
    let hidden = ["daemon", "niri-daemon", "completion"];
    let cmd = Cli::command();
    cmd.get_subcommands()
        .filter(|sub| !hidden.contains(&sub.get_name()))
        .map(|sub| {
            let name = sub.get_name().to_string();
            let about = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
            (name, about)
        })
        .collect()
}

#[derive(Subcommand)]
pub enum GamemodeAction {
    /// Temporary, per-app override for the currently focused window (or a
    /// given app_id). Resets to automatic detection when the daemon
    /// restarts.
    Window {
        #[command(subcommand)]
        action: WindowGamemodeAction,
    },
    /// System-wide override that ignores every per-window rule/override.
    /// Resets to `auto` when the daemon restarts.
    Global {
        #[command(subcommand)]
        action: GlobalGamemodeAction,
    },
}

#[derive(Subcommand)]
pub enum WindowGamemodeAction {
    /// Force game mode ON for this window (or the given app_id)
    On {
        /// app_id to target instead of the currently focused window
        app_id: Option<String>,
    },
    /// Force game mode OFF for this window (or the given app_id)
    Off {
        /// app_id to target instead of the currently focused window
        app_id: Option<String>,
    },
    /// Flip the currently-effective state into an explicit override
    Toggle {
        /// app_id to target instead of the currently focused window
        app_id: Option<String>,
    },
    /// Clear the override for this window (or app_id) - back to automatic
    /// detection
    Auto {
        /// app_id to target instead of the currently focused window
        app_id: Option<String>,
    },
    /// List all active per-app_id overrides
    List,
}

#[derive(Subcommand)]
pub enum GlobalGamemodeAction {
    /// Force game mode ON everywhere, ignoring per-window rules/overrides
    AlwaysOn,
    /// Force game mode OFF everywhere, ignoring per-window rules/overrides
    AlwaysOff,
    /// Default: defer to per-window overrides / automatic detection
    Auto,
    /// Show the current global override state
    Status,
}

#[derive(Parser)]
#[command(name = "keymux")]
#[command(about = "QMK-inspired keyboard middleware for Linux", long_about = None)]
#[command(disable_version_flag = true)]
pub struct Cli {
    /// Print version, and which running keymux processes are another build
    // Not clap's own flag: that one can only print the version and exit (see `main`).
    #[arg(short = 'V', long)]
    pub version: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Run the keyboard middleware daemon
    #[command(hide = true)]
    Daemon {
        /// Path to config file (default: ~/.config/keymux/config.ron)
        #[arg(short, long)]
        config: Option<std::path::PathBuf>,

        /// User to run as (for root execution, uses that user's config)
        #[arg(short, long)]
        user: Option<String>,
    },

    /// Wait until the keymux daemon answers, then optionally run another keymux command in
    /// this process: `keymux wait-daemon -- niri-daemon`. What the OpenRC and runit helper
    /// services run (systemd runs it as ExecStartPre), so a helper never starts without a daemon.
    #[command(hide = true)]
    WaitDaemon {
        /// Give up after this many seconds and exit 1 (0 waits forever)
        #[arg(long, default_value_t = 0)]
        timeout: u64,

        /// The keymux command to replace this process with once the daemon answers
        #[arg(last = true)]
        then: Vec<String>,
    },

    /// Run the niri window watcher daemon
    #[command(hide = true)]
    NiriDaemon,

    /// Show the steno keyboard and tape on screen while a steno layer is on
    Overlay {
        /// Print what the daemon sends instead of drawing it
        #[arg(long)]
        dump: bool,

        /// Draw made-up strokes without the daemon, to check how it looks
        #[arg(long, conflicts_with = "dump")]
        demo: bool,

        /// Show the overlay all the time, not only while a steno layer is on
        #[arg(long, conflicts_with = "dump")]
        always: bool,
    },

    /// Run the hyprland window watcher daemon
    #[command(hide = true)]
    HyprlandDaemon,

    /// Run the sway window watcher daemon
    #[command(hide = true)]
    SwayDaemon,

    /// Run the i3 window watcher daemon
    #[command(hide = true)]
    I3Daemon,

    /// Run the bspwm window watcher daemon
    #[command(hide = true)]
    BspwmDaemon,

    /// Create a starter config file if one doesn't already exist
    Init {
        /// Use the full-featured example config instead of the minimal starter
        #[arg(long)]
        full: bool,

        /// Overwrite an existing config file
        #[arg(long)]
        force: bool,
    },

    /// List all detected keyboards
    List,

    /// Toggle keyboard enable/disable state (opens selection menu)
    Toggle {
        /// Keyboard patterns to toggle (ID, name, or "*" for all)
        patterns: Vec<String>,

        /// Open multi-select menu to choose keyboards
        #[arg(long, short)]
        multi: bool,
    },

    /// Enable specific keyboards
    Enable {
        /// Keyboard patterns to enable (ID, name, or "*" for all)
        patterns: Vec<String>,

        /// Open multi-select menu to choose keyboards
        #[arg(long, short)]
        multi: bool,
    },

    /// Disable specific keyboards
    Disable {
        /// Keyboard patterns to disable (ID, name, or "*" for all)
        patterns: Vec<String>,

        /// Open multi-select menu to choose keyboards
        #[arg(long, short)]
        multi: bool,
    },

    /// Control game mode settings
    Gamemode {
        #[command(subcommand)]
        action: GamemodeAction,
    },

    /// Show how long the daemon takes for a key: from the kernel's stamp on the key to the
    /// moment what it became was sent
    Latency,

    /// The lykboard: is it connected and backed off, are its settings and dictionary in step
    /// with this config (no action: the status)
    Board {
        #[command(subcommand)]
        action: Option<BoardAction>,
    },

    /// Reload configuration from disk
    Reload,

    /// Stenography: install dictionaries, look up strokes, and check steno setup
    Steno {
        #[command(subcommand)]
        action: StenoAction,
    },

    /// Validate configuration file for errors
    Validate {
        /// Path to config file (default: ~/.config/keymux/config.ron)
        #[arg(short = 'f', long = "file", aliases = ["config", "c"])]
        config: Option<std::path::PathBuf>,
        /// Treat dictionary warnings as failures
        #[arg(long)]
        strict: bool,
    },

    /// Show debugging information
    Debug,

    /// Show adaptive timing statistics
    AdaptiveStats {
        /// Path to config file (default: ~/.config/keymux/config.ron)
        #[arg(short = 'f', long = "file", aliases = ["config", "c"])]
        config: Option<std::path::PathBuf>,
    },

    /// Clear all adaptive timing statistics
    ClearStats,

    /// Generate shell completions (hidden - for package scripts only)
    #[command(name = "completion", hide = true)]
    Completion {
        /// Shell to generate completions for
        shell: clap_complete::Shell,
    },
}

#[derive(clap::Subcommand, Debug, Clone)]
pub enum StenoAction {
    /// Install the standard dictionary (same as `theory plover`) and show how to turn steno on
    Setup,
    /// Install and switch the steno theory: `plover` or `lapwing`. The first time downloads it
    /// into ~/.config/keymux/steno/<theory>/. The other theory's folder is renamed
    /// disabled_<theory>, never deleted. Running keymux picks the change up on its own.
    Theory {
        /// `plover` or `lapwing`. Leave out to show what is installed.
        theory: Option<String>,
    },
    /// Show the built-in QWERTY layout: each steno key, the key that presses it, and its sound
    Layout,
    /// The same lookup as `lookup` (they share one code path and print identical results): the
    /// strokes that type a word or phrase, and the physical keys that press them with
    /// `--show-keys`, e.g. `keymux steno keys "candy"`. With no text, opens the interactive
    /// lookup: type, and the answer follows.
    Keys {
        /// The text to type, split on spaces (or a stroke in capitals, to see what it types)
        text: Vec<String>,
        /// Also show the physical keys that press each stroke
        #[arg(long)]
        show_keys: bool,
        /// Show only the fastest outline for each word, not every outline
        #[arg(long)]
        fast: bool,
    },
    /// Look a word, phrase, or stroke up, whichever it is: `keymux steno lookup cat` lists every
    /// stroke that types it, best first, then longer words that start with it; `keymux steno
    /// lookup "tell me how"` does each word of a phrase, or one outline for the words a phrase entry writes together; and `keymux steno lookup KAT/-D` (all
    /// caps, valid notation) finds what that stroke types instead. A word with no entry is
    /// composed from entries or fingerspelled, and marked (quotes, or a note). A symbol or key
    /// command is found by its name or the character (`"em dash"`, `escape`, `—`). It resolves
    /// against the steno layer you run: its dictionaries, plugin, extra keys and join key.
    /// With no query, opens the interactive lookup: type, and the answer follows live.
    Lookup {
        /// The word, phrase, or stroke to look up
        query: Vec<String>,
        /// Also show the physical keys that press each stroke
        #[arg(long)]
        show_keys: bool,
        /// Show only the fastest outline for each word, not every outline
        #[arg(long)]
        fast: bool,
    },
    /// Show what a stroke types, e.g. `KAT` or `KPA/TKAOEU`, and the entries nearest to it.
    /// With no stroke, opens the interactive lookup in stroke mode: type strokes, and what they
    /// type follows.
    Stroke {
        /// Stroke in steno notation; use `/` between strokes of one word
        stroke: Option<String>,
    },
    /// Show the text a written stroke stream types, e.g. `read "KPA THE KAT, TPHOU"`: spaces
    /// separate strokes, `/` joins an outline's, punctuation written against a stroke stays.
    /// With no strokes, reads standard input.
    Read {
        /// The strokes, as written
        strokes: Vec<String>,
    },
    /// Add a translation to your own dictionary (00-user.json), replacing any existing one.
    /// Needs both the stroke and the text (it writes a file, so there is no interactive form)
    Add {
        /// Stroke in steno notation, e.g. `KAT` or `KPA/TKAOEU`
        stroke: String,
        /// The text the stroke types
        text: String,
    },
    /// Check the dictionaries without running them: files that do not parse, outlines the layout
    /// rejects, unbalanced braces, metas that look like commands but are none (with a suggestion),
    /// metas with arguments they cannot use, shadowed or unreachable entries. With no FILE, reads
    /// what the config's steno layers load. Exits 1 on errors (and on warnings with `--strict`).
    Validate {
        /// Dictionary files or folders to check instead of the config's steno layers
        files: Vec<std::path::PathBuf>,
        /// Treat warnings as failures
        #[arg(long)]
        strict: bool,
        /// Print the findings as JSON for scripts
        #[arg(long)]
        json: bool,
    },
    /// Show the steno tape: what each stroke typed, and strokes that matched nothing as `?`
    Tape {
        /// Keep printing new strokes as they arrive
        #[arg(short, long)]
        follow: bool,
        /// How many recent lines to show first
        #[arg(short = 'n', long, default_value_t = 30)]
        lines: usize,
    },
}

pub fn print_help() {
    use colored::Colorize;

    println!("{}", "Keyboard Middleware".bright_cyan().bold());
    println!("{}", "QMK-inspired keyboard remapping for Linux".dimmed());
    println!();
    println!("{}", "USAGE:".bright_yellow().bold());
    println!("  {} {}", "keymux".bright_white(), "[COMMAND]".dimmed());
    println!();
    println!("{}", "COMMANDS:".bright_yellow().bold());
    println!(
        "  {}  {}",
        "daemon".bright_green().bold(),
        "Run the keyboard middleware daemon".dimmed()
    );
    println!(
        "  {}    {}",
        "list".bright_green().bold(),
        "List all detected keyboards".dimmed()
    );
    println!(
        "  {}  {}",
        "toggle".bright_green().bold(),
        "Toggle keyboard enable/disable state".dimmed()
    );
    println!(
        "  {}  {}",
        "enable".bright_green().bold(),
        "Enable specific keyboards".dimmed()
    );
    println!(
        "  {}  {}",
        "disable".bright_green().bold(),
        "Disable specific keyboards".dimmed()
    );
    println!(
        "  {}  {}",
        "reload".bright_green().bold(),
        "Reload configuration from disk".dimmed()
    );
    println!(
        "  {}  {}",
        "validate".bright_green().bold(),
        "Validate configuration file".dimmed()
    );
    println!(
        "  {}    {}",
        "help".bright_green().bold(),
        "Print this message".dimmed()
    );
    println!();
    println!("{}", "OPTIONS:".bright_yellow().bold());
    println!(
        "  {}  {}",
        "-h, --help".bright_white(),
        "Print help".dimmed()
    );
    println!(
        "  {}  {}",
        "-V, --version".bright_white(),
        "Print version".dimmed()
    );
    println!();
    println!("{}", "EXAMPLES:".bright_yellow().bold());
    println!(
        "  {}  {}",
        "keymux daemon".bright_white(),
        "Start the daemon".dimmed()
    );
    println!(
        "  {}    {}",
        "keymux list".bright_white(),
        "Show all detected keyboards".dimmed()
    );
    println!(
        "  {}  {}",
        "keymux toggle --multi".bright_white(),
        "Select keyboards via menu".dimmed()
    );
    println!(
        "  {}  {}",
        "keymux enable 6912".bright_white(),
        "Enable keyboard by ID".dimmed()
    );
    println!(
        "  {}  {}",
        "keymux enable \"Keychron\"".bright_white(),
        "Enable keyboards by name".dimmed()
    );
    println!(
        "  {}  {}",
        "keymux disable 6912".bright_white(),
        "Disable keyboard by ID".dimmed()
    );
    println!(
        "  {}  {}",
        "keymux enable \"*\"".bright_white(),
        "Enable all keyboards".dimmed()
    );
    println!();
}

/// `keymux board` actions.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum BoardAction {
    /// Each board: connected, caps agreed, settings and dictionary in sync, last sync
    Status,
    /// Sync every connected board now (settings and dictionary)
    Sync {
        /// Now, not at the next check (the only way there is; kept for clarity)
        #[arg(long)]
        now: bool,
    },
    /// Grab a board again as any keyboard (until it answers keymux's hello again)
    Forget {
        /// Its USB serial, as `keymux board` shows it
        serial: String,
    },
    /// Print a `lykboard:` block for config.ron made from the board's own settings dump
    /// (`lykboard-calib config dump FILE`): calibration left out, and the timings keymux
    /// already has taken out so they follow keymux
    Block {
        /// The dump
        dump: std::path::PathBuf,
    },
}
