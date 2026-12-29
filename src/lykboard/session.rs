//! One connected lykboard, on a thread of its own: the handshake, the back-off, the settings
//! sync and the dictionary sync, in that order on every connect (`docs/board-sync.md`).
//!
//! The thread owns the board's vendor interface ([`Link`]) and runs one loop: it answers
//! nothing and waits on nothing for long, so the heartbeat goes out every half second and a
//! stroke the board hands over is typed as it comes, also while one of the board's tools runs
//! (a settings apply, a full dictionary push). Each step:
//!
//! - **Hello** (`0x80`) until one is answered; then the board is backed off for good (the
//!   daemon releases its keyboard). A heartbeat (`0x62`) unanswered for 3 s is a lapse: the
//!   jobs stop, a hello goes out every 2 s, and the sync runs again when one is answered.
//! - **Settings**: the `lykboard` block's text (shared fields filled in) against the pair
//!   `{fingerprint, block hash}` of the last apply. Only a difference runs
//!   `lykboard-calib config apply --save`; a change made on the board is dumped to the state
//!   folder first.
//! - **Dictionary**: board-origin overlay entries are pulled into `00-user.json`, then what
//!   the overlay should hold is written to it, or a full push runs in the background when the
//!   base is unknown or the difference too big.

use super::block;
use super::dictsync::{self, Want};
use super::divergence::Divergence;
use super::link::{Link, LinkError, Port};
use super::state::{
    self, Base, BoardState, DictState, OverlayEntry, SettingsPair, Snapshot, State,
};
use super::tools::{Outcome, RunAs};
use super::userdict;
use super::wire::{self, caps, status, Hello, Item, Op, Origin, Report};
use crate::steno::dict::Dictionary;
use crate::steno::layout::Layout;
use crate::steno::plugin::Chain;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// The session's clock: how often each thing happens.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// How often the heartbeat goes out
    pub beat: Duration,
    /// A heartbeat unanswered this long is a lapse
    pub lapse: Duration,
    /// How often a hello goes out while the board is not answering
    pub hello: Duration,
    /// How long a first hello waits before the daemon is told the device is not a lykboard
    pub probe: Duration,
    /// How often the overlay is looked at for edits made on the board
    pub status: Duration,
    /// A failed tool run is tried again after this
    pub retry: Duration,
    /// How often the board is asked again what it can do: the brain comes up after the board
    /// and can reset on its own
    pub caps: Duration,
    /// The same while steno is not on the board
    pub caps_waiting: Duration,
    /// The PC's levels go to the board again this often when none changed (the board drops a
    /// level after 3 s)
    pub levels: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            beat: Duration::from_millis(500),
            lapse: Duration::from_secs(3),
            hello: Duration::from_secs(2),
            probe: Duration::from_millis(1500),
            status: Duration::from_secs(10),
            retry: Duration::from_secs(60),
            caps: Duration::from_secs(5),
            caps_waiting: Duration::from_secs(1),
            levels: Duration::from_secs(1),
        }
    }
}

/// How long an entry pulled into `00-user.json` stands in for the files read again with it.
const PULLED_KEPT: Duration = Duration::from_secs(10);

/// A tool run in the background.
pub trait Job: Send {
    /// `Some` once it has ended.
    fn poll(&mut self) -> Option<Outcome>;
    /// Stop it (the board went away).
    fn kill(&mut self);
}

/// The board's tools, as the session uses them.
pub trait Jobs: Send {
    /// Whether `lykboard-calib` and `steno-dict-pack` are there.
    fn have(&self) -> (bool, bool);
    /// `lykboard-calib config apply FILE --save` of `text`.
    fn apply_settings(&mut self, text: &str) -> std::io::Result<Box<dyn Job>>;
    /// `lykboard-calib config dump FILE`.
    fn dump_settings(&mut self, to: &Path) -> std::io::Result<Box<dyn Job>>;
    /// `steno-dict-pack` of `source` with `version` into the file it returns.
    fn pack(
        &mut self,
        source: &DictSource,
        version: u32,
    ) -> std::io::Result<(Box<dyn Job>, PathBuf)>;
    /// `lykboard-calib dict push FILE --version N`.
    fn push(&mut self, image: &Path, version: u32) -> std::io::Result<Box<dyn Job>>;
}

/// What the session does for keymux beyond the board.
pub trait Hooks: Send {
    /// The board answered its first hello: the daemon backs off its keyboard.
    fn backed_off(&mut self, serial: &str);
    /// The device did not answer a hello: the daemon may grab it as any keyboard.
    fn not_a_board(&mut self);
    /// The board was just told that the text before the caret is gone (`fenced`, a focus
    /// change) or may not be what was typed (a mouse click): what follows its strokes does the
    /// same.
    fn host_context(&mut self, _fenced: bool) {}
    /// A stroke the board handed over during a full push: translate and type it.
    fn stroke(&mut self, stroke: wire::Stroke);
    /// Time passed: a typer's timed work (a plugin's late reading).
    fn tick(&mut self) {}
    /// An engine command the board's text made (`{:run:NAME}`).
    fn command(&mut self, _text: &str) {}
    /// Fn+top-left on the board left game mode (`true`) or went back into it (`false`).
    fn game_left(&mut self, _left: bool) {}
    /// What a stroke typed on the board: for the overlay only, nothing is typed from it.
    fn echo(&mut self, _echo: wire::Echo) {}
    /// The board is in its steno profile (`true`) or left it, for the overlay.
    fn steno_shown(&mut self, _on: bool) {}
    /// keymux reads the board's Plover HID interface now, for the overlay: the hello asks for
    /// `KEYS_MIRROR` only while this holds. Asked every round (only once the board answered a
    /// hello): keep it cheap.
    fn mirror_ready(&mut self) -> bool {
        false
    }
    /// The board agreed (`true`) or stopped agreeing (or the handshake was lost) to mirror its
    /// steno keys: the overlay shows them only while it is on.
    fn mirror_agreed(&mut self, _on: bool) {}
    /// A lookup or add window keymux opened is up: the board hands it its strokes. Asked every
    /// round once the board agreed to `STROKE_CAPTURE`: keep it cheap.
    fn window_open(&mut self) -> bool {
        false
    }
    /// The PC's volume, microphone and display brightness for the board's knob meters, and a
    /// number that changes with them (`levels::Watch`); `None`: keymux reads none. Asked every
    /// round once the board agreed to `HOST_LEVELS`: keep it cheap.
    fn host_levels(&mut self) -> Option<(wire::HostLevels, u64)> {
        None
    }
}

/// Where the steno dictionaries are, as the user's steno layer reads them.
#[derive(Clone, Debug)]
pub struct DictSource {
    pub roots: Vec<PathBuf>,
    pub layout: Layout,
    /// `steno-dict-pack --layout`: `lyk` or `plover`
    pub pack_layout: &'static str,
    /// The layer's `spaces_after`, `start_attached`, `start_capitalized`
    pub options: (bool, bool, bool),
}

/// What the session takes from the user's config.
#[derive(Default)]
pub struct Inputs {
    /// The board's settings text (the `lykboard` block, shared fields filled in), or why it
    /// cannot be made; `None` when there is no block or settings sync is off
    pub settings: Option<Result<String, String>>,
    /// The dictionaries, and the live copy of them; `None` when there is no steno layer or
    /// dictionary sync is off
    pub dict: Option<(DictSource, Receiver<Arc<Chain>>)>,
    /// The board's tools, when where they are changed
    pub jobs: Option<Box<dyn Jobs>>,
}

/// What the daemon tells a session.
pub enum Control {
    /// The config changed: what to sync now
    Inputs(Box<Inputs>),
    /// `keymux board sync --now`
    SyncNow,
    /// Game mode: the board's "gaming" profile while [`Play::On`], or only its game mode flag
    /// while it is in steno or raw
    GameMode(Play),
    Shutdown,
}

/// What the board is to do about the focused window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Play {
    /// No game in front
    #[default]
    Off,
    /// A game is in front
    On,
    /// A game is in front, and the owner left game mode with the board's Fn+top-left: it
    /// stays out until that game's window closes or Fn+top-left is pressed again
    Left,
}

/// A board's state as `keymux board` shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Status {
    pub serial: String,
    pub node: String,
    pub connected: bool,
    pub board_fw: String,
    pub brain_fw: String,
    pub agreed: u32,
    pub settings: String,
    pub settings_synced: u64,
    pub dictionary: String,
    pub base: Option<Base>,
    pub overlay_seq: u32,
    pub overlay_entries: usize,
    pub dict_synced: u64,
    pub strokes_handed_off: u64,
    /// The board mirrors its steno keys on Plover HID for the overlay
    #[serde(default)]
    pub keys_mirror: bool,
    /// Board strokes keymux followed for the preview, and those the board typed differently
    #[serde(default)]
    pub preview_checked: u64,
    #[serde(default)]
    pub preview_disagreed: u64,
    /// The disagreements by cause
    #[serde(default)]
    pub preview_why: BTreeMap<Divergence, u64>,
    /// What the game mode did to the board's profile, for `keymux board`
    #[serde(default)]
    pub game: String,
}

/// How `keymux board` starts the line of a game mode that left the profile alone.
const BACKGROUND: &str = "on (background";

/// A profile game mode does not take the board out of: only the flag changes there.
const fn holds_profile(slot: u8) -> bool {
    matches!(slot, wire::slot::STENO | wire::slot::RAW)
}

/// Unix time as the board's 32-bit field.
fn now32() -> u32 {
    u32::try_from(state::now_unix()).unwrap_or(u32::MAX)
}

/// Who a session is.
pub struct Setup {
    pub serial: String,
    pub node: PathBuf,
    pub state_dir: PathBuf,
    pub keymux_version: String,
    /// Whose the state folder and every file keymux writes for the board are
    pub owner: RunAs,
}

/// What game mode has done to one board.
#[derive(Default)]
struct Game {
    /// What the daemon asks for
    want: Play,
    /// The board is in its gaming slot because of it (or already was)
    on: bool,
    /// The slot to go back to; kept over a reconnect
    before: Option<u8>,
    /// The board's game mode flag is on for this game (seen, or set by keymux): in steno or
    /// raw, finding it off means Fn+top-left; kept over a reconnect so it is turned off
    flagged: bool,
    /// The firmware does not know `GameMode`: game mode switches profiles as it used to
    no_flag: bool,
    /// The firmware does not know `ActivateProfile`
    unsupported: bool,
    /// An on-board profile key holds the board
    refused: bool,
    retry: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// No hello answered since the session started
    Probing,
    Up,
    /// Answered once, not answering now
    Lapsed,
}

enum SettingsRun {
    Dumping(Box<dyn Job>, String),
    Applying(Box<dyn Job>, String),
}

enum PushStage {
    Packing(Box<dyn Job>),
    /// The overlay's seq just before the push began
    Pushing(Box<dyn Job>, u32),
    /// Waiting for the brain to come back with the new version
    Coming {
        since: Instant,
        asked: Option<Instant>,
        seq_before: u32,
    },
}

struct PushRun {
    stage: PushStage,
    image: PathBuf,
    version: u32,
    snapshot: Snapshot,
}

/// One board's session.
pub struct Session<P: Port> {
    link: Link<P>,
    setup: Setup,
    hooks: Box<dyn Hooks>,
    jobs: Box<dyn Jobs>,
    control: Receiver<Control>,
    status: Arc<Mutex<Status>>,
    state: State,
    phase: Phase,
    agreed: u32,
    /// The caps keymux asked for in its last hello
    asked: u32,
    started: Instant,
    told_not_board: bool,
    last_hello: Option<Instant>,
    /// When the board was last asked for its caps
    last_caps: Instant,
    /// `journal::context_marks` as last passed on to the board (`HOST_KEYS`)
    marks: (u64, u64),
    /// The PC's levels last sent to the board: their generation, and when (`HOST_LEVELS`)
    levels_sent: Option<(u64, Instant)>,
    /// The overlay was told the board is in its steno profile
    steno_shown: bool,
    /// Whether the board was last told to hand its strokes over (`None`: not yet this connection)
    capture: Option<bool>,
    last_beat: Instant,
    beat_answered: Instant,
    settings_text: Option<Result<String, String>>,
    settings_dirty: bool,
    settings_run: Option<SettingsRun>,
    settings_retry: Option<Instant>,
    source: Option<DictSource>,
    dict_feed: Option<Receiver<Arc<Chain>>>,
    dict: Option<Arc<Dictionary>>,
    snapshot: Option<Snapshot>,
    dict_dirty: bool,
    next_status: Instant,
    push: Option<PushRun>,
    push_retry: Option<Instant>,
    /// Entries pulled from the board into `00-user.json` that the dictionary keymux holds does
    /// not have yet (until the files are read again)
    pulled: BTreeMap<Vec<u32>, (Want, Instant)>,
    /// The dictionary and the board's overlay as they were the last time the two were found in
    /// sync: (the dictionary's address, seq, generation, main CRC). The same again: no diff of
    /// the whole dictionary (hundreds of thousands of entries) on every status round
    in_sync: Option<(usize, u32, u32, u32)>,
    /// Lines of a stroke command in pieces
    command: String,
    game: Game,
    pub timing: Timing,
}

impl<P: Port> Session<P> {
    pub fn new(
        port: P,
        setup: Setup,
        hooks: Box<dyn Hooks>,
        jobs: Box<dyn Jobs>,
        control: Receiver<Control>,
        status: Arc<Mutex<Status>>,
    ) -> Self {
        let state = State::load(&setup.state_dir);
        let now = Instant::now();
        {
            let mut shown = crate::lock(&status);
            shown.serial.clone_from(&setup.serial);
            shown.node = setup.node.display().to_string();
        }
        Self {
            link: Link::new(port),
            setup,
            hooks,
            jobs,
            control,
            status,
            state,
            phase: Phase::Probing,
            agreed: 0,
            asked: 0,
            started: now,
            told_not_board: false,
            last_hello: None,
            last_caps: now,
            marks: crate::steno::journal::context_marks(),
            levels_sent: None,
            steno_shown: false,
            capture: None,
            last_beat: now,
            beat_answered: now,
            settings_text: None,
            settings_dirty: true,
            settings_run: None,
            settings_retry: None,
            source: None,
            dict_feed: None,
            dict: None,
            snapshot: None,
            dict_dirty: true,
            next_status: now,
            push: None,
            push_retry: None,
            pulled: BTreeMap::new(),
            in_sync: None,
            command: String::new(),
            game: Game::default(),
            timing: Timing::default(),
        }
    }

    fn board(&mut self) -> &mut BoardState {
        self.state
            .boards
            .entry(self.setup.serial.clone())
            .or_default()
    }

    fn save(&self) {
        if let Err(e) = self.state.save(&self.setup.state_dir, &self.setup.owner) {
            warn!("lykboard {}: cannot save its state: {e}", self.setup.serial);
        }
    }

    fn show(&self, edit: impl FnOnce(&mut Status)) {
        edit(&mut crate::lock(&self.status));
    }

    /// Run until the board is gone or the daemon says stop.
    pub fn run(mut self) {
        loop {
            if !self.step(Duration::from_millis(20)) {
                break;
            }
        }
        self.goodbye();
        self.stop_jobs();
        self.show_steno(false);
        self.show(|s| s.connected = false);
    }

    /// One round: control, the handshake, the jobs, what the board sent. False when the
    /// session ends.
    pub fn step(&mut self, wait: Duration) -> bool {
        loop {
            match self.control.try_recv() {
                Ok(Control::Inputs(inputs)) => self.take_inputs(*inputs),
                Ok(Control::SyncNow) => {
                    self.settings_dirty = true;
                    self.dict_dirty = true;
                    self.settings_retry = None;
                    self.push_retry = None;
                }
                Ok(Control::GameMode(play)) => {
                    if self.game.want != play {
                        self.game.want = play;
                        if play == Play::Left {
                            self.show_left();
                        }
                        // A new decision: what was refused or unsupported is tried again
                        self.game.refused = false;
                        self.game.retry = None;
                    }
                }
                Ok(Control::Shutdown) | Err(TryRecvError::Disconnected) => return false,
                Err(TryRecvError::Empty) => break,
            }
        }
        if let Some(feed) = &self.dict_feed {
            let mut latest = None;
            while let Ok(chain) = feed.try_recv() {
                latest = Some(chain);
            }
            if let Some(chain) = latest {
                let dict = chain.dictionary();
                // A pulled entry counts until the files are read with it in (or for a while)
                self.pulled.retain(|strokes, (want, at)| {
                    at.elapsed() < PULLED_KEPT
                        && match want {
                            Want::Put(text) => dict.lookup(strokes) != Some(text.as_str()),
                            Want::Delete => dict.lookup(strokes).is_some(),
                        }
                });
                self.dict = Some(dict);
                self.dict_dirty = true;
            }
        }
        let result = match self.phase {
            Phase::Probing | Phase::Lapsed => self.hello_if_due(),
            Phase::Up => self.up(),
        };
        match result {
            Ok(()) => {}
            Err(LinkError::Io(e)) => {
                info!("lykboard {} gone: {e}", self.setup.serial);
                return false;
            }
            Err(e) => warn!("lykboard {}: {e}", self.setup.serial),
        }
        self.pump(wait).is_ok()
    }

    fn take_inputs(&mut self, inputs: Inputs) {
        if let Some(jobs) = inputs.jobs {
            // Where the tools are may have changed: what waited for them goes again now
            self.jobs = jobs;
            self.settings_retry = None;
            self.push_retry = None;
            self.settings_dirty = true;
        }
        let changed = self.settings_text != inputs.settings;
        self.settings_text = inputs.settings;
        if changed {
            self.settings_dirty = true;
            self.settings_retry = None;
        }
        if let Some((source, feed)) = inputs.dict {
            self.source = Some(source);
            self.dict_feed = Some(feed);
        } else {
            self.source = None;
            self.dict_feed = None;
            self.dict = None;
        }
        self.dict_dirty = true;
    }

    /// Read what the board sent unasked for up to `wait`; heartbeat when due.
    fn pump(&mut self, wait: Duration) -> Result<(), LinkError> {
        let deadline = Instant::now() + wait;
        loop {
            if self.phase == Phase::Up && self.last_beat.elapsed() >= self.timing.beat {
                self.beat()?;
            }
            self.hooks.tick();
            let left = deadline.saturating_duration_since(Instant::now());
            match self.link.next_unasked(left.min(self.timing.beat))? {
                Some(report) => self.unasked(&report),
                None if left.is_zero() => return Ok(()),
                None => {}
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
        }
    }

    fn unasked(&mut self, report: &Report) {
        match report[0] {
            // The board switched profile: the overlay shows its steno layer from this moment,
            // or hides it, not at the next heartbeat (up to half a second later)
            wire::cmd::EVENT_PROFILE => {
                if self.phase == Phase::Up && self.agreed & caps::STROKE_ECHO != 0 {
                    self.show_steno(report[2] == wire::slot::STENO);
                }
            }
            wire::cmd::STROKE => {
                if let Some(stroke) = wire::Stroke::decode(report) {
                    self.hooks.stroke(stroke);
                    self.show(|s| s.strokes_handed_off += 1);
                }
            }
            wire::cmd::STROKE_ECHO => {
                if let Some(echo) = wire::Echo::decode(report) {
                    self.hooks.echo(echo);
                }
            }
            wire::cmd::STENO_COMMAND => {
                if let Some(piece) = wire::StenoCommand::decode(report) {
                    self.command.push_str(&piece.text);
                    if !piece.more {
                        let text = std::mem::take(&mut self.command);
                        if text.contains("add_translation") {
                            // The add window saves to the files; look at the overlay soon after
                            self.next_status = Instant::now() + Duration::from_secs(2);
                        }
                        self.hooks.command(&text);
                    }
                }
            }
            _ => {}
        }
    }

    fn beat(&mut self) -> Result<(), LinkError> {
        self.last_beat = Instant::now();
        match self
            .link
            .exchange(&wire::heartbeat(), Duration::from_millis(400))
        {
            Ok(answer) => {
                if let Some(beat) = wire::Heartbeat::decode(&answer) {
                    self.beat_answered = Instant::now();
                    self.observe_game_key(beat)?;
                    if self.agreed & caps::STROKE_ECHO != 0 {
                        self.show_steno(beat.active_slot == wire::slot::STENO);
                    }
                }
            }
            Err(LinkError::Timeout | LinkError::Status(..)) => {}
            Err(e) => return Err(e),
        }
        if self.beat_answered.elapsed() >= self.timing.lapse {
            info!(
                "lykboard {}: no heartbeat answer for {} s; it stays backed off, hello every {} s",
                self.setup.serial,
                self.timing.lapse.as_secs(),
                self.timing.hello.as_secs()
            );
            self.phase = Phase::Lapsed;
            // The handshake is lost: nothing of the board's shows live (it stops mirroring by
            // itself, not hearing keymux either)
            self.set_agreed(0);
            self.stop_jobs();
            self.show_steno(false);
            self.show(|s| s.connected = false);
        }
        Ok(())
    }

    fn hello_if_due(&mut self) -> Result<(), LinkError> {
        if self.phase == Phase::Probing
            && !self.told_not_board
            && self.started.elapsed() >= self.timing.probe
            && !self.board().backed_off
        {
            self.told_not_board = true;
            info!(
                "{} (serial {:?}) did not answer the lykboard hello: treated as a plain keyboard",
                self.setup.node.display(),
                self.setup.serial
            );
            self.hooks.not_a_board();
        }
        if self
            .last_hello
            .is_some_and(|at| at.elapsed() < self.timing.hello)
        {
            return Ok(());
        }
        self.last_hello = Some(Instant::now());
        if let Some(board) = self.ask_hello()? {
            self.connected(board);
        }
        Ok(())
    }

    /// One hello and its answer, if one came.
    fn ask_hello(&mut self) -> Result<Option<Hello>, LinkError> {
        self.asked = self.host_caps();
        let hello = Hello::keymux_with(&self.setup.keymux_version, self.asked).encode();
        match self.link.exchange(&hello, Duration::from_millis(700)) {
            Ok(answer) => Ok(Hello::decode(&answer)),
            Err(LinkError::Timeout | LinkError::Status(..)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The board's caps follow its brain, which comes up after the board and can reset at any
    /// time: ask again, often while steno is not on the board, and take what changed.
    fn refresh_caps(&mut self) -> Result<(), LinkError> {
        let waiting =
            self.agreed & caps::STENO_ON_BOARD == 0 && self.agreed & caps::STROKE_HANDOFF != 0;
        let every = if waiting {
            self.timing.caps_waiting
        } else {
            self.timing.caps
        };
        // keymux's own side changed (its reader of the board's Plover HID came or went): say so
        // at once, the board's mirror follows it
        let ours = self.host_caps() != self.asked;
        if self.last_caps.elapsed() < every && !ours {
            return Ok(());
        }
        self.last_caps = Instant::now();
        let Some(board) = self.ask_hello()? else {
            return Ok(());
        };
        let agreed = self.asked & board.caps;
        let same_brain = crate::lock(&self.status).brain_fw == board.brain_fw;
        if agreed == self.agreed && same_brain {
            return Ok(());
        }
        let gained = agreed & !self.agreed;
        self.set_agreed(agreed);
        {
            let state = self.board();
            state.board_fw.clone_from(&board.board_fw);
            state.brain_fw.clone_from(&board.brain_fw);
            state.last_hello = state::now_unix();
        }
        self.save();
        info!(
            "lykboard {}: the board's caps changed (brain {}); agreed: {}",
            self.setup.serial,
            if board.brain_fw.is_empty() {
                "-"
            } else {
                &board.brain_fw
            },
            caps::describe(agreed)
        );
        self.show(|s| {
            s.board_fw.clone_from(&board.board_fw);
            s.brain_fw.clone_from(&board.brain_fw);
            s.agreed = agreed;
        });
        self.dict_dirty = true;
        if gained & caps::SETTINGS_SYNC != 0 {
            self.settings_dirty = true;
        }
        Ok(())
    }

    /// The caps keymux asks for now: its own, and the keys mirror while it reads the board's
    /// Plover HID (only once the board answered a hello: a device that never did gets none).
    fn host_caps(&mut self) -> u32 {
        let mirror = if self.board_answered() && self.hooks.mirror_ready() {
            caps::KEYS_MIRROR
        } else {
            0
        };
        caps::KEYMUX | mirror
    }

    /// The board answered a hello in this session.
    fn board_answered(&self) -> bool {
        self.phase != Phase::Probing
    }

    /// The agreed set changed: the overlay's keys mirror follows it.
    fn set_agreed(&mut self, agreed: u32) {
        let before = self.agreed & caps::KEYS_MIRROR != 0;
        let now = agreed & caps::KEYS_MIRROR != 0;
        self.agreed = agreed;
        if before != now {
            info!(
                "lykboard {}: its steno keys {} on the overlay",
                self.setup.serial,
                if now {
                    "show live"
                } else {
                    "no longer show live"
                }
            );
            self.hooks.mirror_agreed(now);
            self.show(|s| s.keys_mirror = now);
        }
    }

    /// The session ends with the board still there (the daemon stops, the user changes): a
    /// hello without `KEYS_MIRROR`, so the board stops mirroring at once.
    fn goodbye(&mut self) {
        if self.phase != Phase::Up || self.asked & caps::KEYS_MIRROR == 0 {
            return;
        }
        self.asked = caps::KEYMUX;
        let hello = Hello::keymux_with(&self.setup.keymux_version, self.asked).encode();
        let _ = self.link.exchange(&hello, Duration::from_millis(300));
        self.set_agreed(self.agreed & !caps::KEYS_MIRROR);
    }

    fn show_steno(&mut self, on: bool) {
        if self.steno_shown != on {
            self.steno_shown = on;
            self.hooks.steno_shown(on);
        }
    }

    fn connected(&mut self, hello: Hello) {
        self.set_agreed(self.asked & hello.caps);
        let now = state::now_unix();
        let serial = self.setup.serial.clone();
        let first = !self.board().backed_off;
        {
            let board = self.board();
            board.backed_off = true;
            if board.first_hello == 0 {
                board.first_hello = now;
            }
            board.last_hello = now;
            board.board_fw.clone_from(&hello.board_fw);
            board.brain_fw.clone_from(&hello.brain_fw);
        }
        self.save();
        if first || self.phase == Phase::Probing {
            self.hooks.backed_off(&serial);
        }
        info!(
            "lykboard {} answered hello (tag-team {}, board {}, brain {}): backed off; agreed: {}",
            serial,
            hello.version,
            hello.board_fw,
            if hello.brain_fw.is_empty() {
                "-"
            } else {
                &hello.brain_fw
            },
            caps::describe(self.agreed)
        );
        let agreed = self.agreed;
        self.show(|s| {
            s.connected = true;
            s.board_fw.clone_from(&hello.board_fw);
            s.brain_fw.clone_from(&hello.brain_fw);
            s.agreed = agreed;
        });
        self.phase = Phase::Up;
        // The board may have restarted: its profile is looked at again, and the switch redone
        self.game.on = false;
        self.game.unsupported = false;
        self.game.no_flag = false;
        self.game.refused = false;
        self.game.retry = None;
        let now = Instant::now();
        self.last_beat = now;
        self.beat_answered = now;
        self.last_caps = now;
        self.settings_dirty = true;
        self.dict_dirty = true;
        self.next_status = now + self.timing.status;
        // What happened before the board came up is no news to its brain, which starts fresh
        self.marks = crate::steno::journal::context_marks();
        // A board that came back has no levels, and hands no strokes over
        self.levels_sent = None;
        self.capture = None;
    }

    fn up(&mut self) -> Result<(), LinkError> {
        self.refresh_caps()?;
        self.forward_context()?;
        self.forward_levels()?;
        self.forward_capture()?;
        self.advance_game()?;
        self.advance_settings()?;
        self.advance_push()?;
        if self.push.is_none() && Instant::now() >= self.next_status {
            self.next_status = Instant::now() + self.timing.status;
            self.dict_dirty = true;
        }
        if self.dict_dirty && self.push.is_none() {
            self.dict_dirty = false;
            self.sync_dict()?;
        }
        Ok(())
    }

    /// keymux's steno history forgot or distrusted what is on screen since the last round (a focus
    /// change, a mouse click): the board's brain, which keeps its own, is told the same, so a
    /// suffix or `*` struck on the board next does not reach into text that is not there.
    fn forward_context(&mut self) -> Result<(), LinkError> {
        let marks = crate::steno::journal::context_marks();
        if marks == self.marks {
            return Ok(());
        }
        let fenced = marks.0 != self.marks.0;
        self.marks = marks;
        if self.agreed & caps::HOST_KEYS == 0 {
            return Ok(());
        }
        let key = if fenced {
            wire::HOST_FENCE
        } else {
            wire::HOST_DISTRUST
        };
        self.link.exchange(
            &wire::host_keys(&key.to_string()),
            Duration::from_millis(200),
        )?;
        self.hooks.host_context(fenced);
        Ok(())
    }

    /// The PC's levels for the board's knob meters: when one changed, and every
    /// [`Timing::levels`] (the board shows a level only for a while after it came, so a level
    /// keymux stopped sending is never shown).
    fn forward_levels(&mut self) -> Result<(), LinkError> {
        if self.agreed & caps::HOST_LEVELS == 0 {
            return Ok(());
        }
        let Some((levels, generation)) = self.hooks.host_levels() else {
            return Ok(());
        };
        let now = Instant::now();
        let due = self.levels_sent.is_none_or(|(sent, at)| {
            sent != generation || now.duration_since(at) >= self.timing.levels
        });
        if !due {
            return Ok(());
        }
        self.levels_sent = Some((generation, now));
        self.link
            .exchange(&wire::host_levels(&levels), Duration::from_millis(200))?;
        Ok(())
    }

    /// Tell the board to hand its strokes over while a window of keymux's is open, and to stop
    /// when it closed. A refusal (the board is busy) is tried again next round.
    fn forward_capture(&mut self) -> Result<(), LinkError> {
        if self.agreed & caps::STROKE_CAPTURE == 0 {
            self.capture = None;
            return Ok(());
        }
        let want = self.hooks.window_open();
        if self.capture == Some(want) {
            return Ok(());
        }
        let answer = self
            .link
            .exchange(&wire::capture(want), Duration::from_millis(200))?;
        if answer[1] == wire::status::OK {
            self.capture = Some(want);
        }
        Ok(())
    }

    fn stop_jobs(&mut self) {
        if let Some(run) = self.settings_run.take() {
            let (SettingsRun::Dumping(mut job, _) | SettingsRun::Applying(mut job, _)) = run;
            job.kill();
            self.settings_dirty = true;
        }
        if let Some(push) = self.push.take() {
            match push.stage {
                PushStage::Packing(mut job) | PushStage::Pushing(mut job, _) => job.kill(),
                PushStage::Coming { .. } => {}
            }
            let _ = std::fs::remove_file(&push.image);
            self.dict_dirty = true;
        }
    }

    // ---- game mode

    /// The board's active slot, from a heartbeat asked now.
    fn active_slot(&mut self) -> Result<Option<u8>, LinkError> {
        match self
            .link
            .exchange(&wire::heartbeat(), Duration::from_millis(400))
        {
            Ok(answer) => {
                let Some(beat) = wire::Heartbeat::decode(&answer) else {
                    return Ok(None);
                };
                self.observe_game_key(beat)?;
                Ok(Some(beat.active_slot))
            }
            Err(LinkError::Timeout | LinkError::Status(..)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `GameMode`: the board's flag after it, `None` when it was not answered. A firmware
    /// without the command is remembered.
    fn game_flag(&mut self, mode: u8) -> Result<Option<bool>, LinkError> {
        let answer = match self
            .link
            .exchange(&wire::game_mode(mode), Duration::from_millis(400))
        {
            Ok(answer) => answer,
            Err(LinkError::Timeout | LinkError::Status(..)) => return Ok(None),
            Err(e) => return Err(e),
        };
        match answer[1] {
            status::OK => Ok(Some(answer[2] != 0)),
            status::UNKNOWN_COMMAND => {
                self.game.no_flag = true;
                Ok(None)
            }
            other => {
                warn!(
                    "lykboard {}: GameMode {mode} answered status {other}",
                    self.setup.serial
                );
                Ok(None)
            }
        }
    }

    /// Fn+top-left, read from the heartbeat: keymux's own switches end the board's override,
    /// so an override in the typing slot while keymux holds the board in gaming is the owner
    /// leaving game mode, and one in the gaming slot after that is the owner going back.
    ///
    /// In steno and raw the key changes only the flag, so there the flag is asked for.
    fn observe_game_key(&mut self, beat: wire::Heartbeat) -> Result<(), LinkError> {
        let slot = beat.active_slot;
        if holds_profile(slot) && !self.game.no_flag {
            let watching = self.game.on && (self.game.flagged || self.game.want == Play::On);
            let away = !self.game.on && self.game.want == Play::Left;
            if !watching && !away {
                return Ok(());
            }
            match self.game_flag(wire::game_mode::ASK)? {
                Some(true) if away => self.game_back(),
                Some(true) => {
                    self.game.flagged = true;
                    self.show_background(slot);
                }
                Some(false) if watching && self.game.flagged => self.game_left_on_board(),
                _ => {}
            }
            return Ok(());
        }
        // Out of steno again during the game: the flag makes that the gaming profile
        if self.game.on
            && slot == wire::slot::GAMING
            && crate::lock(&self.status).game.starts_with(BACKGROUND)
        {
            self.show(|s| s.game = "gaming profile (game mode)".into());
        }
        if !beat.overridden() {
            return Ok(());
        }
        if self.game.on && slot == wire::slot::TYPING {
            self.game_left_on_board();
        } else if self.game.want == Play::Left && slot == wire::slot::GAMING {
            self.game.before.get_or_insert(wire::slot::TYPING);
            self.game_back();
        }
        Ok(())
    }

    fn game_left_on_board(&mut self) {
        self.game.on = false;
        self.game.flagged = false;
        if self.game.want == Play::On {
            self.game.want = Play::Left;
        }
        info!(
            "lykboard {}: game mode left on the board (Fn+top-left)",
            self.setup.serial
        );
        self.show_left();
        self.hooks.game_left(true);
    }

    fn game_back(&mut self) {
        self.game.want = Play::On;
        self.game.on = true;
        self.game.flagged = true;
        info!(
            "lykboard {}: game mode back on from the board (Fn+top-left)",
            self.setup.serial
        );
        self.show(|s| s.game = "gaming profile (game mode)".into());
        self.hooks.game_left(false);
    }

    fn show_background(&self, slot: u8) {
        let profile = if slot == wire::slot::RAW {
            "raw"
        } else {
            "steno"
        };
        self.show(|s| s.game = format!("{BACKGROUND}, profile {profile})"));
    }

    fn show_left(&self) {
        self.show(|s| {
            s.game = "left on the board (Fn+top-left): off until the game closes".into();
        });
    }

    /// `ActivateProfile slot`: whether the board took it. A refusal is remembered.
    fn activate(&mut self, slot: u8) -> Result<bool, LinkError> {
        let answer = match self
            .link
            .exchange(&wire::activate_profile(slot), Duration::from_millis(700))
        {
            Ok(answer) => answer,
            Err(LinkError::Timeout | LinkError::Status(..)) => {
                self.game.retry = Some(Instant::now() + Duration::from_secs(1));
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        match answer[1] {
            status::OK => Ok(true),
            status::UNKNOWN_COMMAND => {
                self.game.unsupported = true;
                self.show(|s| s.game = "the board's firmware has no profile switch".into());
                info!(
                    "lykboard {}: no profile switch in its firmware: game mode leaves it as it is",
                    self.setup.serial
                );
                Ok(false)
            }
            status::OVERRIDDEN => {
                // An on-board profile key (raw mode) holds the board: that is the owner's choice
                self.game.refused = true;
                self.show(|s| s.game = "left alone: a profile key on the board holds it".into());
                info!(
                    "lykboard {}: a profile key on the board holds its profile; game mode leaves it",
                    self.setup.serial
                );
                Ok(false)
            }
            other => {
                warn!(
                    "lykboard {}: ActivateProfile {slot} answered status {other}",
                    self.setup.serial
                );
                self.game.retry = Some(Instant::now() + Duration::from_secs(30));
                Ok(false)
            }
        }
    }

    /// Game mode on: the board's "gaming" slot; off: the slot it was in before. Only a board
    /// still in the slot keymux put it in is switched back, so a profile the owner chose on the
    /// board in between stays.
    ///
    /// A board in steno or raw stays there: only its game mode flag changes (`GameMode`), and
    /// the board's top-left key then goes to gaming instead of typing. A firmware without that
    /// command is switched whatever it is in, and restored as it was.
    fn advance_game(&mut self) -> Result<(), LinkError> {
        if self.game.unsupported
            || self.game.refused
            || self.game.retry.is_some_and(|at| Instant::now() < at)
        {
            return Ok(());
        }
        self.game.retry = None;
        let want = self.game.want;
        if want == Play::On && !self.game.on {
            let Some(active) = self.active_slot()? else {
                self.game.retry = Some(Instant::now() + Duration::from_secs(1));
                return Ok(());
            };
            if holds_profile(active) && !self.game.no_flag {
                if self.game_flag(wire::game_mode::ON)? == Some(true) {
                    self.game.on = true;
                    self.game.flagged = true;
                    info!(
                        "lykboard {}: game mode on in the background (profile {active} stays)",
                        self.setup.serial
                    );
                    self.show_background(active);
                    return Ok(());
                }
                if !self.game.no_flag {
                    self.game.retry = Some(Instant::now() + Duration::from_secs(1));
                    return Ok(());
                }
            }
            if active == wire::slot::GAMING {
                self.game.on = true;
                self.show(|s| s.game = "gaming profile".into());
            } else if self.activate(wire::slot::GAMING)? {
                self.game.on = true;
                self.game.before = Some(active);
                self.game.flagged = true;
                info!(
                    "lykboard {}: game mode on: profile {active} -> gaming",
                    self.setup.serial
                );
                self.show(|s| s.game = "gaming profile (game mode)".into());
            }
        } else if (want != Play::On && self.game.on)
            || (want == Play::Off && (self.game.before.is_some() || self.game.flagged))
        {
            let Some(active) = self.active_slot()? else {
                self.game.retry = Some(Instant::now() + Duration::from_secs(1));
                return Ok(());
            };
            let back = match self.game.before {
                Some(before) if active == wire::slot::GAMING => Some(before),
                _ => None,
            };
            // The flag alone: the board is in steno or raw (the owner's choice, or from the
            // start), or went to gaming from there by itself
            let flag_only = self.game.flagged
                && !self.game.no_flag
                && (holds_profile(active) || (back.is_none() && active == wire::slot::GAMING));
            let done = if flag_only {
                let off = self.game_flag(wire::game_mode::OFF)?.is_some();
                if !off && !self.game.no_flag {
                    self.game.retry = Some(Instant::now() + Duration::from_secs(1));
                }
                off || self.game.no_flag
            } else if let Some(before) = back {
                let done = self.activate(before)?;
                if done {
                    info!(
                        "lykboard {}: game mode off: gaming -> profile {before}",
                        self.setup.serial
                    );
                }
                done
            } else {
                true
            };
            if done {
                self.game.on = false;
                self.game.flagged = false;
                self.game.before = None;
                if want == Play::Left {
                    self.show_left();
                } else {
                    self.show(|s| s.game.clear());
                }
            }
        }
        Ok(())
    }

    // ---- settings

    fn advance_settings(&mut self) -> Result<(), LinkError> {
        if let Some(run) = self.settings_run.as_mut() {
            let (SettingsRun::Dumping(job, _) | SettingsRun::Applying(job, _)) = run;
            let Some(outcome) = job.poll() else {
                return Ok(());
            };
            let run = self.settings_run.take();
            match run {
                Some(SettingsRun::Dumping(_, hash)) => {
                    if !outcome.ok {
                        warn!(
                            "lykboard {}: the board's settings could not be dumped before keymux overwrites them: {}",
                            self.setup.serial,
                            last_line(&outcome.output)
                        );
                    }
                    self.start_apply(hash);
                }
                Some(SettingsRun::Applying(_, hash)) => self.applied(&outcome, hash)?,
                None => {}
            }
            return Ok(());
        }
        if !self.settings_dirty || self.settings_retry.is_some_and(|at| Instant::now() < at) {
            return Ok(());
        }
        self.settings_dirty = false;
        let text = match &self.settings_text {
            None => {
                self.show(|s| s.settings = "no lykboard block: left as they are".into());
                return Ok(());
            }
            Some(Err(e)) => {
                let e = e.clone();
                warn!("lykboard {}: settings not synced: {e}", self.setup.serial);
                self.show(|s| s.settings = format!("not synced: {e}"));
                return Ok(());
            }
            Some(Ok(text)) => text.clone(),
        };
        if self.agreed & caps::SETTINGS_SYNC == 0 {
            self.show(|s| s.settings = "the board's firmware has no settings fingerprint".into());
            return Ok(());
        }
        let fingerprint = self.fingerprint()?;
        let hash = block::hash(&text);
        let stored = self.board().settings.clone();
        if stored
            .as_ref()
            .is_some_and(|p| p.fingerprint == fingerprint && p.block_hash == hash)
        {
            self.show(|s| s.settings = "in sync".into());
            return Ok(());
        }
        if !self.jobs.have().0 {
            self.show(|s| s.settings = "differ; lykboard-calib is not installed".into());
            warn!(
                "lykboard {}: settings differ but lykboard-calib is not found (install it, or set the block's keymux.tools)",
                self.setup.serial
            );
            return Ok(());
        }
        // The block is what keymux applied last, the board is not: changed on the board
        if stored.as_ref().is_some_and(|p| p.block_hash == hash) {
            let to = state::settings_backup_path(
                &self.setup.state_dir,
                &self.setup.serial,
                &state::stamp(state::now_unix()),
            );
            info!(
                "lykboard {}: its settings were changed on the board; keymux's block wins, the board's are kept in {}",
                self.setup.serial,
                to.display()
            );
            // The tool writes the dump as the user: the folder must be theirs
            if let Err(e) = super::owner::make_dir(&self.setup.state_dir, &self.setup.owner) {
                warn!("lykboard {}: {e}", self.setup.serial);
            }
            match self.jobs.dump_settings(&to) {
                Ok(job) => {
                    self.settings_run = Some(SettingsRun::Dumping(job, hash));
                    self.show(|s| {
                        s.settings = "changed on the board: saving them, then applying".into();
                    });
                    return Ok(());
                }
                Err(e) => warn!(
                    "lykboard {}: cannot dump its settings: {e}",
                    self.setup.serial
                ),
            }
        }
        self.start_apply(hash);
        Ok(())
    }

    fn start_apply(&mut self, hash: String) {
        let Some(Ok(text)) = self.settings_text.clone() else {
            return;
        };
        match self.jobs.apply_settings(&text) {
            Ok(job) => {
                self.settings_run = Some(SettingsRun::Applying(job, hash));
                self.show(|s| s.settings = "applying".into());
            }
            Err(e) => {
                warn!(
                    "lykboard {}: cannot run lykboard-calib: {e}",
                    self.setup.serial
                );
                self.show(|s| s.settings = format!("not applied: {e}"));
                self.settings_retry = Some(Instant::now() + self.timing.retry);
                self.settings_dirty = true;
            }
        }
    }

    fn applied(&mut self, outcome: &Outcome, hash: String) -> Result<(), LinkError> {
        if !outcome.ok {
            let why = last_line(&outcome.output);
            warn!(
                "lykboard {}: settings not applied: {why}",
                self.setup.serial
            );
            self.show(|s| s.settings = format!("not applied: {why}"));
            self.settings_retry = Some(Instant::now() + self.timing.retry);
            self.settings_dirty = true;
            return Ok(());
        }
        let changes = changes_written(&outcome.output);
        let fingerprint = self.fingerprint()?;
        let now = state::now_unix();
        {
            let board = self.board();
            board.settings = Some(SettingsPair {
                fingerprint,
                block_hash: hash,
            });
            board.settings_synced = now;
        }
        self.save();
        info!(
            "lykboard {}: settings synced ({changes} changes written and saved; fingerprint {fingerprint:08x})",
            self.setup.serial
        );
        self.show(|s| {
            s.settings = "in sync".into();
            s.settings_synced = now;
        });
        Ok(())
    }

    fn fingerprint(&mut self) -> Result<u32, LinkError> {
        let id = self.link.id();
        let answer = self.link.request(&wire::settings_fingerprint(id))?;
        wire::Fingerprint::decode(&answer)
            .map(|f| f.fingerprint)
            .ok_or(LinkError::Status(answer[1], answer[2]))
    }

    // ---- dictionary

    fn dict_status(&mut self) -> Result<wire::DictStatus, LinkError> {
        let id = self.link.id();
        let answer = self.link.request(&wire::dict_status(id, now32()))?;
        wire::DictStatus::decode(&answer).ok_or(LinkError::Status(answer[1], answer[2]))
    }

    fn show_dict(&self, what: impl Into<String>) {
        let what = what.into();
        let dict = self
            .state
            .boards
            .get(&self.setup.serial)
            .and_then(|b| b.dict.clone());
        self.show(|s| {
            s.dictionary = what;
            if let Some(dict) = dict {
                s.base = Some(dict.base);
                s.overlay_seq = dict.last_seq;
                s.overlay_entries = dict.overlay.len();
                s.dict_synced = dict.synced;
            }
        });
    }

    fn sync_dict(&mut self) -> Result<(), LinkError> {
        if self.source.is_none() {
            self.show_dict("not synced: no steno layer, or the block's keymux.dictionary is off");
            return Ok(());
        }
        if self.agreed & caps::DICT_OVERLAY == 0 {
            self.show_dict("the brain has no overlay (or no brain): not synced");
            return Ok(());
        }
        let Some(dict) = self.dict.clone() else {
            self.show_dict("waiting for keymux's dictionaries to load");
            return Ok(());
        };
        let board_status = match self.dict_status() {
            Ok(status) => status,
            Err(LinkError::Status(status::UNSUPPORTED | status::UNKNOWN_COMMAND, _)) => {
                self.show_dict("the brain has no overlay: not synced");
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if self.snapshot.is_none() {
            self.snapshot = state::load_snapshot(&self.setup.state_dir, &self.setup.serial);
        }
        let known = self.board().dict.clone();
        let base_known = known.as_ref().is_some_and(|d| {
            d.base.crc == board_status.main_crc
                && board_status.flags & wire::DictStatus::MAIN_LOADED != 0
        }) && self.snapshot.is_some();
        if !base_known {
            self.start_push(&dict);
            return Ok(());
        }
        let synced_as = (
            Arc::as_ptr(&dict) as usize,
            board_status.seq,
            board_status.generation,
            board_status.main_crc,
        );
        if self.in_sync == Some(synced_as) && self.pulled.is_empty() {
            return Ok(());
        }
        self.in_sync = None;
        let mut known = known.unwrap_or_default();
        // The overlay changed since keymux last looked (an edit on the board, another computer)
        let seen = (known.last_seq, known.generation);
        if (board_status.seq, board_status.generation) != seen {
            let listed = self.list_overlay()?;
            let pulled = self.pull(&dict, &known, &listed);
            known.overlay = listed;
            known.last_seq = board_status.seq;
            known.generation = board_status.generation;
            if pulled > 0 {
                info!(
                    "lykboard {}: {pulled} board entries pulled into the user dictionary",
                    self.setup.serial
                );
            }
        }
        let Some(snapshot) = &self.snapshot else {
            return Ok(());
        };
        let mut wanted = dictsync::wanted(&dict, snapshot);
        for (strokes, (want, _)) in &self.pulled {
            wanted.insert(strokes.clone(), want.clone());
        }
        if dictsync::too_big(&wanted) {
            info!(
                "lykboard {}: {} dictionary changes since the last full push: a full push instead",
                self.setup.serial,
                wanted.len()
            );
            self.board().dict = Some(known);
            self.save();
            self.start_push(&dict);
            return Ok(());
        }
        let plan = dictsync::plan(&wanted, &known.overlay);
        if plan.is_empty() {
            known.synced = state::now_unix();
            self.board().dict = Some(known);
            self.save();
            self.show_dict("in sync");
            self.in_sync = Some(synced_as);
            return Ok(());
        }
        let started = Instant::now();
        let time = now32();
        let mut seq = board_status.seq;
        let mut interleaved = false;
        for batch in dictsync::batches(&plan.items) {
            match self.write_batch(time, &batch) {
                Ok(done) => {
                    if done.seq != seq.wrapping_add(batch.len() as u32) {
                        interleaved = true;
                    }
                    seq = done.seq;
                    dictsync::apply_to_copy(&mut known.overlay, &batch, done.seq, time);
                }
                Err(LinkError::Status(status::BRAIN, wire::brain_code::FULL)) => {
                    info!(
                        "lykboard {}: the overlay is full: a full push instead",
                        self.setup.serial
                    );
                    self.board().dict = Some(known);
                    self.save();
                    self.start_push(&dict);
                    return Ok(());
                }
                Err(e) => {
                    // What was written is in the copy; the rest goes next time
                    self.board().dict = Some(known);
                    self.save();
                    self.dict_dirty = true;
                    return Err(e);
                }
            }
        }
        // A board edit between keymux's writes: read the overlay again next time
        known.last_seq = if interleaved { board_status.seq } else { seq };
        known.synced = state::now_unix();
        self.board().dict = Some(known);
        self.save();
        info!(
            "lykboard {}: dictionary synced: {} puts, {} deletes, {} reverts in {} ms (overlay seq {seq}){}",
            self.setup.serial,
            plan.puts,
            plan.deletes,
            plan.reverts,
            started.elapsed().as_millis(),
            if plan.unfit > 0 {
                format!("; {} too long for the overlay wait for the next full push", plan.unfit)
            } else {
                String::new()
            }
        );
        self.show_dict("in sync");
        Ok(())
    }

    fn write_batch(&mut self, time: u32, items: &[Item]) -> Result<wire::WriteDone, LinkError> {
        let bytes = wire::encode_batch(time, items);
        let pieces = wire::dict_write_pieces(0, &bytes);
        let first = self.link.ids(pieces.len());
        let mut last = None;
        for (i, mut piece) in pieces.into_iter().enumerate() {
            piece[1] = first.wrapping_add(i as u8);
            if piece[1] == 0 {
                piece[1] = 1;
            }
            last = Some(self.link.request(&piece)?);
        }
        last.and_then(|answer| wire::WriteDone::decode(&answer))
            .ok_or(LinkError::Status(status::BAD_ARGUMENT, 0))
    }

    /// Every live overlay entry, in seq order, with its whole text.
    fn list_overlay(&mut self) -> Result<Vec<OverlayEntry>, LinkError> {
        let mut out = Vec::new();
        let mut after = 0;
        loop {
            let id = self.link.id();
            let answer = self
                .link
                .request(&wire::dict_list(id, after, wire::Filter::All))?;
            let Some(listed) = wire::Listed::decode(&answer) else {
                return Err(LinkError::Status(answer[1], answer[2]));
            };
            let Some(entry) = listed else {
                return Ok(out);
            };
            if entry.seq <= after {
                // A board that does not walk forward would loop forever
                return Ok(out);
            }
            after = entry.seq;
            let mut text = entry.text_start.clone();
            while text.len() < entry.text_len as usize {
                let id = self.link.id();
                let answer =
                    self.link
                        .request(&wire::dict_get(id, &entry.strokes, text.len() as u16))?;
                let Some(got) = wire::Got::decode(&answer) else {
                    break;
                };
                if got.piece.is_empty() {
                    break;
                }
                text.extend_from_slice(&got.piece);
            }
            out.push(OverlayEntry {
                strokes: entry.strokes,
                op: entry.op,
                text: String::from_utf8_lossy(&text).into_owned(),
                origin: entry.origin,
                seq: entry.seq,
                time: entry.time,
            });
        }
    }

    /// Board-origin entries newer than keymux's last look go into the user dictionary, unless
    /// the conflict rule keeps keymux's. How many were written.
    fn pull(&mut self, dict: &Dictionary, known: &DictState, listed: &[OverlayEntry]) -> usize {
        let fresh: Vec<&OverlayEntry> = listed
            .iter()
            .filter(|e| e.origin == Origin::Board && e.seq > known.last_seq)
            .collect();
        if fresh.is_empty() {
            return 0;
        }
        let Some(source) = self.source.clone() else {
            return 0;
        };
        let layout = &source.layout;
        let host_time = newest_mtime(&source.roots);
        let previous: BTreeMap<&[u32], &OverlayEntry> = known
            .overlay
            .iter()
            .map(|e| (e.strokes.as_slice(), e))
            .collect();
        let mut writes = Vec::new();
        let mut log = Vec::new();
        let stamp = state::stamp(state::now_unix());
        for entry in fresh {
            let host_now = dict.lookup(&entry.strokes).map(str::to_string);
            // What keymux last knew the board had for it: its overlay entry, else the base
            let known_hash = match previous.get(entry.strokes.as_slice()) {
                Some(prev) if prev.op == Op::Put => Some(dictsync::text_hash(&prev.text)),
                Some(_) => None,
                None => self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.get(&entry.strokes).copied()),
            };
            let host_changed = host_now.as_deref().map(dictsync::text_hash) != known_hash;
            let board_wins = !host_changed || dictsync::board_wins(entry.time, host_time);
            let outline = layout.render_strokes(&entry.strokes);
            let board_text = if entry.op == Op::Put {
                entry.text.clone()
            } else {
                crate::steno::dict::DELETED.to_string()
            };
            log.push(format!(
                "{stamp} {}: {outline}: board {board_text:?} at {} / keymux {:?} at {}{}: {} wins",
                self.setup.serial,
                entry.time,
                host_now.as_deref().unwrap_or(""),
                host_time,
                if host_changed {
                    " (changed on both sides)"
                } else {
                    ""
                },
                if board_wins { "board" } else { "keymux" }
            ));
            if board_wins {
                writes.push((outline, board_text));
                let want = if entry.op == Op::Put {
                    Want::Put(entry.text.clone())
                } else {
                    Want::Delete
                };
                self.pulled
                    .insert(entry.strokes.clone(), (want, Instant::now()));
            }
        }
        state::log(&self.setup.state_dir, &log, &self.setup.owner);
        if writes.is_empty() {
            return 0;
        }
        let Some(path) = userdict::path_for(&source.roots) else {
            return 0;
        };
        match userdict::write(&path, &writes, &stamp, &self.setup.owner) {
            Ok(backup) => {
                if let Some(backup) = backup {
                    info!(
                        "lykboard {}: {} backed up to {}",
                        self.setup.serial,
                        path.display(),
                        backup.display()
                    );
                }
                writes.len()
            }
            Err(e) => {
                warn!(
                    "lykboard {}: board entries not written: {e}",
                    self.setup.serial
                );
                self.pulled.clear();
                0
            }
        }
    }

    // ---- full push

    /// Pack the dictionary; once packed, it is compared with the board's (equal: taken as the
    /// base, nothing pushed) and pushed otherwise.
    fn start_push(&mut self, dict: &Dictionary) {
        if self.push_retry.is_some_and(|at| Instant::now() < at) {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        if !self.jobs.have().1 {
            self.show_dict(
                "the board's dictionary is not one keymux knows: a full push needs steno-dict-pack and lykboard-calib",
            );
            warn!(
                "lykboard {}: the board's dictionary needs a full push, but steno-dict-pack is not found",
                self.setup.serial
            );
            self.push_retry = Some(Instant::now() + self.timing.retry);
            return;
        }
        let snapshot = dictsync::snapshot_of(dict);
        let version = now32();
        match self.jobs.pack(&source, version) {
            Ok((job, image)) => {
                info!(
                    "lykboard {}: packing the dictionary ({} outlines, version {version})",
                    self.setup.serial,
                    snapshot.len()
                );
                self.show_dict("packing");
                self.push = Some(PushRun {
                    stage: PushStage::Packing(job),
                    image,
                    version,
                    snapshot,
                });
            }
            Err(e) => {
                warn!(
                    "lykboard {}: cannot run steno-dict-pack: {e}",
                    self.setup.serial
                );
                self.push_retry = Some(Instant::now() + self.timing.retry);
            }
        }
    }

    fn advance_push(&mut self) -> Result<(), LinkError> {
        let Some(mut run) = self.push.take() else {
            return Ok(());
        };
        let next = match &mut run.stage {
            PushStage::Packing(job) => match job.poll() {
                None => None,
                Some(outcome) if !outcome.ok => {
                    warn!(
                        "lykboard {}: packing failed: {}",
                        self.setup.serial,
                        last_line(&outcome.output)
                    );
                    self.push_failed(&run);
                    return Ok(());
                }
                Some(_) => match self.packed(&run)? {
                    Some(stage) => Some(stage),
                    None => return Ok(()),
                },
            },
            PushStage::Pushing(job, seq_before) => match job.poll() {
                None => None,
                Some(outcome) if !outcome.ok => {
                    warn!(
                        "lykboard {}: the full push failed: {}",
                        self.setup.serial,
                        last_line(&outcome.output)
                    );
                    self.push_failed(&run);
                    return Ok(());
                }
                Some(_) => {
                    info!(
                        "lykboard {}: dictionary pushed; waiting for the brain",
                        self.setup.serial
                    );
                    Some(PushStage::Coming {
                        since: Instant::now(),
                        asked: None,
                        seq_before: *seq_before,
                    })
                }
            },
            PushStage::Coming {
                since,
                asked,
                seq_before,
            } => {
                if !asked.is_some_and(|at| at.elapsed() < self.timing.beat) {
                    *asked = Some(Instant::now());
                    let back = match self.link.request(&wire::brain_status()) {
                        Ok(answer) => wire::BrainStatus::decode(&answer).is_some_and(|b| {
                            b.flags & wire::BrainStatus::UP != 0 && b.dict_version == run.version
                        }),
                        Err(LinkError::Io(e)) => return Err(LinkError::Io(e)),
                        Err(_) => false,
                    };
                    if back {
                        let seq_before = *seq_before;
                        return self.pushed(run, seq_before);
                    }
                    if since.elapsed() > Duration::from_secs(120) {
                        warn!(
                            "lykboard {}: the brain did not come back with the new dictionary",
                            self.setup.serial
                        );
                        self.push_failed(&run);
                        return Ok(());
                    }
                }
                None
            }
        };
        if let Some(stage) = next {
            run.stage = stage;
        }
        self.push = Some(run);
        Ok(())
    }

    fn push_failed(&mut self, run: &PushRun) {
        let _ = std::fs::remove_file(&run.image);
        self.push_retry = Some(Instant::now() + self.timing.retry);
        self.show_dict("full push failed; tried again in a minute");
        self.dict_dirty = true;
    }

    /// The image is packed: the same as the board's is taken as the base, else it is pushed.
    /// `None` when the run is over.
    fn packed(&mut self, run: &PushRun) -> Result<Option<PushStage>, LinkError> {
        let Some((crc, length)) = read_header(&run.image) else {
            warn!(
                "lykboard {}: steno-dict-pack made no dictionary image",
                self.setup.serial
            );
            self.push_failed(run);
            return Ok(None);
        };
        let board_status = self.dict_status()?;
        if crc == board_status.main_crc && board_status.flags & wire::DictStatus::MAIN_LOADED != 0 {
            info!(
                "lykboard {}: the board's dictionary is the one keymux would push: taken as the base, no push",
                self.setup.serial
            );
            let _ = std::fs::remove_file(&run.image);
            // Its overlay is read whole next: none of it is known yet
            self.set_base(
                Base {
                    crc,
                    version: board_status.main_version,
                    length,
                },
                &run.snapshot,
                DictState::default(),
            );
            self.dict_dirty = true;
            return Ok(None);
        }
        if !self.jobs.have().0 {
            warn!(
                "lykboard {}: the board's dictionary differs from keymux's, and lykboard-calib is not found to push it",
                self.setup.serial
            );
            self.push_failed(run);
            return Ok(None);
        }
        info!(
            "lykboard {}: full dictionary push started (version {}); strokes go through keymux meanwhile",
            self.setup.serial, run.version
        );
        self.show_dict("full push running");
        match self.jobs.push(&run.image, run.version) {
            Ok(job) => Ok(Some(PushStage::Pushing(job, board_status.seq))),
            Err(e) => {
                warn!(
                    "lykboard {}: cannot run lykboard-calib: {e}",
                    self.setup.serial
                );
                self.push_failed(run);
                Ok(None)
            }
        }
    }

    fn set_base(&mut self, base: Base, snapshot: &Snapshot, mut dict: DictState) {
        if let Err(e) = state::save_snapshot(
            &self.setup.state_dir,
            &self.setup.serial,
            snapshot,
            &self.setup.owner,
        ) {
            warn!(
                "lykboard {}: cannot save the dictionary snapshot: {e}",
                self.setup.serial
            );
        }
        self.snapshot = Some(snapshot.clone());
        dict.base = base;
        self.board().dict = Some(dict);
        self.save();
    }

    /// The brain is back with the pushed dictionary: clear the overlay (pulling what the board
    /// made meanwhile first), and take the image as the base.
    fn pushed(&mut self, run: PushRun, seq_before: u32) -> Result<(), LinkError> {
        let _ = std::fs::remove_file(&run.image);
        let id = self.link.id();
        let cleared = match self.link.request(&wire::dict_clear(id, seq_before)) {
            Ok(answer) => wire::dict_cleared(&answer),
            Err(LinkError::Status(status::BRAIN, wire::brain_code::CONFLICT)) => {
                // A board edit during the push: pull it, then clear anyway
                let known = self.board().dict.clone().unwrap_or_default();
                if let (Ok(listed), Some(dict)) = (self.list_overlay(), self.dict.clone()) {
                    self.pull(&dict, &known, &listed);
                }
                let id = self.link.id();
                wire::dict_cleared(&self.link.request(&wire::dict_clear(id, 0))?)
            }
            Err(e) => return Err(e),
        };
        let board_status = self.dict_status()?;
        self.set_base(
            Base {
                crc: board_status.main_crc,
                version: board_status.main_version,
                length: board_status.main_length,
            },
            &run.snapshot,
            DictState {
                last_seq: cleared.unwrap_or(board_status.seq),
                generation: board_status.generation,
                synced: state::now_unix(),
                ..DictState::default()
            },
        );
        info!(
            "lykboard {}: full push done (version {}, {} outlines); overlay cleared",
            self.setup.serial,
            run.version,
            run.snapshot.len()
        );
        // What changed during the push goes into the overlay now
        self.dict_dirty = true;
        Ok(())
    }
}

/// The CRC and length a packed image's header gives (words 17 and 16).
fn read_header(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut head = [0u8; 72];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head[..4] != b"SDCT" {
        return None;
    }
    let word = |i: usize| {
        u32::from_le_bytes([
            head[4 * i],
            head[4 * i + 1],
            head[4 * i + 2],
            head[4 * i + 3],
        ])
    };
    Some((word(17), word(16)))
}

/// The newest change time of the dictionary files, unix seconds.
fn newest_mtime(roots: &[PathBuf]) -> u32 {
    let skip = PathBuf::from("/nonexistent");
    crate::steno::source::expand(roots, &skip)
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX))
        .max()
        .unwrap_or(0)
}

/// The last line of a tool's output that says something.
fn last_line(output: &str) -> String {
    output
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .trim()
        .to_string()
}

/// How many changes `lykboard-calib config apply` wrote: its `N changes written` line, 0 for
/// `nothing to change`.
fn changes_written(output: &str) -> usize {
    output
        .lines()
        .find_map(|l| {
            l.split_once(" changes written")
                .and_then(|(n, _)| n.trim().parse().ok())
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tools_output_is_read_for_counts() {
        assert_eq!(
            changes_written("note: x\n3 changes written (RAM only)\nslot 1 saved"),
            3
        );
        assert_eq!(changes_written("nothing to change on the board\n"), 0);
        assert_eq!(
            last_line("a\nerror: no lykboard found\n\n"),
            "error: no lykboard found"
        );
    }
}
