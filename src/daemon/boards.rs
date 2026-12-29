//! The daemon's lykboards: one session thread per board connected (see [`crate::lykboard`]),
//! and the back-off the keyboard sync asks about.
//!
//! A board is served for the first active user with a config (lowest uid), as Plover HID
//! machines are. Its keyboard is left alone (never grabbed) while its serial is backed off (it
//! answered a hello, now or ever, by any active user's state) or while its first hello is still
//! out; a device that does not answer is then grabbed as any keyboard.

use crate::config::Config;
use crate::event_processor::control;
use crate::event_processor::machine::StrokeTyper;
use crate::lykboard::divergence::{classify, Divergence, Typed};
use crate::lykboard::find::BoardNode;
use crate::lykboard::session::{Control, DictSource, Hooks, Inputs, Play, Session, Setup, Status};
use crate::lykboard::state::{self, State};
use crate::lykboard::tools::{self, RunAs};
use crate::lykboard::{self as board, link::Hidraw, wire, ToolJobs};
use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// What a session tells the daemon.
pub enum BoardEvent {
    /// The board answered a hello: release its keyboard
    BackedOff { usb_device: PathBuf, serial: String },
    /// The device did not answer: it may be grabbed
    NotABoard { usb_device: PathBuf },
    /// A session's thread ended (unplugged)
    Ended { node: PathBuf, run: u64 },
    /// Fn+top-left on a board left game mode, or went back into it
    GameLeft(bool),
}

/// Who a board is served for.
pub struct Owner {
    pub uid: u32,
    pub config: Config,
    pub config_path: PathBuf,
}

impl Owner {
    /// The user the tools run as and files are given to: the owner of `config.ron`, at home
    /// in their own home (never the daemon's `$HOME`, which is root's).
    #[must_use]
    pub fn run_as(&self) -> RunAs {
        let home = crate::lykboard::owner::home_of(self.uid, &self.config_path);
        RunAs::of_config(&self.config_path, &home)
    }
}

struct Run {
    id: u64,
    uid: u32,
    usb_device: PathBuf,
    control: mpsc::Sender<Control>,
    status: Arc<Mutex<Status>>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Every board being served.
#[derive(Default)]
pub struct Boards {
    runs: HashMap<PathBuf, Run>,
    /// Serials that answered a hello once, from the active users' state and the sessions
    backed_off: HashSet<String>,
    /// USB devices whose first hello is still out
    probing: HashSet<PathBuf>,
    /// USB devices that answered this time
    answered: HashSet<PathBuf>,
    /// The game in front (its app_id), if any
    game: Option<String>,
    /// The last game that was in front, for a key press heard just after it lost focus
    last_game: String,
    /// Games whose game mode the owner left with Fn+top-left, until their window closes
    left: HashSet<String>,
}

impl Boards {
    /// Read the backed-off serials of the users whose homes are `homes`.
    pub fn load_backed_off(&mut self, homes: &[PathBuf]) {
        for home in homes {
            self.backed_off
                .extend(State::load(&state::dir_for(home)).backed_off());
        }
    }

    /// Whether the keyboard of the USB device `usb_device` (serial `serial`) is left alone.
    #[must_use]
    pub fn leaves_alone(&self, usb_device: &Path, serial: &str) -> bool {
        self.backed_off.contains(serial)
            || self.probing.contains(usb_device)
            || self.answered.contains(usb_device)
    }

    /// Whether any board is known at all (so the keyboard sync need not look in sysfs).
    #[must_use]
    pub fn any(&self) -> bool {
        !self.backed_off.is_empty() || !self.probing.is_empty() || !self.answered.is_empty()
    }

    /// Serve exactly the boards `found`, for `owner`. Sessions of boards gone, or of another
    /// user, are stopped.
    pub fn sync(
        &mut self,
        found: &[BoardNode],
        owner: Option<&Owner>,
        events: &Sender<BoardEvent>,
        run_id: impl Fn() -> u64,
    ) {
        let stale: Vec<PathBuf> = self
            .runs
            .iter()
            .filter(|(node, run)| {
                !found.iter().any(|f| &f.node == *node) || owner.is_none_or(|o| o.uid != run.uid)
            })
            .map(|(node, _)| node.clone())
            .collect();
        for node in stale {
            self.stop(&node);
        }
        self.probing
            .retain(|usb| found.iter().any(|f| &f.usb_device == usb));
        self.answered
            .retain(|usb| found.iter().any(|f| &f.usb_device == usb));
        let Some(owner) = owner else {
            return;
        };
        for board_node in found {
            if self.runs.contains_key(&board_node.node) {
                continue;
            }
            let port = match Hidraw::open(&board_node.node) {
                Ok(port) => port,
                Err(e) => {
                    warn!(
                        "lykboard {}: cannot open it: {e}",
                        board_node.node.display()
                    );
                    continue;
                }
            };
            if !self.backed_off.contains(&board_node.serial) {
                self.probing.insert(board_node.usb_device.clone());
            }
            let user = owner.run_as();
            let home = user.home.clone();
            let (control, controlled) = mpsc::channel();
            let status = Arc::new(Mutex::new(Status::default()));
            let id = run_id();
            let setup = Setup {
                serial: board_node.serial.clone(),
                node: board_node.node.clone(),
                state_dir: state::dir_for(&home),
                keymux_version: crate::running::VERSION.to_string(),
                owner: user.clone(),
            };
            let tools_dir = tools_dir(&owner.config, &home);
            let levels_user = user.clone();
            let jobs = ToolJobs::find(user, tools_dir.as_deref(), &board_node.serial);
            let hooks = DaemonHooks {
                levels_user,
                events: events.clone(),
                usb_device: board_node.usb_device.clone(),
                config: owner.config.clone(),
                config_path: owner.config_path.clone(),
                uid: owner.uid,
                typer: None,
                typer_failed: false,
                echo: wire::Echo::default(),
                answered: false,
                mirror: None,
                steno_retry: None,
                mirror_off: false,
                live: Arc::default(),
                previews: Arc::default(),
                shadow: None,
                previewing: false,
                grab: None,
                host_event: false,
                status: Arc::clone(&status),
            };
            let session = Session::new(
                port,
                setup,
                Box::new(hooks),
                Box::new(jobs),
                controlled,
                Arc::clone(&status),
            );
            let _ = control.send(Control::Inputs(Box::new(inputs_for(owner, &home))));
            if self.play() != Play::Off {
                let _ = control.send(Control::GameMode(self.play()));
            }
            let node = board_node.node.clone();
            let ended = events.clone();
            info!(
                "lykboard {} (serial {:?}): saying hello for user {}",
                node.display(),
                board_node.serial,
                owner.uid
            );
            let thread = thread::Builder::new()
                .name("lykboard".into())
                .spawn(move || {
                    session.run();
                    let _ = ended.send(BoardEvent::Ended { node, run: id });
                })
                .ok();
            self.runs.insert(
                board_node.node.clone(),
                Run {
                    id,
                    uid: owner.uid,
                    usb_device: board_node.usb_device.clone(),
                    control,
                    status,
                    thread,
                },
            );
        }
    }

    /// The config of `owner` changed: what its boards sync now.
    pub fn config_changed(&mut self, owner: &Owner) {
        let user = owner.run_as();
        let home = user.home.clone();
        for run in self.runs.values().filter(|run| run.uid == owner.uid) {
            let mut inputs = inputs_for(owner, &home);
            let serial = crate::lock(&run.status).serial.clone();
            inputs.jobs = Some(Box::new(ToolJobs::find(
                user.clone(),
                tools_dir(&owner.config, &home).as_deref(),
                &serial,
            )));
            let _ = run.control.send(Control::Inputs(Box::new(inputs)));
        }
    }

    /// The note `keymux debug` shows for the board with `serial`: its firmware as the live
    /// session heard it (empty before the first hello of this run).
    #[must_use]
    pub fn note(&self, serial: &str) -> crate::ipc::BoardNote {
        let status = self
            .runs
            .values()
            .map(|run| crate::lock(&run.status).clone())
            .find(|status| status.serial == serial)
            .unwrap_or_default();
        crate::ipc::BoardNote {
            serial: serial.to_string(),
            board_fw: status.board_fw,
            brain_fw: status.brain_fw,
        }
    }

    /// The game in front changed (`None`: none): every board goes to its gaming profile, or
    /// back.
    pub fn set_game(&mut self, game: Option<String>) {
        if let Some(game) = &game {
            self.last_game.clone_from(game);
        }
        self.game = game;
        self.tell_play();
    }

    /// Niri closed a window; these are the ones left. A game that is gone is forgotten.
    pub fn windows_open(&mut self, open: &[String]) {
        self.left
            .retain(|game| game.is_empty() || open.contains(game));
        self.tell_play();
    }

    /// A `keymux gamemode` override was given: it counts from now on.
    pub fn forget_left(&mut self) {
        self.left.clear();
        self.tell_play();
    }

    pub(crate) fn play(&self) -> Play {
        match &self.game {
            None => Play::Off,
            Some(game) if self.left.contains(game) => Play::Left,
            Some(_) => Play::On,
        }
    }

    /// Sessions ignore what they already have.
    fn tell_play(&self) {
        for run in self.runs.values() {
            let _ = run.control.send(Control::GameMode(self.play()));
        }
    }

    /// A session told the daemon something. Whether the keyboards need a resync.
    pub fn event(&mut self, event: BoardEvent) -> bool {
        match event {
            BoardEvent::BackedOff { usb_device, serial } => {
                self.probing.remove(&usb_device);
                self.answered.insert(usb_device);
                self.backed_off.insert(serial);
                true
            }
            BoardEvent::NotABoard { usb_device } => self.probing.remove(&usb_device),
            BoardEvent::GameLeft(left) => {
                if left {
                    self.left.insert(self.last_game.clone());
                } else {
                    self.left.remove(&self.last_game);
                }
                self.tell_play();
                false
            }
            BoardEvent::Ended { node, run } => {
                if self.runs.get(&node).is_some_and(|r| r.id == run) {
                    if let Some(mut ended) = self.runs.remove(&node) {
                        self.answered.remove(&ended.usb_device);
                        if let Some(thread) = ended.thread.take() {
                            let _ = thread.join();
                        }
                    }
                }
                false
            }
        }
    }

    fn stop(&mut self, node: &Path) {
        if let Some(mut run) = self.runs.remove(node) {
            let _ = run.control.send(Control::Shutdown);
            if let Some(thread) = run.thread.take() {
                if thread.join().is_err() {
                    warn!("lykboard thread panicked: {}", node.display());
                }
            }
            self.answered.remove(&run.usb_device);
            info!("Stopped lykboard session {}", node.display());
        }
    }

    pub fn stop_all(&mut self) {
        let nodes: Vec<PathBuf> = self.runs.keys().cloned().collect();
        for node in nodes {
            self.stop(&node);
        }
    }

    /// `keymux board sync --now`.
    pub fn sync_now(&self) -> usize {
        for run in self.runs.values() {
            let _ = run.control.send(Control::SyncNow);
        }
        self.runs.len()
    }

    /// `keymux board forget SERIAL`: the board is grabbed again as any keyboard (until it
    /// answers a hello again, which a connected one does at once). Whether it was known.
    pub fn forget(&mut self, serial: &str, homes: &[PathBuf]) -> bool {
        let mut known = self.backed_off.remove(serial);
        for home in homes {
            let dir = state::dir_for(home);
            let mut state = State::load(&dir);
            if let Some(board) = state.boards.get_mut(serial) {
                board.backed_off = false;
                known = true;
                let _ = state.save(&dir, &RunAs::owner_of(home));
            }
        }
        known
    }

    /// What `keymux board` prints.
    #[must_use]
    pub fn report(&self, homes: &[PathBuf]) -> String {
        let mut out = String::new();
        let mut shown = HashSet::new();
        let mut runs: Vec<&Run> = self.runs.values().collect();
        runs.sort_by_key(|run| crate::lock(&run.status).node.clone());
        for run in runs {
            let status = crate::lock(&run.status).clone();
            shown.insert(status.serial.clone());
            out.push_str(&render(&status));
        }
        for home in homes {
            for (serial, board) in State::load(&state::dir_for(home)).boards {
                if shown.insert(serial.clone()) && board.backed_off {
                    out.push_str(&format!(
                        "lykboard {serial:?}: not connected; backed off (answered hello {}); `keymux board forget {serial}` undoes it\n",
                        when(board.last_hello)
                    ));
                }
            }
        }
        if out.is_empty() {
            out.push_str("No lykboard connected or known.\n");
        }
        out
    }
}

/// The block's `keymux.tools` folder.
fn tools_dir(config: &Config, home: &Path) -> Option<PathBuf> {
    config
        .lykboard
        .as_ref()
        .and_then(|block| block.options.tools.as_deref())
        .map(|raw| tools::expand_home(raw, home))
}

fn when(unix: u64) -> String {
    if unix == 0 {
        "never".to_string()
    } else {
        let ago = state::now_unix().saturating_sub(unix);
        match ago {
            0..=119 => format!("{ago} s ago"),
            120..=7199 => format!("{} min ago", ago / 60),
            _ => format!("{} h ago", ago / 3600),
        }
    }
}

/// One board's status as text.
#[must_use]
pub fn render(status: &Status) -> String {
    let mut out = format!(
        "lykboard {:?} ({}): {}\n",
        status.serial,
        status.node,
        if status.connected {
            "connected, keyboard backed off"
        } else {
            "not answering (backed off)"
        }
    );
    out.push_str(&format!(
        "  firmware: board {}, brain {}\n",
        if status.board_fw.is_empty() {
            "?"
        } else {
            &status.board_fw
        },
        if status.brain_fw.is_empty() {
            "-"
        } else {
            &status.brain_fw
        }
    ));
    if !status.game.is_empty() {
        out.push_str(&format!("  game mode: {}\n", status.game));
    }
    out.push_str(&format!(
        "  caps agreed: {}\n",
        wire::caps::describe(status.agreed)
    ));
    out.push_str(&format!(
        "  settings: {} (last synced {})\n",
        if status.settings.is_empty() {
            "-"
        } else {
            &status.settings
        },
        when(status.settings_synced)
    ));
    out.push_str(&format!(
        "  dictionary: {} (last synced {})\n",
        if status.dictionary.is_empty() {
            "-"
        } else {
            &status.dictionary
        },
        when(status.dict_synced)
    ));
    if let Some(base) = status.base {
        out.push_str(&format!(
            "  dictionary base: version {}, crc {:08x}, {} bytes; overlay seq {}, {} entries\n",
            base.version, base.crc, base.length, status.overlay_seq, status.overlay_entries
        ));
    }
    if status.connected {
        out.push_str(if status.keys_mirror {
            "  steno keys: live on the overlay (the board's Plover HID mirror)\n"
        } else {
            "  steno keys: shown when each stroke is done\n"
        });
    }
    if status.preview_checked > 0 {
        out.push_str(&format!(
            "  preview: {} of {} board strokes typed something else than keymux would have\n",
            status.preview_disagreed, status.preview_checked
        ));
    }
    if !status.preview_why.is_empty() {
        let why: Vec<String> = status
            .preview_why
            .iter()
            .map(|(why, count)| format!("{} {count}", why.name()))
            .collect();
        out.push_str(&format!("  why: {}\n", why.join(", ")));
    }
    if status.strokes_handed_off > 0 {
        out.push_str(&format!(
            "  strokes typed by keymux while the board could not: {}\n",
            status.strokes_handed_off
        ));
    }
    out
}

/// What a board syncs for `owner`: the settings text, the dictionaries.
fn inputs_for(owner: &Owner, home: &Path) -> Inputs {
    let config = &owner.config;
    let block = config.lykboard.as_ref();
    let settings = block
        .filter(|block| block.options.settings)
        .map(|block| block.board_text(config));
    let dict = if block.is_none_or(|block| block.options.dictionary) {
        dict_source(config, &owner.config_path, home)
    } else {
        None
    };
    Inputs {
        settings,
        dict,
        jobs: None,
    }
}

/// The steno layer's dictionaries (the one Plover HID strokes go to), and a live copy of them.
fn dict_source(
    config: &Config,
    config_path: &Path,
    home: &Path,
) -> Option<(DictSource, mpsc::Receiver<Arc<crate::steno::plugin::Chain>>)> {
    let (_, _, steno) = config.plover_hid_layer()?;
    let Some(pack_layout) = board::pack_layout(&steno.extra_keys) else {
        warn!(
            "lykboard: the steno layer's extra keys {:?} are neither Plover's nor lyk's: the board's dictionary is not synced",
            steno.extra_keys
        );
        return None;
    };
    let layout =
        crate::steno::layout::Layout::plover_with_joins(&steno.extra_keys, &steno.join_keys)
            .ok()?;
    let config_dir = config_path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let roots: Vec<PathBuf> = if steno.dictionaries.is_empty() {
        crate::steno::setup::default_dictionaries(&config_dir)
    } else {
        steno
            .dictionaries
            .iter()
            .map(|raw| crate::steno::engine::resolve_dictionary_path(raw, &config_dir, Some(home)))
            .collect()
    };
    let cache_dir = crate::steno::setup::cache_dir(&config_dir);
    let trust = crate::steno::run_control::Trust::of_config(config, &config_dir);
    let feed =
        crate::steno::live::subscribe_trusting(roots.clone(), cache_dir, layout.clone(), trust);
    Some((
        DictSource {
            roots,
            layout,
            pack_layout,
            options: (
                steno.spaces_after,
                steno.start_attached,
                steno.start_capitalized,
            ),
        },
        feed,
    ))
}

/// What a session asks of the daemon.
struct DaemonHooks {
    /// Who the PC's volume and microphone are read as (PipeWire is the user's), for the knob meters
    levels_user: board::tools::RunAs,
    events: Sender<BoardEvent>,
    usb_device: PathBuf,
    config: Config,
    config_path: PathBuf,
    uid: u32,
    typer: Option<StrokeTyper>,
    typer_failed: bool,
    /// Pieces of a stroke's echo until the last one is in
    echo: wire::Echo,
    /// The board answered a hello: its Plover HID interface may be read
    answered: bool,
    /// keymux's reader of the board's Plover HID interface: its keys live on the overlay
    mirror: Option<BoardMirror>,
    /// When to try to start that reader again (it failed, or the node was not there yet)
    steno_retry: Option<Instant>,
    /// The reader is not keymux's to start: the daemon's own Plover HID machines read the
    /// board (`plover_hid.lykboard`), or there is no steno layer
    mirror_off: bool,
    /// The keys held on the board now, as the reader last showed them
    live: Arc<board::mirror::Live>,
    /// The preview of the board's chords, while it mirrors them (see `lykboard::mirror`)
    previews: board::mirror::Previews,
    /// The board's strokes followed on keymux's own translator (no typing, a history of its
    /// own), which the preview strikes chords on: what a chord held on the board would type
    shadow: Option<crate::steno::translate::Translator>,
    /// The board mirrors its keys: its chords are to be previewed
    previewing: bool,
    /// The board's keyboard while a window is open, and the modifiers it holds
    grab: Option<(board::grab::Grab, crate::steno::lookup::LookupInput)>,
    /// Since the board's last stroke the PC did something its history or the shadow's does not
    /// follow: a focus change, a click, the board out of steno (typing by hand)
    host_event: bool,
    /// What `keymux board` shows
    status: Arc<Mutex<Status>>,
}

/// The thread that reads a board's Plover HID interface for the overlay
/// (`lykboard::mirror::run`). Dropping it stops the thread.
struct BoardMirror {
    _control: control::Control,
    ready: Arc<AtomicBool>,
    active: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

/// A reader that failed waits this long before it is tried again.
const STENO_RETRY: Duration = Duration::from_secs(30);
/// A board whose Plover HID node is not there yet (still enumerating) is looked at again soon.
const STENO_LOOK_AGAIN: Duration = Duration::from_secs(2);

/// The Plover HID node of the lykboard at `usb_device` (`/sys/devices/.../1-4`), if any.
fn plover_node_of(usb_device: &Path) -> Option<crate::plover_hid::Found> {
    board::find::plover_node_in(
        Path::new("/sys/class/hidraw"),
        Path::new("/dev"),
        usb_device,
    )
}

impl DaemonHooks {
    /// The typer of the user's steno layer, made on first use: handed-off strokes are typed
    /// through it, and the board's strokes are shown on the overlay through its layer.
    fn typer(&mut self) -> Option<&mut StrokeTyper> {
        if self.typer.is_none() && !self.typer_failed {
            match StrokeTyper::new(
                &self.config,
                &self.config_path,
                self.uid,
                "lykboard strokes",
            ) {
                Ok(typer) => self.typer = Some(typer),
                Err(e) => {
                    self.typer_failed = true;
                    warn!("lykboard: cannot type or show its strokes: {e:#}");
                }
            }
        }
        self.typer.as_mut()
    }
}

/// Whether keymux reads a board's Plover HID interface for its overlay: only a board that
/// answered keymux's hello, whose Plover HID the daemon's own machines leave alone
/// (`plover_hid.lykboard` off), with a steno layer to show it on.
fn wants_mirror(answered: bool, config: &Config) -> bool {
    let plover = &config.plover_hid;
    answered && !(plover.enabled && plover.lykboard) && config.plover_hid_layer().is_some()
}

/// The board's Plover HID keys onto the steno layer's stroke bits (its lyk keys included).
fn mirror_keys(config: &Config) -> Option<crate::plover_hid::KeyMap> {
    let (_, _, steno) = config.plover_hid_layer()?;
    let layout =
        crate::steno::layout::Layout::plover_with_joins(&steno.extra_keys, &steno.join_keys)
            .ok()?;
    let keys = crate::plover_hid::lykboard_keys(&layout, &config.plover_hid.keys);
    crate::plover_hid::KeyMap::new(&layout, &keys).ok()
}

impl DaemonHooks {
    /// Start reading the board's Plover HID interface for the overlay.
    fn start_mirror(&mut self) {
        let now = Instant::now();
        if self.steno_retry.is_some_and(|at| now < at) {
            return;
        }
        let Some(keys) = mirror_keys(&self.config) else {
            self.mirror_off = true;
            return;
        };
        let Some(found) = plover_node_of(&self.usb_device) else {
            self.steno_retry = Some(now + STENO_LOOK_AGAIN);
            return;
        };
        let Ok((control, controlled)) = control::channel() else {
            self.steno_retry = Some(now + STENO_RETRY);
            return;
        };
        let ready = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicBool::new(false));
        let (thread_ready, thread_active) = (Arc::clone(&ready), Arc::clone(&active));
        let live = Arc::clone(&self.live);
        let previews = Arc::clone(&self.previews);
        let spawned = thread::Builder::new()
            .name("lykboard keys".into())
            .spawn(move || {
                board::mirror::run(
                    &found.node,
                    &keys,
                    crate::steno::overlay::OverlayHub::global(),
                    &controlled,
                    &thread_ready,
                    &thread_active,
                    &live,
                    &previews,
                );
            });
        match spawned {
            Ok(thread) => {
                self.mirror = Some(BoardMirror {
                    _control: control,
                    ready,
                    active,
                    thread,
                });
            }
            Err(e) => {
                warn!("lykboard: cannot start reading its keys: {e}");
                self.steno_retry = Some(now + STENO_RETRY);
            }
        }
    }
}

/// Whether keymux, striking a board's stroke itself (`ours`), would have typed what the board
/// did (`echo`): `None` when the two cannot be compared (a key combination, a command, nothing).
/// Where not, the backspaces and text keymux would have typed.
fn same_as_board(
    ours: Option<crate::steno::translate::StenoOutput>,
    echo: &wire::Echo,
) -> Option<Result<(), (usize, String)>> {
    use crate::steno::translate::StenoOutput;
    if echo.combo {
        return None;
    }
    let (backspaces, text) = match ours? {
        StenoOutput::Type(text) => (0, text),
        StenoOutput::Retype { backspaces, text } => (backspaces, text),
        StenoOutput::Ops(_) => return None,
    };
    let same = backspaces == usize::from(echo.backspaces) && text == echo.text;
    Some(if same {
        Ok(())
    } else {
        Err((backspaces, text))
    })
}

/// The board's stroke `echo` struck on `shadow`, and why the two differ if they do.
/// `host_event`: see [`DaemonHooks::host_event`]. `is_raw`: whether a text is just the stroke's
/// keys.
fn follow_on(
    shadow: &mut crate::steno::translate::Translator,
    echo: &wire::Echo,
    host_event: bool,
    is_raw: impl Fn(&str) -> bool,
) -> Option<Result<(), Divergence>> {
    // The history as it was before the stroke, to tell what it had to do with a difference
    let before = shadow.clone();
    let followed = same_as_board(shadow.stroke(echo.bits), echo)?;
    Some(followed.map_err(|(backspaces, text)| {
        let history =
            host_event || same_as_board(before.fresh().stroke(echo.bits), echo) == Some(Ok(()));
        let ours = Typed {
            backspaces,
            text: &text,
            raw: is_raw(&text),
        };
        let board = Typed {
            backspaces: usize::from(echo.backspaces),
            text: &echo.text,
            raw: is_raw(&echo.text),
        };
        classify(ours, board, history)
    }))
}

/// A shadow made anew (the dictionaries reloaded) goes on from what the one before it had
/// followed: the board's history did not start over.
fn carry_history(
    old: &crate::steno::translate::Translator,
    new: &mut crate::steno::translate::Translator,
) {
    use crate::steno::journal;
    let options = new.options();
    let history = std::mem::take(&mut *journal::lock(&old.history()));
    *journal::lock(&new.history()) = history;
    new.set_options(options);
}

impl DaemonHooks {
    /// (Re)start the preview of the board's chords: a fresh shadow of the steno layer's
    /// translator, with the dictionaries loaded now. Nothing when the overlay's preview is off.
    fn start_preview(&mut self) {
        let made = self
            .typer()
            .and_then(|typer| typer.machine().board_preview());
        let Some((mut shadow, notation)) = made else {
            self.stop_preview();
            return;
        };
        let Some(mut previewer) =
            crate::steno::preview::Previewer::spawn(crate::steno::overlay::OverlayHub::global())
        else {
            return;
        };
        if let Some(old) = &self.shadow {
            carry_history(old, &mut shadow);
        }
        previewer.set_base(&shadow, &notation);
        self.shadow = Some(shadow);
        *crate::lock(&self.previews) = Some(previewer);
    }

    fn stop_preview(&mut self) {
        self.shadow = None;
        // Its thread ends with it
        *crate::lock(&self.previews) = None;
    }

    /// The board's stroke `echo` on the shadow: the next chord previews after it, as on the
    /// board. What keymux would have typed is compared with what the board typed, and a
    /// difference counted (the tape shows the board's).
    fn follow_board(&mut self, echo: &wire::Echo) {
        let Some(shadow) = &mut self.shadow else {
            return;
        };
        if echo.bits == 0 {
            return;
        }
        let host_event = std::mem::take(&mut self.host_event);
        let machine = self.typer.as_mut().map(|typer| &*typer.machine());
        let is_raw =
            |text: &str| machine.is_some_and(|machine| machine.is_raw_stroke(echo.bits, text));
        if let Some(followed) = follow_on(shadow, echo, host_event, is_raw) {
            let mut status = crate::lock(&self.status);
            status.preview_checked += 1;
            if let Err(why) = followed {
                status.preview_disagreed += 1;
                *status.preview_why.entry(why).or_default() += 1;
            }
        }
    }
}

impl DaemonHooks {
    /// While a lookup or add window is open the board's keyboard is grabbed and typed into it.
    fn follow_window(&mut self) {
        let open = self.window_open();
        if open && self.grab.is_none() {
            let layout = self
                .config
                .plover_hid_layer()
                .and_then(|(_, _, steno)| {
                    crate::steno::typing::TypingLayout::parse(&steno.typing_layout)
                })
                .unwrap_or_default();
            self.grab = Some((
                board::grab::Grab::open(&self.usb_device),
                crate::steno::lookup::LookupInput::new(layout),
            ));
        }
        let (Some((grab, input)), Some(typer)) = (&mut self.grab, &mut self.typer) else {
            return;
        };
        let machine = typer.machine();
        let done = grab.poll(open, |key, pressed| {
            machine.window_key_event(input, key, pressed);
        });
        if done {
            self.grab = None;
        }
    }
}

impl Drop for DaemonHooks {
    /// The board is gone: its window goes with it (the overlay must not keep showing it).
    fn drop(&mut self) {
        if let Some(typer) = &mut self.typer {
            typer.machine().close_window();
        }
    }
}

impl Hooks for DaemonHooks {
    fn host_context(&mut self, fenced: bool) {
        self.host_event = true;
        if let Some(shadow) = &mut self.shadow {
            if fenced {
                shadow.start_fresh();
            } else {
                crate::steno::journal::lock(&shadow.history()).distrust();
            }
        }
    }

    fn host_levels(&mut self) -> Option<(wire::HostLevels, u64)> {
        let r = board::levels::Watch::shared(&self.levels_user).current();
        Some((r.levels, r.generation))
    }

    fn mirror_ready(&mut self) -> bool {
        if self.mirror.as_ref().is_some_and(|m| m.thread.is_finished()) {
            // It failed (its log says why) or the node went: tried again later
            self.mirror = None;
            self.steno_retry = Some(Instant::now() + STENO_RETRY);
        }
        if !self.mirror_off && self.mirror.is_none() {
            if wants_mirror(self.answered, &self.config) {
                self.start_mirror();
            } else if self.answered {
                self.mirror_off = true;
            }
        }
        self.mirror
            .as_ref()
            .is_some_and(|m| m.ready.load(Ordering::Acquire))
    }

    fn mirror_agreed(&mut self, on: bool) {
        if let Some(mirror) = &self.mirror {
            mirror.active.store(on, Ordering::Release);
        }
        self.previewing = on;
        if on {
            self.start_preview();
        } else {
            self.stop_preview();
        }
    }

    fn backed_off(&mut self, serial: &str) {
        self.answered = true;
        let _ = self.events.send(BoardEvent::BackedOff {
            usb_device: self.usb_device.clone(),
            serial: serial.to_string(),
        });
        // Ready before the board's first stroke: the dictionaries load now, not under it
        let _ = self.typer();
    }

    fn game_left(&mut self, left: bool) {
        let _ = self.events.send(BoardEvent::GameLeft(left));
    }

    fn not_a_board(&mut self) {
        let _ = self.events.send(BoardEvent::NotABoard {
            usb_device: self.usb_device.clone(),
        });
    }

    fn stroke(&mut self, stroke: wire::Stroke) {
        if let Some(typer) = self.typer() {
            // No keys at all: the board's Esc (no stroke is empty)
            if stroke.bits == 0 {
                typer.machine().escape();
            } else if let Err(e) = typer.strike(stroke.bits) {
                warn!("lykboard: typing a handed-off stroke failed: {e}");
            }
        }
    }

    fn echo(&mut self, piece: wire::Echo) {
        self.echo.bits = piece.bits;
        self.echo.combo = piece.combo;
        self.echo.backspaces = self.echo.backspaces.saturating_add(piece.backspaces);
        self.echo.text.push_str(&piece.text);
        if !piece.more {
            let echo = std::mem::take(&mut self.echo);
            if let Some(typer) = self.typer() {
                typer.machine().show_board_stroke(&echo);
            }
            // The tape line clears the keys shown: the next stroke's, already coming down on the
            // board, show again
            let mirroring = self
                .mirror
                .as_ref()
                .is_some_and(|m| m.active.load(Ordering::Acquire));
            self.follow_board(&echo);
            if let Some(chord) = self.live.held().filter(|_| mirroring) {
                let hub = crate::steno::overlay::OverlayHub::global();
                hub.set_keys(chord.chord, chord.held);
                // Previewed again after this stroke, as the board will read it
                board::mirror::ask(&self.previews, hub, chord.chord);
            }
        }
    }

    fn steno_shown(&mut self, on: bool) {
        // Out of steno the board types by hand, which its brain records and the shadow cannot
        self.host_event |= !on;
        if let Some(typer) = self.typer() {
            typer.machine().show_layer(on);
            // Leaving steno closes a window, as leaving keymux's steno layer does: it must not
            // go on taking the board's keys while the overlay no longer shows it
            if !on {
                typer.machine().close_window();
            }
        }
        self.follow_window();
    }

    fn command(&mut self, text: &str) {
        if let Some(typer) = self.typer() {
            typer.machine().board_command(text);
        }
        // Grabbed at once: what is typed next goes into the window
        self.follow_window();
    }

    fn window_open(&mut self) -> bool {
        self.typer
            .as_mut()
            .is_some_and(|typer| typer.machine().window_open())
    }

    fn tick(&mut self) {
        self.follow_window();
        let held = self.live.held().map_or(0, |chord| chord.chord);
        let Some(typer) = &mut self.typer else {
            return;
        };
        // `{:tape:peek}` held on the board (its keys are mirrored)
        typer.machine().board_peek(held);
        let _ = typer.tick();
        // The dictionaries (re)loaded since the shadow was made: preview with them. Or it was
        // not made yet when the board agreed (no typer then)
        let stale = self
            .shadow
            .as_ref()
            .is_some_and(|shadow| typer.machine().board_preview_stale(shadow));
        if stale || (self.previewing && self.shadow.is_none()) {
            self.start_preview();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_is_left_alone_while_its_hello_is_out_and_once_it_answered() {
        let mut boards = Boards::default();
        let usb = PathBuf::from("/sys/devices/usb3/3-4");
        assert!(!boards.any());
        assert!(!boards.leaves_alone(&usb, "0.9.1"));
        boards.probing.insert(usb.clone());
        assert!(boards.leaves_alone(&usb, "0.9.1"));
        // No answer: grabbed as any keyboard
        assert!(boards.event(BoardEvent::NotABoard {
            usb_device: usb.clone()
        }));
        assert!(!boards.leaves_alone(&usb, "0.9.1"));
        // An answer: backed off by serial, on any port, for good
        assert!(boards.event(BoardEvent::BackedOff {
            usb_device: usb,
            serial: "0.9.1".into()
        }));
        assert!(boards.leaves_alone(Path::new("/sys/devices/usb1/1-1"), "0.9.1"));
        assert!(!boards.leaves_alone(Path::new("/sys/devices/usb1/1-1"), "other"));
    }

    #[test]
    fn a_game_left_on_the_board_stays_left_until_its_window_closes() {
        let mut boards = Boards::default();
        let game = || Some("steam_app_1".to_string());
        assert_eq!(boards.play(), Play::Off);
        boards.set_game(game());
        assert_eq!(boards.play(), Play::On);
        boards.event(BoardEvent::GameLeft(true));
        assert_eq!(boards.play(), Play::Left);
        boards.set_game(None);
        boards.set_game(Some("steam_app_2".into()));
        assert_eq!(boards.play(), Play::On, "another game");
        boards.set_game(game());
        assert_eq!(boards.play(), Play::Left, "back to the one left");
        boards.windows_open(&["steam_app_1".into(), "kitty".into()]);
        assert_eq!(boards.play(), Play::Left, "another window closed");
        boards.set_game(None);
        boards.windows_open(&["kitty".into()]);
        boards.set_game(game());
        assert_eq!(
            boards.play(),
            Play::On,
            "the game was closed and started again"
        );
        boards.event(BoardEvent::GameLeft(true));
        boards.event(BoardEvent::GameLeft(false));
        assert_eq!(boards.play(), Play::On, "pressed again");
    }

    #[test]
    fn forgetting_a_board_clears_it_in_every_users_state() {
        let dir = crate::test_dir::TestDir::new("keymux-boards-forget");
        let home = dir.to_path_buf();
        let state_dir = home.join(".local/state/keymux/lykboard");
        let mut known = State::default();
        known.boards.insert(
            "0.9.1".into(),
            state::BoardState {
                backed_off: true,
                ..state::BoardState::default()
            },
        );
        known.save(&state_dir, &RunAs::owner_of(&home)).unwrap();
        let mut boards = Boards::default();
        boards.load_backed_off(std::slice::from_ref(&home));
        assert!(boards.leaves_alone(Path::new("/x"), "0.9.1"));
        assert!(boards
            .report(std::slice::from_ref(&home))
            .contains("backed off"));
        assert!(boards.forget("0.9.1", std::slice::from_ref(&home)));
        assert!(!boards.leaves_alone(Path::new("/x"), "0.9.1"));
        assert!(!State::load(&state_dir).boards["0.9.1"].backed_off);
        assert!(!boards.forget("nope", &[home]));
    }

    #[test]
    fn a_status_reads_as_text() {
        let text = render(&Status {
            serial: "0.9.1".into(),
            node: "/dev/hidraw4".into(),
            connected: true,
            agreed: wire::caps::KEYMUX,
            settings: "in sync".into(),
            dictionary: "in sync".into(),
            base: Some(state::Base {
                crc: 0xABCD,
                version: 7,
                length: 9,
            }),
            overlay_seq: 12,
            ..Status::default()
        });
        assert!(text.contains("connected, keyboard backed off"));
        assert!(text.contains("settings: in sync"));
        assert!(text.contains("overlay seq 12"));
        assert!(text.contains("caps agreed: steno-on-board"));
    }

    #[test]
    fn the_tools_and_files_follow_the_config_owners_home_not_the_daemons() {
        // The daemon's $HOME is root's; the owner's home is where their config is
        let dir = crate::test_dir::TestDir::new("keymux-boards-owner");
        let home = dir.join("home/someone");
        let config_dir = home.join(".config/keymux");
        std::fs::create_dir_all(&config_dir).unwrap();
        let bin = home.join("lykboard/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(tools::PACK), "").unwrap();
        std::fs::write(bin.join(tools::CALIB), "").unwrap();
        let config_path = config_dir.join("config.ron");
        let text = "(lykboard: (format_version: 1, keymux: (tools: Some(\"~/lykboard/bin\"))))";
        std::fs::write(&config_path, text).unwrap();
        let owner = Owner {
            uid: 4_000_000_000,
            config: Config::from_text(text).unwrap(),
            config_path: config_path.clone(),
        };
        let user = owner.run_as();
        assert_eq!(user.home, home);
        let dir_found = tools_dir(&owner.config, &user.home);
        assert_eq!(dir_found.as_deref(), Some(bin.as_path()));
        let jobs = ToolJobs::find(user.clone(), dir_found.as_deref(), "0.9.1");
        assert_eq!(jobs.pack, Some(bin.join(tools::PACK)));
        assert_eq!(jobs.calib, Some(bin.join(tools::CALIB)));
        assert!(jobs.scratch.starts_with(&home));
        // The config's owner is who files are given to
        use std::os::unix::fs::MetadataExt;
        assert_eq!(user.uid, std::fs::metadata(&config_path).unwrap().uid());
    }

    #[test]
    fn only_a_board_that_answered_is_read_for_the_overlay_and_not_when_the_daemon_reads_it() {
        let mut config: Config = ron::from_str("()").unwrap();
        // No steno layer: nothing to show the keys on
        assert!(!wants_mirror(true, &config));
        config = ron::from_str(
            r#"(layers: { "steno": (kind: Steno((extra_keys: ['+'], join_keys: ['+']))) })"#,
        )
        .unwrap();
        assert!(wants_mirror(true, &config));
        assert!(mirror_keys(&config).is_some());
        assert!(!wants_mirror(false, &config), "no handshake, no mirror");
        config.plover_hid.enabled = true;
        config.plover_hid.lykboard = true;
        assert!(
            !wants_mirror(true, &config),
            "the daemon's machines read it"
        );
    }

    #[test]
    fn what_keymux_would_have_typed_is_compared_with_what_the_board_typed() {
        use crate::steno::translate::StenoOutput;
        let echo = |backspaces, text: &str| wire::Echo {
            backspaces,
            text: text.into(),
            ..wire::Echo::default()
        };
        let typed = |text: &str| Some(StenoOutput::Type(text.into()));
        let same = |ours, echo| same_as_board(ours, &echo).map(|r| r.is_ok());
        assert_eq!(same(typed(" cat"), echo(0, " cat")), Some(true));
        assert_eq!(same(typed(" cat"), echo(0, " kat")), Some(false));
        let undo = Some(StenoOutput::Retype {
            backspaces: 4,
            text: String::new(),
        });
        assert_eq!(same(undo, echo(4, "")), Some(true));
        assert_eq!(same(None, echo(0, " cat")), None);
        let combo = wire::Echo {
            combo: true,
            ..echo(0, "ctrl+c")
        };
        assert_eq!(same(typed("x"), combo), None);
    }

    const WORDS: &str = r#"{"KAT": "cat", "-S": "{^s}"}"#;

    fn translator() -> crate::steno::translate::Translator {
        let mut dict = crate::steno::dict::Dictionary::default();
        dict.merge_json(WORDS, &crate::steno::layout::Layout::plover())
            .unwrap();
        crate::steno::translate::Translator::new(dict)
    }

    fn bits(stroke: &str) -> u32 {
        crate::steno::layout::Layout::plover()
            .parse_stroke(stroke)
            .unwrap()
    }

    fn board_typed(stroke: &str, backspaces: u16, text: &str) -> wire::Echo {
        wire::Echo {
            bits: bits(stroke),
            backspaces,
            text: text.into(),
            ..wire::Echo::default()
        }
    }

    fn hooks() -> DaemonHooks {
        DaemonHooks {
            levels_user: RunAs::owner_of(Path::new("/")),
            events: crossbeam_channel::unbounded().0,
            usb_device: PathBuf::new(),
            config: ron::from_str("()").unwrap(),
            config_path: PathBuf::new(),
            uid: 0,
            typer: None,
            typer_failed: true,
            echo: wire::Echo::default(),
            answered: false,
            mirror: None,
            steno_retry: None,
            mirror_off: false,
            live: Arc::default(),
            previews: Arc::default(),
            shadow: Some(translator()),
            previewing: false,
            grab: None,
            host_event: false,
            status: Arc::default(),
        }
    }

    fn why(hooks: &DaemonHooks) -> Vec<(Divergence, u64)> {
        let status = crate::lock(&hooks.status);
        status.preview_why.iter().map(|(k, v)| (*k, *v)).collect()
    }

    #[test]
    fn a_disagreement_is_counted_by_cause() {
        let mut hooks = hooks();
        hooks.follow_board(&board_typed("KAT", 0, "cat"));
        hooks.follow_board(&board_typed("KAT", 0, " Cat"));
        assert_eq!(why(&hooks), [(Divergence::Case, 1)]);
        // The board forgot what was before, keymux did not hear of it: nothing typed yet, a
        // shadow agrees
        hooks.follow_board(&board_typed("KAT", 0, "cat"));
        assert_eq!(
            why(&hooks),
            [(Divergence::History, 1), (Divergence::Case, 1)]
        );
        let status = crate::lock(&hooks.status).clone();
        assert_eq!(status.preview_disagreed, 2);
        assert!(render(&status).contains("  why: history 1, case 1\n"));
    }

    #[test]
    fn what_the_board_was_told_of_the_pc_is_done_on_the_shadow() {
        let mut hooks = hooks();
        hooks.follow_board(&board_typed("KAT", 0, "cat"));
        // The focus moved: the board's next word starts afresh, and so does the shadow's
        hooks.host_context(true);
        hooks.follow_board(&board_typed("KAT", 0, "cat"));
        assert_eq!(why(&hooks), []);
        // What differs right after the PC did something goes with that, once
        hooks.host_context(false);
        hooks.follow_board(&board_typed("KAT", 0, " dog"));
        hooks.follow_board(&board_typed("KAT", 0, " dog"));
        assert_eq!(
            why(&hooks),
            [(Divergence::History, 1), (Divergence::Other, 1)]
        );
    }

    #[test]
    fn a_shadow_made_anew_goes_on_from_the_old_ones_history() {
        let mut old = translator();
        old.stroke(bits("KAT"));
        let mut new = translator();
        carry_history(&old, &mut new);
        assert_eq!(
            same_as_board(new.stroke(bits("KAT")), &board_typed("KAT", 0, " cat")),
            Some(Ok(()))
        );
    }
}
