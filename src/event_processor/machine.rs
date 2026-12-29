//! A steno machine on Plover HID (see [`crate::plover_hid`]), on a thread of its own.
//!
//! The thread reads the machine's hidraw node, hands the keys of each report to the engine of
//! one steno layer (the config's `plover_hid`), and types what comes out on a virtual keyboard
//! of its own.
//!
//! The engine is built from the layer's config exactly as a keyboard's is, writes to the same
//! history as the user's keyboards (so a word typed on either is undone and spaced from the
//! other) and loads the same shared copy of the dictionaries. The machine is always in steno:
//! it has no layers, sends only steno keys, and a stroke that asks to leave the layer
//! (`{:engine:toggle}`) has nothing to leave. Game mode stops it when the layer is
//! `disabled_in_game_mode`.

use super::control::{Controlled, Doorbell, Signal};
use super::keymap::steno_result;
use super::output::{self, Pacer, Unicode};
use super::ProcessResult;
use crate::config::Config;
use crate::keycode::KeyCode;
use crate::plover_hid::{self, KeyMap};
use crate::steno::journal;
use crate::steno::layout::Layout;
use crate::steno::lookup::LookupInput;
use crate::steno::overlay::OverlayHub;
use crate::steno::run_control::Runtime;
use crate::steno::{setup, StenoEngine};
use anyhow::{anyhow, Context, Result};
use evdev::{AttributeSet, Key};
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tracing::{debug, error, info};

/// One machine's steno: the layer's engine and the machine's keys onto the layer's keys.
pub struct Machine {
    engine: StenoEngine,
    keys: KeyMap,
    /// The steno layer, by name: what the overlay is told is up while the machine strokes
    layer: String,
    game_mode: bool,
    hub: &'static OverlayHub,
}

impl Machine {
    /// The machine of user `user_id`'s config: the engine of its `plover_hid` layer.
    pub fn from_config(config: &Config, config_path: &Path, user_id: u32) -> Result<Self> {
        let (layer, layer_config, steno) = config
            .plover_hid_layer()
            .context("plover_hid: there is no steno layer for the strokes to go to")?;
        let config_dir = config_path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        setup::prepare_dir(&config_dir);
        let home = crate::get_user_home_dir(user_id).ok();
        let history = journal::for_user(user_id);
        let runtime = Runtime::for_user(config, &config_dir, user_id);
        let mut engine = StenoEngine::from_config_with(
            steno,
            layer_config.disabled_in_game_mode,
            &config_dir,
            home.as_deref(),
            &history,
            &layer.0,
            runtime,
        )?;
        let overlay = &config.overlay;
        engine.set_preview(overlay.enabled && overlay.tape && overlay.preview);
        let layout = Layout::plover_with_joins(&steno.extra_keys, &steno.join_keys)
            .map_err(|errors| anyhow!(errors.join("; ")))?;
        let keys = KeyMap::new(&layout, &config.plover_hid.keys)
            .map_err(|errors| anyhow!(errors.join("; ")))?;
        Ok(Self::new(engine, keys, &layer.0))
    }

    /// A machine striking `engine`'s layer, named `layer`.
    pub fn new(mut engine: StenoEngine, keys: KeyMap, layer: &str) -> Self {
        engine.enter();
        Self {
            engine,
            keys,
            layer: layer.to_string(),
            game_mode: false,
            hub: OverlayHub::global(),
        }
    }

    /// Publish to `hub` instead of the daemon's.
    #[cfg(test)]
    pub(crate) const fn set_hub(&mut self, hub: &'static OverlayHub) {
        self.hub = hub;
        self.engine.set_hub(hub);
    }

    #[cfg(test)]
    pub(crate) const fn engine(&mut self) -> &mut StenoEngine {
        &mut self.engine
    }

    /// Game mode stops the machine while the layer is `disabled_in_game_mode`.
    const fn stopped(&self) -> bool {
        self.game_mode && self.engine.disabled_in_game_mode
    }

    /// One report from the machine, read at `now`. What to type, if a stroke finished.
    pub fn report(&mut self, report: &[u8], now: Instant) -> ProcessResult {
        let Some(down) = plover_hid::parse_report(report) else {
            return ProcessResult::None;
        };
        if self.stopped() {
            return ProcessResult::None;
        }
        let bits = self.keys.stroke_bits(down);
        if bits != 0 {
            // The overlay follows whatever was touched last, as it does for keyboards
            self.hub.set_layer(Some(&self.layer));
            self.hub.set_notation(self.engine.notation_source());
        }
        let output = self.engine.machine_keys(bits, now);
        self.take_leave_request();
        steno_result(output)
    }

    /// Work that comes due with no report: dictionaries that arrived, a plugin's late reading,
    /// the next repeat of a held stroke.
    pub fn tick(&mut self, now: Instant) -> ProcessResult {
        let output = self.engine.tick(now);
        self.take_leave_request();
        steno_result(output)
    }

    /// When [`Self::tick`] next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.engine.next_deadline()
    }

    /// Game mode went on or off. On, with the layer `disabled_in_game_mode`, a stroke in
    /// progress is let go (its keys type nothing when they come up), as it is on a keyboard.
    pub fn set_game_mode(&mut self, active: bool) {
        self.game_mode = active;
        if self.stopped() {
            self.engine.discard_chord();
        }
    }

    /// The machine is gone: a stroke in progress is let go, so the overlay lights no key.
    pub fn let_go(&mut self) {
        self.engine.discard_chord();
    }

    /// `{:engine:toggle}` and `{:engine:suspend}` leave a keyboard's steno layer; the machine
    /// has no other layer, so the request is dropped and its strokes keep going to steno.
    fn take_leave_request(&mut self) {
        if self.engine.take_leave_request() {
            debug!(
                "a Plover HID stroke asked to leave steno layer \"{}\"; a machine has no other layer",
                self.layer
            );
        }
    }
}

impl Machine {
    /// What a lykboard's brain typed for a stroke, on the overlay as this layer's own strokes
    /// are. Nothing is typed or translated, and the engine's history is left alone.
    pub fn show_board_stroke(&mut self, echo: &crate::lykboard::wire::Echo) {
        self.show_layer(true);
        self.engine
            .show_board_stroke(echo.bits, echo.backspaces, &echo.text, echo.combo);
    }

    /// Whether `text` is just the keys of `bits` (see [`StenoEngine::is_raw_stroke`]).
    #[must_use]
    pub fn is_raw_stroke(&self, bits: u32, text: &str) -> bool {
        self.engine.is_raw_stroke(bits, text)
    }

    /// What the board's chords are previewed on (see [`StenoEngine::board_preview`]).
    #[must_use]
    pub fn board_preview(
        &self,
    ) -> Option<(
        crate::steno::translate::Translator,
        crate::steno::notation::Notation,
    )> {
        self.engine.board_preview()
    }

    /// A shadow from [`Self::board_preview`] that predates the dictionaries now loaded.
    #[must_use]
    pub fn board_preview_stale(&self, shadow: &crate::steno::translate::Translator) -> bool {
        self.engine.board_preview_stale(shadow)
    }

    /// The board went into its steno profile, or left it.
    pub fn show_layer(&mut self, on: bool) {
        self.hub.set_layer(on.then_some(self.layer.as_str()));
        if on {
            self.hub.set_notation(self.engine.notation_source());
        }
    }

    /// An engine command the board's text made, run as keymux runs its own strokes'.
    pub fn board_command(&mut self, text: &str) {
        self.engine.board_command(text);
    }

    /// Whether a lookup or add window is open.
    pub const fn window_open(&self) -> bool {
        self.engine.lookup_active()
    }

    /// The board's Esc while keymux has its strokes: an open window closes, else the steno
    /// layer's escape.
    pub fn escape(&mut self) {
        if self.engine.lookup_active() {
            self.engine.close_lookup();
        } else {
            self.engine.escape();
        }
    }

    /// Close the lookup or add window, if one is open.
    pub fn close_window(&mut self) {
        self.engine.close_lookup();
    }

    /// A key of the board keymux grabbed while a window is open.
    pub fn window_key_event(&mut self, input: &mut LookupInput, key: KeyCode, pressed: bool) {
        self.engine.window_key_event(input, key, pressed);
    }

    /// The keys held on the board, for `{:tape:peek}`.
    pub fn board_peek(&mut self, chord: u32) {
        self.engine.board_peek(chord);
    }

    /// One whole stroke, `bits` in the layer's stroke bits (a lykboard hands its strokes over
    /// whole): its keys go down and come up. What to type.
    pub fn strike(&mut self, bits: u32, now: Instant) -> ProcessResult {
        if self.stopped() || bits == 0 {
            return ProcessResult::None;
        }
        self.hub.set_layer(Some(&self.layer));
        self.hub.set_notation(self.engine.notation_source());
        let _ = self.engine.machine_keys(bits, now);
        let output = self.engine.machine_keys(0, now);
        self.take_leave_request();
        steno_result(output)
    }
}

/// Types strokes that come whole from somewhere else (a lykboard's handed-off strokes during a
/// full dictionary push) through the user's steno layer, on a virtual keyboard of its own.
pub struct StrokeTyper {
    machine: Machine,
    device: evdev::uinput::VirtualDevice,
    pacer: Pacer,
    helper: crate::unicode::UserHelper,
    mode: crate::config::UnicodeOutput,
}

impl StrokeTyper {
    /// The typer of user `user_id`'s steno layer (the one Plover HID strokes go to), its
    /// virtual keyboard named `name`.
    pub fn new(config: &Config, config_path: &Path, user_id: u32, name: &str) -> Result<Self> {
        let machine = Machine::from_config(config, config_path, user_id)?;
        let mut keys = AttributeSet::<Key>::new();
        for key in KeyCode::ALL {
            keys.insert(Key::new(key.code()));
        }
        let (device, budget) = super::build_virtual_device(&keys, name)?;
        Ok(Self {
            machine,
            device,
            pacer: Pacer::with_budget(budget),
            helper: crate::unicode::UserHelper(user_id),
            mode: config.unicode_output,
        })
    }

    /// The machine behind the typer, for what only shows.
    pub const fn machine(&mut self) -> &mut Machine {
        &mut self.machine
    }

    /// Translate and type one stroke.
    pub fn strike(&mut self, bits: u32) -> io::Result<()> {
        let result = self.machine.strike(bits, Instant::now());
        let unicode = Unicode {
            mode: self.mode,
            helper: Some(&self.helper),
        };
        output::emit_result(&mut self.device, &mut self.pacer, unicode, result)
    }

    /// The engine's timed work (dictionaries that arrived, a plugin's late reading).
    pub fn tick(&mut self) -> io::Result<()> {
        let result = self.machine.tick(Instant::now());
        let unicode = Unicode {
            mode: self.mode,
            helper: Some(&self.helper),
        };
        output::emit_result(&mut self.device, &mut self.pacer, unicode, result)
    }
}

/// Run one machine until it is unplugged or the daemon says stop. `path` is its hidraw node,
/// `name` the name it gives.
pub fn run_machine(
    path: &Path,
    name: &str,
    config: &Config,
    config_path: &Path,
    user_id: u32,
    control: &Controlled,
) {
    crate::realtime::tune_key_thread();
    match run_machine_loop(path, name, config, config_path, user_id, control) {
        Ok(()) => info!("Plover HID machine {} ({}) stopped", name, path.display()),
        Err(e) => error!("Plover HID machine {} ({}): {:#}", name, path.display(), e),
    }
}

fn run_machine_loop(
    path: &Path,
    name: &str,
    config: &Config,
    config_path: &Path,
    user_id: u32,
    control: &Controlled,
) -> Result<()> {
    let mut machine = Machine::from_config(config, config_path, user_id)?;
    let mut node = Node::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    // Every key keymux knows: a dictionary entry can press any of them
    let mut keys = AttributeSet::<Key>::new();
    for key in KeyCode::ALL {
        keys.insert(Key::new(key.code()));
    }
    let (mut virtual_device, budget) =
        super::build_virtual_device(&keys, &format!("Plover HID {name}"))?;
    let mut pacer = Pacer::with_budget(budget);
    let helper = crate::unicode::UserHelper(user_id);
    let unicode = Unicode {
        mode: config.unicode_output,
        helper: Some(&helper),
    };
    info!(
        "Plover HID machine {} ({}) strokes to steno layer \"{}\" (user {})",
        name,
        path.display(),
        machine.layer,
        user_id
    );
    loop {
        while let Some(signal) = control.take() {
            match signal {
                Signal::Shutdown => {
                    machine.let_go();
                    return Ok(());
                }
                Signal::GameMode(active) => machine.set_game_mode(active),
                Signal::SaveStats => {}
            }
        }
        match node.read() {
            Next::Report(report) => {
                let result = machine.report(report, Instant::now());
                output::emit_result(&mut virtual_device, &mut pacer, unicode, result)?;
            }
            Next::Nothing => {
                let result = machine.tick(Instant::now());
                output::emit_result(&mut virtual_device, &mut pacer, unicode, result)?;
                if !node.wait(machine.next_deadline(), control.bell()) {
                    machine.let_go();
                    return Ok(());
                }
            }
            Next::Gone(why) => {
                machine.let_go();
                info!("Plover HID machine {} gone: {}", path.display(), why);
                return Ok(());
            }
        }
    }
}

/// What reading a machine's node found.
pub enum Next<'a> {
    /// One report (a hidraw read is one report, the report ID first)
    Report(&'a [u8]),
    /// Nothing is waiting
    Nothing,
    /// The node is gone: the machine was unplugged
    Gone(io::Error),
}

/// A machine's hidraw node, read without blocking.
pub struct Node {
    file: File,
    /// The bitmap report is 9 bytes; room for any other report the device sends
    buffer: [u8; 64],
}

impl Node {
    /// Open `path` to read. Read only: a machine is told nothing, and another reader (Plover, a
    /// tool that shows the keys) can open the node too.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self {
            file,
            buffer: [0; 64],
        })
    }

    /// A node on `file` (opened non-blocking), for tests that feed it from a socket.
    #[cfg(test)]
    pub(crate) const fn from_file(file: File) -> Self {
        Self {
            file,
            buffer: [0; 64],
        }
    }

    /// The next report, if one is waiting.
    pub fn read(&mut self) -> Next<'_> {
        loop {
            match self.file.read(&mut self.buffer) {
                Ok(0) => {
                    return Next::Gone(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the node closed",
                    ))
                }
                Ok(n) => return Next::Report(&self.buffer[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Next::Nothing,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Unplugged: hidraw answers a reader of a node that is gone with EIO (or ENODEV)
                Err(e) => return Next::Gone(e),
            }
        }
    }

    /// Sleep until a report is waiting, `deadline` comes, or `bell` rings. False when the node
    /// hung up: the machine is gone.
    pub fn wait(&self, deadline: Option<Instant>, bell: &Doorbell) -> bool {
        let timeout = deadline.map(|at| {
            let wait = at.saturating_duration_since(Instant::now());
            libc::timespec {
                tv_sec: libc::time_t::try_from(wait.as_secs()).unwrap_or(libc::time_t::MAX),
                tv_nsec: libc::c_long::from(wait.subsec_nanos()),
            }
        });
        let mut fds = [
            libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: bell.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` is two valid, initialized entries, and 2 says so; the timeout is a valid
        // timespec or null (no deadline), and no signal mask is changed
        unsafe {
            libc::ppoll(
                fds.as_mut_ptr(),
                2,
                timeout
                    .as_ref()
                    .map_or(std::ptr::null(), std::ptr::from_ref),
                std::ptr::null(),
            )
        };
        if fds[1].revents & libc::POLLIN != 0 {
            bell.silence();
        }
        let hung_up = fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0;
        !(hung_up && fds[0].revents & libc::POLLIN == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plover_hid::{encode_report, key_index};
    use crate::steno::dict::Dictionary;
    use crate::steno::translate::StenoOutput;
    use std::collections::{BTreeMap, HashMap};
    use std::time::Duration;

    fn machine(json: &str) -> Machine {
        let mut dict = Dictionary::default();
        dict.merge_json(json, &Layout::plover()).unwrap();
        let engine = StenoEngine::for_tests(dict, &HashMap::new());
        let keys = KeyMap::new(&Layout::plover(), &BTreeMap::new()).unwrap();
        let mut machine = Machine::new(engine, keys, "steno");
        machine.set_hub(Box::leak(Box::default()));
        machine
    }

    /// The report with the machine keys `names` down.
    fn down(names: &[&str]) -> [u8; 9] {
        encode_report(
            names
                .iter()
                .fold(0, |bits, name| bits | 1 << key_index(name).unwrap()),
        )
    }

    fn typed(result: &ProcessResult) -> Option<&str> {
        match result {
            ProcessResult::TypeString(text) => Some(text),
            _ => None,
        }
    }

    #[test]
    fn what_a_boards_stroke_typed_shows_on_the_overlay_and_types_nothing() {
        use crate::lykboard::wire::Echo;
        let mut machine = machine(r#"{"KAT": "cat"}"#);
        let hub: &'static OverlayHub = Box::leak(Box::default());
        machine.set_hub(hub);
        let layout = Layout::plover();
        let kat = layout.parse_stroke("KAT").unwrap();
        let undo = layout.parse_stroke("*").unwrap();
        let echo = |bits, backspaces, text: &str| Echo {
            bits,
            backspaces,
            text: text.into(),
            ..Echo::default()
        };
        machine.show_board_stroke(&echo(kat, 0, " cat"));
        let shown = hub.snapshot();
        assert_eq!(shown.tape.back().unwrap().stroke, kat);
        assert_eq!(shown.tape.back().unwrap().text, "\" cat\"");
        assert!(!shown.tape.back().unwrap().unmatched);
        machine.show_board_stroke(&echo(undo, 4, ""));
        let shown = hub.snapshot();
        assert_eq!(shown.tape.len(), 2);
        assert_eq!(shown.tape.back().unwrap().text, "-4 \"\"");
        // The undone characters are greyed on the first line
        assert_eq!(shown.tape.front().unwrap().gone, [[0, 4]]);
        // A stroke the brain had no translation for is typed as itself
        let miss = layout.parse_stroke("TKOG").unwrap();
        let raw = format!("{} ", layout.render_raw_stroke(miss));
        machine.show_board_stroke(&echo(miss, 0, &raw));
        assert!(hub.snapshot().tape.back().unwrap().unmatched);
        machine.board_command("overlay_control:tape:clear");
        assert!(hub.snapshot().tape.is_empty());
    }

    #[test]
    fn a_stroke_is_sent_when_every_key_is_up_and_only_then() {
        let mut machine = machine(r#"{"KAT": "cat"}"#);
        let now = Instant::now();
        // K down, A joins, T joins: each report is the whole hand
        for keys in [&["K-"][..], &["K-", "A-"], &["K-", "A-", "-T"]] {
            assert_eq!(machine.report(&down(keys), now), ProcessResult::None);
        }
        // Letting go one at a time sends nothing until the last is up
        assert_eq!(
            machine.report(&down(&["A-", "-T"]), now),
            ProcessResult::None
        );
        assert_eq!(machine.report(&down(&["-T"]), now), ProcessResult::None);
        let sent = machine.report(&down(&[]), now);
        assert_eq!(typed(&sent), Some("cat"));
        // Another all-up report sends nothing again
        assert_eq!(machine.report(&down(&[]), now), ProcessResult::None);
    }

    #[test]
    fn overlapping_presses_make_one_stroke_and_a_key_pressed_again_joins_it() {
        let mut machine = machine(r#"{"KAT": "cat", "KA": "ka", "T": "t"}"#);
        let now = Instant::now();
        let _ = machine.report(&down(&["K-"]), now);
        let _ = machine.report(&down(&["K-", "A-"]), now);
        // K lets go before T lands: still one stroke, the union of every key that was down
        let _ = machine.report(&down(&["A-"]), now);
        let _ = machine.report(&down(&["A-", "-T"]), now);
        let sent = machine.report(&down(&[]), now);
        assert_eq!(typed(&sent), Some("cat"));
    }

    #[test]
    fn a_report_that_lifts_one_key_and_lands_another_never_splits_the_stroke() {
        let mut machine = machine(r#"{"KAT": "cat", "K": "k", "AT": "at"}"#);
        let now = Instant::now();
        let _ = machine.report(&down(&["K-"]), now);
        // K up and A, T down in the same report: pressed first, so the stroke goes on
        assert_eq!(
            machine.report(&down(&["A-", "-T"]), now),
            ProcessResult::None
        );
        let sent = machine.report(&down(&[]), now);
        assert_eq!(typed(&sent), Some("cat"));
    }

    #[test]
    fn both_s_keys_and_every_star_are_one_key() {
        let mut machine = machine(r#"{"S": "is", "*": "=undo"}"#);
        let now = Instant::now();
        let _ = machine.report(&down(&["S1-"]), now);
        let _ = machine.report(&down(&["S1-", "S2-"]), now);
        // S1- up with S2- still down: S- is still held, nothing is sent
        assert_eq!(machine.report(&down(&["S2-"]), now), ProcessResult::None);
        let sent = machine.report(&down(&[]), now);
        assert_eq!(typed(&sent), Some("is"));
        // *3, the extra star, is the undo stroke
        let _ = machine.report(&down(&["*3"]), now);
        let undone = machine.report(&down(&[]), now);
        assert!(
            matches!(&undone, ProcessResult::Retype { backspaces, text } if *backspaces == 2 && text.is_empty()),
            "{undone:?}"
        );
    }

    #[test]
    fn other_reports_and_unmapped_keys_do_nothing() {
        let mut machine = machine(r#"{"KAT": "cat"}"#);
        let now = Instant::now();
        assert_eq!(
            machine.report(&[0x01, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0], now),
            ProcessResult::None
        );
        // X1 is no steno key by default: down and up, no stroke
        let _ = machine.report(&down(&["X1"]), now);
        assert_eq!(machine.report(&down(&[]), now), ProcessResult::None);
    }

    #[test]
    fn a_machine_stroke_types_what_the_same_keyboard_stroke_types() {
        let json = r#"{"KAT": "cat", "TKOG": "dog", "KAT/TKOG": "catdog", "-S": "{^s}"}"#;
        let mut keyboard = {
            let mut dict = Dictionary::default();
            dict.merge_json(json, &Layout::plover()).unwrap();
            StenoEngine::for_tests(dict, &HashMap::new())
        };
        keyboard.set_hub(Box::leak(Box::default()));
        let mut machine = machine(json);
        let layout = Layout::plover();
        let now = Instant::now();
        for (stroke, keys) in [
            ("KAT", &["K-", "A-", "-T"][..]),
            ("TKOG", &["T-", "K-", "O-", "-G"]),
            ("-S", &["-S"]),
            ("*", &["*1"]),
            ("*", &["*2"]),
            ("KAT", &["K-", "A-", "-T"]),
        ] {
            // The keyboard: the stroke's keys down and up on the qwerty layout
            let bits = layout.parse_stroke(stroke).unwrap();
            let physical: Vec<KeyCode> = (0..32)
                .filter(|bit| bits & (1 << bit) != 0)
                .map(|bit| {
                    *keyboard
                        .key_map()
                        .iter()
                        .find(|(_, b)| **b == 1 << bit)
                        .unwrap()
                        .0
                })
                .collect();
            for key in &physical {
                keyboard.press(*key, now);
            }
            let mut from_keyboard = None;
            for key in &physical {
                from_keyboard = keyboard.release_at(*key, now).or(from_keyboard);
            }
            // The machine: the same keys in one report, then all up
            let _ = machine.report(&down(keys), now);
            let from_machine = machine.report(&down(&[]), now);
            assert_eq!(
                from_machine,
                steno_result(from_keyboard.clone()),
                "stroke {stroke}"
            );
            assert!(
                matches!(
                    from_keyboard,
                    Some(StenoOutput::Type(_) | StenoOutput::Retype { .. })
                ),
                "stroke {stroke} typed nothing"
            );
        }
    }

    #[test]
    fn a_held_stroke_repeats_from_the_machine_too() {
        let mut machine = machine(r#"{"TP-R": "for"}"#);
        let start = Instant::now();
        let ms = Duration::from_millis;
        let keys = ["T-", "P-", "-R"];
        let _ = machine.report(&down(&keys), start);
        let first = machine.report(&down(&[]), start + ms(30));
        assert!(typed(&first).is_some());
        // Down again within the double tap window, and held
        let _ = machine.report(&down(&keys), start + ms(150));
        let deadline = machine.next_deadline().expect("a repeat is armed");
        let repeat = machine.tick(deadline);
        assert!(typed(&repeat).is_some(), "{repeat:?}");
        // Letting go after a repeat sends nothing more
        assert_eq!(
            machine.report(&down(&[]), deadline + ms(10)),
            ProcessResult::None
        );
    }

    #[test]
    fn game_mode_lets_go_of_the_stroke_and_stops_the_machine() {
        let mut machine = machine(r#"{"KAT": "cat", "-T": "t"}"#);
        let now = Instant::now();
        // The test engine is disabled_in_game_mode
        let _ = machine.report(&down(&["K-", "A-"]), now);
        machine.set_game_mode(true);
        assert_eq!(
            machine.report(&down(&["K-", "A-", "-T"]), now),
            ProcessResult::None
        );
        assert_eq!(machine.report(&down(&[]), now), ProcessResult::None);
        machine.set_game_mode(false);
        let _ = machine.report(&down(&["-T"]), now);
        let sent = machine.report(&down(&[]), now);
        assert_eq!(typed(&sent), Some("t"));
    }

    /// A real Plover HID device, found in sysfs by its descriptor and read through its hidraw
    /// node, strikes `KAT` and the machine types "cat". Start the test, then within 20 seconds
    /// run `tools/fake-plover-hid.py KAT` (and `sudo chmod a+r` the node it makes) or strike
    /// KAT on a machine you can read: `cargo test --lib live_plover_hid -- --ignored`.
    #[test]
    #[ignore = "needs a Plover HID device striking KAT"]
    fn live_plover_hid_device_strikes_kat() {
        let deadline = Instant::now() + Duration::from_secs(20);
        let found = loop {
            if let Some(found) = plover_hid::find().into_iter().next() {
                break found;
            }
            assert!(Instant::now() < deadline, "no Plover HID device appeared");
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut node = loop {
            match Node::open(&found.node) {
                Ok(node) => break node,
                Err(e) => assert!(
                    Instant::now() < deadline,
                    "cannot open {}: {e}",
                    found.node.display()
                ),
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let (_control, controlled) = super::super::control::channel().unwrap();
        let mut machine = machine(r#"{"KAT": "cat"}"#);
        let mut reports = 0;
        loop {
            match node.read() {
                Next::Report(report) => {
                    reports += 1;
                    let result = machine.report(report, Instant::now());
                    if let Some(text) = typed(&result) {
                        assert_eq!(text, "cat", "after {reports} reports");
                        return;
                    }
                }
                Next::Nothing => {
                    assert!(Instant::now() < deadline, "no KAT in {reports} reports");
                    assert!(node.wait(Some(deadline), controlled.bell()), "hung up");
                }
                Next::Gone(e) => panic!("the device went away after {reports} reports: {e}"),
            }
        }
    }

    #[test]
    fn keys_held_through_a_let_go_stroke_stay_out_until_they_come_up() {
        let mut machine = machine(r#"{"KAT": "cat", "-T": "t", "K-T": "kt"}"#);
        let now = Instant::now();
        let _ = machine.report(&down(&["K-", "A-"]), now);
        machine.engine().discard_chord();
        // K is still down from the stroke that was let go; T joins it, and is a stroke alone
        assert!(!machine.engine().chord_in_progress());
        let _ = machine.report(&down(&["K-", "-T"]), now);
        let sent = machine.report(&down(&["K-"]), now);
        assert_eq!(typed(&sent), Some("t"));
        assert!(!machine.engine().chord_in_progress());
        assert_eq!(machine.report(&down(&[]), now), ProcessResult::None);
        // Once up, K counts again
        let _ = machine.report(&down(&["K-", "-T"]), now);
        let sent = machine.report(&down(&[]), now);
        assert_eq!(typed(&sent).map(str::trim), Some("kt"));
    }
}
