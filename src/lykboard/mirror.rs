//! A lykboard's steno keys, live on the overlay.
//!
//! The board mirrors them on its Plover HID interface while its brain translates (tag-team cap `KEYS_MIRROR`, the board's
//! `docs/board-sync.md`), and a thread of keymux's reads them here for the overlay only.
//!
//! Nothing is typed from them: the board types its own strokes, and what a stroke typed comes as
//! its echo (`0x8F`) through the session. While a chord is held keymux previews it (the
//! overlay's dimmed live line, as for its own steno): struck on a shadow of its own translator
//! that follows the board's strokes (their echoes), never typed, and replaced by the board's echo
//! when the stroke ends. Only a board that answered keymux's
//! hello is read this way, and only while it agreed to the mirror; every other keyboard and
//! machine goes through keymux's own engine as ever.

use crate::event_processor::control::{Controlled, Signal};
use crate::event_processor::machine::{Next, Node};
use crate::plover_hid::{self, KeyMap};
use crate::steno::overlay::OverlayHub;
use crate::steno::preview::Previewer;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tracing::{error, info};

/// The chord the board's keys make, as the overlay draws a stroke being written.
///
/// Every key pressed since the hand came down, and the keys down now. When the last key comes up the
/// chord stays lit, whole, until the stroke's echo puts it on the tape.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Chord {
    pub chord: u32,
    pub held: u32,
}

impl Chord {
    /// A report with the layer's stroke bits `down`: the chord to show.
    #[must_use]
    pub const fn report(&mut self, down: u32) -> Self {
        if self.held == 0 && down != 0 {
            // A new stroke
            self.chord = 0;
        }
        self.chord |= down;
        self.held = down;
        *self
    }

    /// The pair as one word, for [`Live`].
    const fn word(self) -> u64 {
        (self.chord as u64) << 32 | self.held as u64
    }
}

/// The keys being held on the board now, shared with the session's echo.
///
/// The echo of a stroke puts it on the tape, which clears the keys shown, and the keys of the next stroke (already
/// coming down) are shown again.
#[derive(Debug, Default)]
pub struct Live(AtomicU64);

impl Live {
    fn set(&self, chord: Chord) {
        self.0.store(chord.word(), Ordering::Release);
    }

    /// The chord in progress, if keys are held.
    #[must_use]
    pub fn held(&self) -> Option<Chord> {
        let word = self.0.load(Ordering::Acquire);
        let chord = Chord {
            chord: (word >> 32) as u32,
            held: word as u32,
        };
        (chord.held != 0).then_some(chord)
    }
}

/// What the overlay is told of one report.
///
/// While the board agreed to the mirror (`active`): the chord, or nothing. Reports while it is off are dropped, and a chord in progress when it
/// goes off is cleared. The chord to preview, when a key went down: what it would type.
pub fn show(
    keys: &KeyMap,
    chord: &mut Chord,
    report: &[u8],
    active: bool,
    hub: &OverlayHub,
    live: &Live,
) -> Option<u32> {
    let down = plover_hid::parse_report(report)?;
    if !active {
        if chord.held != 0 {
            *chord = Chord::default();
            live.set(*chord);
            hub.set_keys(0, 0);
        }
        return None;
    }
    let before = chord.chord;
    let shown = chord.report(keys.stroke_bits(down));
    live.set(shown);
    hub.set_keys(shown.chord, shown.held);
    (shown.held != 0 && shown.chord != before).then_some(shown.chord)
}

/// The preview of the board's chords (see [`crate::steno::preview`]).
///
/// Set while the board mirrors its keys and the overlay's preview is on, its base the shadow translator the session
/// follows the board's strokes on. Shared by the keys' thread (each chord) and the session (the
/// chord again once a stroke's echo moved the shadow on).
pub type Previews = Arc<Mutex<Option<Previewer>>>;

/// Ask `previews` for `chord`'s preview, if an overlay is there to show it.
pub fn ask(previews: &Previews, hub: &OverlayHub, chord: u32) {
    if hub.watched() {
        if let Some(previewer) = crate::lock(previews).as_mut() {
            previewer.request_chord(chord);
        }
    }
}

/// Read the board's Plover HID node `path` until it is unplugged or the session says stop.
///
/// Its keys show on `hub` while `active`. `ready` says the node is open: only then does the
/// session ask the board for the mirror. Runs on a thread of its own, woken by each report, so
/// a key reaches the overlay whatever the session is doing.
#[allow(clippy::too_many_arguments)]
pub fn run(
    path: &Path,
    keys: &KeyMap,
    hub: &OverlayHub,
    control: &Controlled,
    ready: &AtomicBool,
    active: &AtomicBool,
    live: &Live,
    previews: &Previews,
) {
    crate::realtime::tune_key_thread();
    let mut node = match Node::open(path) {
        Ok(node) => node,
        Err(e) => {
            error!("lykboard keys ({}): cannot open it: {e}", path.display());
            return;
        }
    };
    info!(
        "lykboard keys ({}): shown on the overlay while the board mirrors them",
        path.display()
    );
    ready.store(true, Ordering::Release);
    let mut chord = Chord::default();
    loop {
        while let Some(signal) = control.take() {
            if signal == Signal::Shutdown {
                ready.store(false, Ordering::Release);
                return;
            }
        }
        match node.read() {
            Next::Report(report) => {
                let grew = show(
                    keys,
                    &mut chord,
                    report,
                    active.load(Ordering::Acquire),
                    hub,
                    live,
                );
                if let Some(chord) = grew {
                    ask(previews, hub, chord);
                }
            }
            Next::Nothing => {
                if !node.wait(None, control.bell()) {
                    break;
                }
            }
            Next::Gone(why) => {
                info!("lykboard keys ({}) gone: {why}", path.display());
                break;
            }
        }
    }
    ready.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plover_hid::{encode_report, key_index};
    use crate::steno::layout::Layout;
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    fn down(names: &[&str]) -> [u8; 9] {
        encode_report(
            names
                .iter()
                .fold(0, |bits, name| bits | 1 << key_index(name).unwrap()),
        )
    }

    fn lyk() -> (Layout, KeyMap) {
        let layout = Layout::plover_with_joins(&['+', 'ə'], &['+']).unwrap();
        let keys = KeyMap::new(
            &layout,
            &plover_hid::lykboard_keys(&layout, &BTreeMap::new()),
        )
        .unwrap();
        (layout, keys)
    }

    #[test]
    fn each_key_lights_as_it_goes_down_and_the_chord_stays_lit_when_it_is_up() {
        let (layout, keys) = lyk();
        let hub: &'static OverlayHub = Box::leak(Box::default());
        let live = Live::default();
        let mut chord = Chord::default();
        let bits = |s: &str| layout.parse_stroke(s).unwrap();
        let mut see = |names: &[&str]| {
            let _ = show(&keys, &mut chord, &down(names), true, hub, &live);
            let s = hub.snapshot();
            (s.chord, s.held)
        };
        assert_eq!(see(&["K-"]), (bits("K"), bits("K")));
        assert_eq!(see(&["K-", "A-"]), (bits("KA"), bits("KA")));
        assert_eq!(see(&["A-", "-T"]), (bits("KAT"), bits("AT")));
        assert_eq!(live.held().unwrap().chord, bits("KAT"));
        // All up: the stroke stays lit for its echo
        let (chord_up, held_up) = see(&[]);
        assert_eq!(chord_up, bits("KAT"));
        assert_eq!(held_up, 0);
        assert_eq!(live.held(), None);
        // The next stroke starts fresh; the lyk join key arrives as X1
        assert_eq!(see(&["X1"]), (bits("+"), bits("+")));
        assert!(
            hub.snapshot().tape.is_empty(),
            "nothing is translated or typed"
        );
    }

    #[test]
    fn nothing_shows_while_the_mirror_is_off_and_a_chord_is_cleared_when_it_goes_off() {
        let (_, keys) = lyk();
        let hub: &'static OverlayHub = Box::leak(Box::default());
        let live = Live::default();
        let mut chord = Chord::default();
        let _ = show(&keys, &mut chord, &down(&["K-"]), false, hub, &live);
        assert_eq!(hub.snapshot().chord, 0);
        let _ = show(&keys, &mut chord, &down(&["K-"]), true, hub, &live);
        assert_ne!(hub.snapshot().held, 0);
        // The handshake lost mid-chord: the keys go dark, and later reports show nothing
        let _ = show(&keys, &mut chord, &down(&["K-", "A-"]), false, hub, &live);
        let s = hub.snapshot();
        assert_eq!((s.chord, s.held), (0, 0));
        assert_eq!(live.held(), None);
        let _ = show(&keys, &mut chord, &down(&["A-"]), false, hub, &live);
        assert_eq!(hub.snapshot().chord, 0);
    }

    /// From a report landing on the node to the overlay's hub having it, through the reader's
    /// wait (`run`'s loop). Prints the numbers; run by hand with `--ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn measure_report_to_overlay() {
        use std::fs::File;
        use std::os::unix::net::UnixDatagram;
        let (_, keys) = lyk();
        let hub: &'static OverlayHub = Box::leak(Box::default());
        let live = Live::default();
        let (ours, theirs) = UnixDatagram::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let mut node = Node::from_file(File::from(std::os::fd::OwnedFd::from(ours)));
        let (_control, controlled) = crate::event_processor::control::channel().unwrap();
        let reports: Vec<[u8; 9]> = [&["K-"][..], &["K-", "A-"], &["K-", "A-", "-T"], &[]]
            .iter()
            .map(|names| down(names))
            .collect();
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stamps = std::sync::Arc::clone(&sent);
        let writer = std::thread::spawn(move || {
            for _ in 0..250 {
                for report in &reports {
                    std::thread::sleep(Duration::from_millis(2));
                    crate::lock(&stamps).push(Instant::now());
                    theirs.send(report).unwrap();
                }
            }
        });
        let mut chord = Chord::default();
        let mut lags = Vec::new();
        while lags.len() < 1000 {
            match node.read() {
                Next::Report(report) => {
                    let _ = show(&keys, &mut chord, report, true, hub, &live);
                    let at = crate::lock(&sent)[lags.len()];
                    lags.push(at.elapsed());
                }
                Next::Nothing => assert!(node.wait(None, controlled.bell())),
                Next::Gone(e) => panic!("{e}"),
            }
        }
        writer.join().unwrap();
        lags.sort();
        println!(
            "report to overlay hub: median {} us, p99 {} us, max {} us ({} reports)",
            lags[lags.len() / 2].as_micros(),
            lags[lags.len() * 99 / 100].as_micros(),
            lags[lags.len() - 1].as_micros(),
            lags.len()
        );
    }

    /// The protocol keys the board sends for its physical keys (its `steno_common::plover::MAP`,
    /// by key id), for the keys the tests stroke.
    const BOARD_PLOVER: &[(&str, &str)] = &[
        ("R4C2", "S1-"),
        ("R3C3", "T-"),
        ("R4C3", "K-"),
        ("R3C4", "P-"),
        ("R4C4", "W-"),
        ("R3C5", "H-"),
        ("R4C5", "R-"),
        ("T1", "A-"),
        ("T2", "O-"),
        ("T3", "-E"),
        ("T4", "-U"),
        ("R3C7", "*1"),
        ("R4C7", "*2"),
        ("R3C8", "-F"),
        ("R4C8", "-R"),
        ("R3C9", "-P"),
        ("R4C9", "-B"),
        ("R3C10", "-L"),
        ("R4C10", "-G"),
        ("R3C11", "-T"),
        ("R4C11", "-S"),
        ("R3C12", "-D"),
        ("R4C12", "-Z"),
        ("R2C2", "#1"),
        ("R5C2", "#B"),
        ("R3C6", "X1"),
        ("R4C6", "X2"),
        ("R3C2", "X3"),
    ];

    /// The mirror report of the board's physical keys `ids`.
    fn board_keys(ids: &[&str]) -> [u8; 9] {
        let names: Vec<&str> = ids
            .iter()
            .map(|id| BOARD_PLOVER.iter().find(|(k, _)| k == id).unwrap().1)
            .collect();
        down(&names)
    }

    #[test]
    fn the_board_path_draws_the_lyk_outline_keymux_draws_for_the_same_keys() {
        let (layout, keys) = lyk();
        let dir = crate::test_dir::TestDir::new("keymux-lykboard-mirror-notation");
        let file = dir.join(".keymux-notation.json");
        std::fs::write(&file, r#"{"left": {"TPHR": "FL", "TPH": "N"}}"#).unwrap();
        let notation = crate::steno::notation::Notation::load_file(layout.clone(), &file);
        let hub: &'static OverlayHub = Box::leak(Box::default());
        let live = Live::default();
        let mut chord = Chord::default();
        // "flower" on the board: W E R F, the inner left thumb, the outer right thumb, J
        let flower = ["R3C3", "R3C4", "R3C5", "R4C5", "T2", "T4", "R4C8"];
        for n in 1..=flower.len() {
            show(
                &keys,
                &mut chord,
                &board_keys(&flower[..n]),
                true,
                hub,
                &live,
            );
        }
        let shown = hub.snapshot().chord;
        // keymux's own steno of the same keys: the lyk layer's stroke
        let own = layout.parse_stroke("TPHROUR").unwrap();
        assert_eq!(shown, own);
        assert_eq!(notation.render_stroke(shown), notation.render_stroke(own));
        assert_eq!(notation.render_stroke(shown), "FLOUR");
        // The lyk keys Plover HID has no key for: the join key (T or G) and the vowel key (Q)
        let _ = show(&keys, &mut chord, &board_keys(&[]), true, hub, &live);
        show(
            &keys,
            &mut chord,
            &board_keys(&["R3C6", "R3C2", "R4C7"]),
            true,
            hub,
            &live,
        );
        let bit = |name: &str| 1u32 << layout.slot_by_name(name).unwrap();
        assert_eq!(hub.snapshot().chord, bit("+") | bit("ə") | bit("*"));
    }

    /// Wait (a little) for the hub to show a preview with `text` for the chord lit.
    fn preview_shows(hub: &OverlayHub, text: &str) -> Option<Duration> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if hub
                .snapshot()
                .preview
                .is_some_and(|preview| preview.shown() == text)
            {
                return Some(start.elapsed());
            }
            std::thread::sleep(Duration::from_micros(50));
        }
        None
    }

    #[test]
    fn a_chord_held_on_the_board_previews_what_it_would_type_after_the_boards_strokes() {
        use crate::steno::dict::Dictionary;
        use crate::steno::engine::StenoEngine;
        let layout = Layout::plover();
        let mut dict = Dictionary::default();
        dict.merge_json(
            r#"{"KAT": "cat", "KAT/HROG": "catalog", "TKOG": "dog", "HROG": "log"}"#,
            &layout,
        )
        .unwrap();
        let hub: &'static OverlayHub = Box::leak(Box::default());
        let _overlay = hub.watch();
        let mut engine = StenoEngine::for_tests(dict, &std::collections::HashMap::new());
        engine.set_hub(hub);
        assert!(
            engine.board_preview().is_none(),
            "the overlay's preview is off"
        );
        engine.set_preview(true);
        let (mut shadow, notation) = engine.board_preview().unwrap();
        let previews: Previews = Arc::new(Mutex::new(Previewer::spawn(hub)));
        crate::lock(&previews)
            .as_mut()
            .unwrap()
            .set_base(&shadow, &notation);
        let keys = KeyMap::new(&layout, &BTreeMap::new()).unwrap();
        let live = Live::default();
        let mut chord = Chord::default();
        let mut press = |names: &[&str]| {
            if let Some(c) = show(&keys, &mut chord, &down(names), true, hub, &live) {
                ask(&previews, hub, c);
            }
        };
        // K, A, T going down: the preview follows, the whole word at the end
        press(&["K-"]);
        press(&["K-", "A-"]);
        press(&["K-", "A-", "-T"]);
        preview_shows(hub, "cat").expect("the preview of KAT");
        // All up: the chord stays lit, its preview with it, until the board's echo
        press(&[]);
        assert_eq!(hub.snapshot().preview.unwrap().shown(), "cat");
        let kat = layout.parse_stroke("KAT").unwrap();
        hub.push_stroke(kat, "cat".into(), false);
        assert!(
            hub.snapshot().preview.is_none(),
            "the tape has the truth now"
        );
        // The board typed KAT: the shadow follows it, and HROG now previews as the outline's word
        let _ = shadow.stroke(kat);
        press(&["H-"]);
        press(&["H-", "R-", "O-", "-G"]);
        preview_shows(hub, "catalog").expect("the second stroke of KAT/HROG");
        // Nothing of the user's own history changed: a fresh engine translator previews HROG alone
        assert_eq!(
            engine
                .board_preview()
                .unwrap()
                .0
                .preview(layout.parse_stroke("HROG").unwrap())
                .text,
            "log"
        );
    }
}
