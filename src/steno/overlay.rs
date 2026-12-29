//! What the on-screen overlay shows: the steno layer that is on, the keys in the stroke
//! being written, and the last few strokes of the tape.
//!
//! The key path publishes here, and each `keymux overlay` subscriber reads from here. The
//! hub keeps only the latest state plus a generation counter, not a queue of events. A
//! slow subscriber skips the states it missed, so it can never hold up typing.

use super::erasure::{self, Screen};
use super::overlay_control::ViewCommand;
use super::preview::Preview;
use crate::lock;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

/// Tape entries kept for the overlay: enough to fill a tall screen, since the tape runs the
/// whole screen height. The overlay shows as many as fit.
pub const TAPE_CAPACITY: usize = 400;

/// One stroke on the on-screen tape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapeEntry {
    /// Increases by one per stroke, so the overlay can tell new lines from ones it has drawn
    pub seq: u64,
    /// Stroke bits in Plover slot order, see [`super::layout::SLOTS`]
    pub stroke: u32,
    /// What the stroke typed, as `keymux steno tape` describes it
    pub text: String,
    /// The stroke matched nothing in the dictionaries
    pub unmatched: bool,
    /// How many times it was repeated by holding it, on top of the once it was typed
    #[serde(default)]
    pub repeats: u32,
    /// A transparent stroke: on the tape, but not part of the text (a lookup, ...)
    #[serde(default)]
    pub transparent: bool,
    /// The characters this line typed that a later line took back (an undo, a correction, a
    /// late reading), as `[start, end)` ranges over the characters its text types (one time
    /// through, for a repeated line); the overlay draws them grey. See [`super::erasure`].
    #[serde(default)]
    pub gone: Vec<[u32; 2]>,
    /// The text is a plugin's reading of the strokes, not a dictionary entry: the overlay draws
    /// the line in a style of its own (`tape_read_marker`, `tape_read_color`)
    #[serde(default)]
    pub read: bool,
    /// How the stroke's hands split into key groups when that is not the theory notation's
    /// table alone: the outline it belongs to is written its own way in the notation file, or a
    /// plugin reported how it read it (see [`super::notation::Split`]). `None`: the table's.
    /// Always `None` with no notation file.
    #[serde(default)]
    pub split: Option<Vec<u32>>,
    /// An outline mode took the stroke (`{:outline:raw}`, `{:outline:next}`): `Some(keys)`, with
    /// `keys` when the mode writes the layout's own keys instead of the theory's notation. Its
    /// stroke is then written that way on the left, and the notation the mode typed is not drawn
    /// again on the right, only what the stroke resolves to.
    #[serde(default)]
    pub outline: Option<bool>,
}

impl TapeEntry {
    /// The output part of the line's text: without the `?` a stroke that matched nothing is
    /// marked with.
    #[must_use]
    pub fn output(&self) -> &str {
        if self.unmatched {
            self.text
                .strip_prefix('?')
                .unwrap_or(&self.text)
                .trim_start()
        } else {
            &self.text
        }
    }
}

/// One result of a live lookup: a word, and the outline that types it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupRow {
    pub text: String,
    /// In Plover notation, strokes joined by `/`: `KAPBD` or `KAPB/TKEU`
    pub outline: String,
}

/// What a query means, so the overlay can label the lookup for what it's doing.
///
/// Mirrors [`crate::steno::reverse::Query`] plus the phrase-vs-single-word split
/// [`crate::steno::lookup::Lookup::view`] already makes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LookupMode {
    /// A single word (or nothing yet): the ordinary reverse lookup
    #[default]
    Word,
    /// All-caps steno notation, resolved forward: what would this type?
    Stroke,
    /// A whole phrase (a query with a space in it), reverse-looked-up word by word
    Phrase,
    /// Defining a translation (see [`crate::steno::add_prompt`])
    Add,
}

/// The live lookup the overlay shows in place of the tape: what is being typed, and what it
/// found. The daemon has already done the dictionary work, so the overlay only draws.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookupView {
    pub query: String,
    /// Exact matches first, fewest strokes first, then words that start with the query
    pub rows: Vec<LookupRow>,
    /// Stroke bits to show on the keyboard: the first stroke of the best result
    pub hint: u32,
    /// Every stroke of the best result's outline, in order, which the overlay steps through on the
    /// keyboard one at a time. Empty when there is no result (and for a phrase, whose outline is
    /// one group of strokes per word); `hint` is always its first.
    #[serde(default)]
    pub strokes: Vec<u32>,
    pub mode: LookupMode,
}

/// A theory notation file's text, shared: cloning it is a reference count, so a snapshot that
/// carries one costs nothing more to copy. Written on the wire as the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotationText(pub Arc<str>);

impl Serialize for NotationText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for NotationText {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|text| Self(Arc::from(text)))
    }
}

/// Everything the overlay draws. Sent whole on every change: it's a few hundred bytes, plus the
/// layer's notation file only on the frames where that changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlaySnapshot {
    /// Bumped on every change
    pub generation: u64,
    /// The steno layer on top, if any. The overlay is visible while this is `Some`.
    pub layer: Option<String>,
    /// Stroke bits pressed so far in the stroke in progress
    pub chord: u32,
    /// Stroke bits whose keys are down right now, a subset of `chord`
    pub held: u32,
    /// The last stroke struck, which stays on the keyboard while nothing is down (0: none)
    #[serde(default)]
    pub last: u32,
    /// Recent strokes, oldest first
    pub tape: VecDeque<TapeEntry>,
    /// Set while a live lookup is open: shown instead of the tape
    pub lookup: Option<LookupView>,
    /// Number of the newest view command (`{:overlay:hide}` and friends); 0 before any
    #[serde(default)]
    pub control_seq: u64,
    /// The newest few view commands with their numbers, oldest first. A command is an event,
    /// not state (a toggle has no value to publish), so it travels as a numbered entry the
    /// overlay applies once. An overlay that connects takes `control_seq` as where it starts
    /// and applies none of the older ones, so a restart goes back to the configured start.
    #[serde(default)]
    pub controls: VecDeque<(u64, ViewCommand)>,
    /// Bumped each time the layer's theory notation changes (another layer on top, a reload
    /// that read the file again); 0 is Plover's notation, before any
    #[serde(default)]
    pub notation_seq: u64,
    /// The layer's theory notation file (see [`super::notation`]), `None` for Plover's notation
    /// alone. A subscriber is sent it only on the first frame and on frames where `notation_seq`
    /// moved; on every other frame it travels as `None` and the overlay keeps what it has.
    #[serde(default)]
    pub notation: Option<NotationText>,
    /// What the chord held would type if let go now (see [`super::preview`]), for the live line
    /// of the tape; only for exactly the keys in `chord`
    #[serde(default)]
    pub preview: Option<Preview>,
    /// An outline mode is on (`Some(keys)`, see [`TapeEntry::outline`]): the live line shows the
    /// preview as what the stroke resolves to, written that way
    #[serde(default)]
    pub outline: Option<bool>,
    /// A `{:tape:peek}` stroke is held: the tape shows at full height, uncapped by
    /// `tape_lines`, until its keys are all up
    #[serde(default)]
    pub tape_peek: bool,
    /// The tape replayed: which characters of each line are still on screen. The daemon's own
    /// bookkeeping for `TapeEntry::gone`; never sent to an overlay.
    #[serde(skip)]
    pub screen: Arc<Screen>,
}

impl OverlaySnapshot {
    /// Bring every line's `gone` up to date with the screen, after a line changed it: the
    /// lines from the oldest one the screen changed on, not the whole tape (400 lines) again.
    fn refresh_gone(&mut self) {
        let Some(from) = Arc::make_mut(&mut self.screen).take_touched() else {
            return;
        };
        let mut lines = self.screen.gone_from(from).peekable();
        let start = self.tape.partition_point(|entry| entry.seq < from);
        for entry in self.tape.range_mut(start..) {
            while lines.next_if(|(id, _)| *id < entry.seq).is_some() {}
            if let Some((_, gone)) = lines.next_if(|(id, _)| *id == entry.seq) {
                if entry.gone != gone {
                    entry.gone = gone;
                }
            }
        }
    }
}

/// View commands kept for a slow subscriber to catch up on.
const CONTROLS_KEPT: usize = 8;

#[derive(Debug, Default)]
pub struct OverlayHub {
    state: Mutex<OverlaySnapshot>,
    changed: Condvar,
    /// Overlays subscribed now (see [`Self::watch`]): with none, there is nothing to preview for
    watchers: AtomicUsize,
}

/// An overlay subscribed, for as long as this is kept (see [`OverlayHub::watch`]).
#[derive(Debug)]
pub struct Watching<'a>(&'a OverlayHub);

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        self.0.watchers.fetch_sub(1, Ordering::AcqRel);
    }
}

impl OverlayHub {
    /// The daemon's hub. Global so every keyboard's processor publishes to the same place
    /// without threading a handle through.
    pub fn global() -> &'static Self {
        static HUB: OnceLock<OverlayHub> = OnceLock::new();
        HUB.get_or_init(Self::default)
    }

    /// The steno layer on top changed: `Some` shows the overlay, `None` hides it.
    pub fn set_layer(&self, layer: Option<&str>) {
        self.update(|state| {
            if state.layer.as_deref() == layer {
                return false;
            }
            state.layer = layer.map(str::to_owned);
            // Leaving steno wipes the keyboard, as Esc does: nothing lit for next time, nor a
            // lookup open
            state.chord = 0;
            state.held = 0;
            state.last = 0;
            state.lookup = None;
            state.preview = None;
            state.tape_peek = false;
            true
        });
    }

    /// [`Self::set_layer`], with the layer's theory notation file (`None`: Plover's notation).
    /// A notation that is the same file text as before changes nothing.
    pub fn set_layer_with(&self, layer: Option<&str>, notation: Option<&Arc<str>>) {
        self.set_layer(layer);
        self.set_notation(notation);
    }

    /// The theory notation the overlay writes strokes in (see [`OverlaySnapshot::notation`]).
    pub fn set_notation(&self, notation: Option<&Arc<str>>) {
        self.update(|state| {
            let same = match (&state.notation, notation) {
                (None, None) => true,
                (Some(have), Some(new)) => Arc::ptr_eq(&have.0, new) || *have.0 == **new,
                _ => false,
            };
            if same {
                return false;
            }
            state.notation = notation.map(|text| NotationText(Arc::clone(text)));
            state.notation_seq += 1;
            true
        });
    }

    /// The tape lines of the last translation say how their strokes split (see
    /// [`TapeEntry::split`]): `strokes` are its strokes, oldest first, and `splits` one per
    /// stroke. Matched from the newest line back, past transparent lines and late readings; it
    /// stops at the first line that is not the stroke expected. Wakes the overlay only if a line
    /// changed.
    pub fn set_splits(&self, strokes: &[u32], splits: &[Option<Vec<u32>>]) {
        if strokes.len() != splits.len() {
            return;
        }
        self.update(|state| {
            let mut wanted = strokes.iter().zip(splits).rev();
            let mut changed = false;
            for entry in state.tape.iter_mut().rev() {
                if entry.transparent || entry.stroke == 0 {
                    continue;
                }
                let Some((&stroke, split)) = wanted.next() else {
                    break;
                };
                if entry.stroke != stroke {
                    break;
                }
                if entry.split != *split {
                    entry.split.clone_from(split);
                    changed = true;
                }
            }
            changed
        });
    }

    /// A live lookup opened, changed or closed (`None`).
    pub fn set_lookup(&self, lookup: Option<LookupView>) {
        self.update(|state| {
            if state.lookup == lookup {
                return false;
            }
            state.lookup = lookup;
            true
        });
    }

    /// A stroke key went down or up. A preview for other keys goes.
    pub fn set_keys(&self, chord: u32, held: u32) {
        self.update(|state| {
            // Keys still coming up from a stroke already sent: the keyboard keeps showing that
            // stroke whole, not what is left of it
            let held = if chord == 0 && held & !state.last == 0 {
                0
            } else {
                held
            };
            let changed = state.chord != chord || state.held != held;
            if chord != 0 {
                state.last = chord;
            }
            state.chord = chord;
            state.held = held;
            let stale = state
                .preview
                .as_ref()
                .is_some_and(|preview| preview.chord != chord);
            if stale {
                state.preview = None;
            }
            changed || stale
        });
    }

    /// An outline mode is on or off for the live line (see [`OverlaySnapshot::outline`]).
    pub fn set_outline(&self, mode: Option<bool>) {
        self.update(|state| {
            if state.outline == mode {
                return false;
            }
            state.outline = mode;
            state.preview = None;
            true
        });
    }

    /// The newest line of `stroke` was taken by an outline mode (see [`TapeEntry::outline`]).
    pub fn mark_outline(&self, stroke: u32, keys: bool) {
        self.update(|state| {
            let Some(entry) = state
                .tape
                .iter_mut()
                .rev()
                .find(|entry| !entry.transparent && entry.stroke != 0)
                .filter(|entry| entry.stroke == stroke)
            else {
                return false;
            };
            entry.outline = Some(keys);
            true
        });
    }

    /// What the chord held would type (see [`super::preview`]). Kept only while those very keys
    /// are the chord: one for keys no longer held is dropped.
    pub fn set_preview(&self, preview: Preview) {
        self.update(|state| {
            if state.chord != preview.chord || state.chord == 0 {
                return false;
            }
            if state.preview.as_ref() == Some(&preview) {
                return false;
            }
            state.preview = Some(preview);
            true
        });
    }

    /// A `{:tape:peek}` stroke went down (`true`) or all its keys came up (`false`): see
    /// [`OverlaySnapshot::tape_peek`]. Wakes the overlay only on a change.
    pub fn set_peek(&self, on: bool) {
        self.update(|state| {
            let changed = state.tape_peek != on;
            state.tape_peek = on;
            changed
        });
    }

    /// An overlay subscribed: counted until the guard is dropped.
    pub fn watch(&self) -> Watching<'_> {
        self.watchers.fetch_add(1, Ordering::AcqRel);
        Watching(self)
    }

    /// Whether any overlay is subscribed.
    #[must_use]
    pub fn watched(&self) -> bool {
        self.watchers.load(Ordering::Acquire) > 0
    }

    /// A view command (`{:overlay:hide}`, ...) for the running overlays to apply. Changes no
    /// state of the daemon's own; with no overlay subscribed it is simply never read.
    pub fn control(&self, command: ViewCommand) {
        self.update(|state| {
            state.control_seq += 1;
            if state.controls.len() == CONTROLS_KEPT {
                state.controls.pop_front();
            }
            state.controls.push_back((state.control_seq, command));
            true
        });
    }

    /// `{:tape:clear}`: empty the overlay's tape. The tape file and the translation history are
    /// not touched.
    pub fn clear_tape(&self) {
        self.update(|state| {
            let changed = !state.tape.is_empty();
            state.tape.clear();
            Arc::make_mut(&mut state.screen).clear();
            changed
        });
    }

    /// The text was changed in a way the tape does not show (typing by hand, on a plain layer):
    /// nothing on the tape so far is greyed by a later backspace. Nothing to redraw.
    pub fn seal(&self) {
        let mut state = lock(&self.state);
        // Every key typed by hand comes here: leave the screen alone (unshared) if it is sealed
        if !state.screen.sealed() {
            Arc::make_mut(&mut state.screen).seal();
        }
    }

    /// A plugin's reading came late and replaced what its stroke typed (`text` is the
    /// replacement, described as on the tape): a line of its own, with no stroke, under the line
    /// it greys.
    pub fn push_late(&self, text: String, unmatched: bool) {
        self.push_entry(0, text, unmatched, false, true);
    }

    /// Nothing lit on the keyboard, the last stroke included: `Esc`, and a window closing.
    pub fn forget_keys(&self) {
        self.update(|state| {
            let changed = state.chord != 0 || state.held != 0 || state.last != 0;
            (state.chord, state.held, state.last) = (0, 0, 0);
            state.preview = None;
            changed
        });
    }

    /// A stroke finished that belongs on no tape (an engine command): clear the lit keys without
    /// adding a line.
    pub fn clear_keys(&self) {
        self.update(|state| {
            let changed = state.chord != 0 || state.held != 0 || state.preview.is_some();
            state.chord = 0;
            state.held = 0;
            state.preview = None;
            changed
        });
    }

    /// A stroke finished and was translated. Clears the lit keys.
    pub fn push_stroke(&self, stroke: u32, text: String, unmatched: bool) {
        self.push_entry(stroke, text, unmatched, false, false);
    }

    /// [`Self::push_stroke`] for a stroke whose text a plugin read (`read` on the line).
    pub fn push_read_stroke(&self, stroke: u32, text: String, unmatched: bool) {
        self.push_entry(stroke, text, unmatched, false, true);
    }

    /// A transparent stroke finished (see `Translator::stroke`): a tape line that is not part of
    /// the text, which the overlay draws dimmed, or leaves out.
    pub fn push_transparent(&self, stroke: u32, text: String) {
        self.push_entry(stroke, text, false, true, false);
    }

    fn push_entry(
        &self,
        stroke: u32,
        text: String,
        unmatched: bool,
        transparent: bool,
        read: bool,
    ) {
        self.update(|state| {
            // The tape only drops its oldest entry, so the newest one always holds the last seq
            let seq = state.tape.back().map_or(1, |last| last.seq + 1);
            if state.tape.len() == TAPE_CAPACITY {
                state.tape.pop_front();
            }
            let entry = TapeEntry {
                seq,
                stroke,
                text,
                unmatched,
                repeats: 0,
                transparent,
                gone: Vec::new(),
                read,
                split: None,
                outline: None,
            };
            let screen = Arc::make_mut(&mut state.screen);
            if let Some(first) = state.tape.front() {
                screen.forget_before(first.seq);
            }
            screen.line(seq);
            screen.apply(&erasure::pieces(entry.output()));
            state.tape.push_back(entry);
            state.refresh_gone();
            state.chord = 0;
            state.held = 0;
            state.preview = None;
            true
        });
    }

    /// A stroke was typed again by holding it. It counts on its line, if that is the newest one,
    /// instead of adding a line for every repeat.
    pub fn push_repeat(&self, stroke: u32, text: String, unmatched: bool) {
        self.push_repeat_of(stroke, text, unmatched, false);
    }

    /// [`Self::push_repeat`], with whether a plugin read the text (for the line it may add).
    pub fn push_repeat_of(&self, stroke: u32, text: String, unmatched: bool, read: bool) {
        let counted = self.update(|state| {
            let Some(last) = state.tape.back_mut().filter(|last| last.stroke == stroke) else {
                return false;
            };
            last.repeats += 1;
            let pieces = erasure::pieces(last.output());
            Arc::make_mut(&mut state.screen).apply(&pieces);
            state.refresh_gone();
            state.chord = 0;
            state.held = 0;
            state.preview = None;
            true
        });
        if !counted {
            self.push_entry(stroke, text, unmatched, false, read);
        }
    }

    /// The current state, whatever its generation.
    #[must_use]
    pub fn snapshot(&self) -> OverlaySnapshot {
        lock(&self.state).clone()
    }

    /// Wait until the state differs from generation `seen`, then return it. Returns `None`
    /// after `timeout` with no change, or as soon as `cancel` is set and [`Self::wake`] is
    /// called, so a subscriber thread can stop waiting when its overlay goes away.
    #[must_use]
    pub fn wait_newer(
        &self,
        seen: u64,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Option<OverlaySnapshot> {
        let (state, _) = self
            .changed
            .wait_timeout_while(lock(&self.state), timeout, |state| {
                state.generation == seen && !cancel.load(Ordering::Acquire)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.generation != seen).then(|| state.clone())
    }

    /// Wake every waiter so it re-checks its `cancel` flag. Taking the lock first means a waiter
    /// that has already checked the flag is parked by the time the notification is sent.
    pub fn wake(&self) {
        drop(lock(&self.state));
        self.changed.notify_all();
    }

    /// Apply `change`, and wake subscribers if it reports that something changed.
    /// Apply `change`, which says whether it changed anything, and wake the subscribers if so.
    fn update(&self, change: impl FnOnce(&mut OverlaySnapshot) -> bool) -> bool {
        let mut state = lock(&self.state);
        let changed = change(&mut state);
        if changed {
            state.generation += 1;
            drop(state);
            self.changed.notify_all();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_change_bumps_the_generation_and_a_repeat_does_not() {
        let hub = OverlayHub::default();
        hub.set_layer(Some("steno"));
        hub.set_layer(Some("steno"));
        hub.set_keys(0b11, 0b01);
        hub.set_keys(0b11, 0b01);
        let state = hub.snapshot();
        assert_eq!(state.generation, 2);
        assert_eq!(state.layer.as_deref(), Some("steno"));
        assert_eq!((state.chord, state.held), (0b11, 0b01));
    }

    #[test]
    fn view_commands_are_numbered_events_and_only_the_newest_are_kept() {
        use super::super::overlay_control::{Part, Verb};
        let hub = OverlayHub::default();
        let command = ViewCommand {
            part: Part::Overlay,
            verb: Verb::Toggle,
        };
        for _ in 0..CONTROLS_KEPT + 2 {
            hub.control(command);
        }
        let state = hub.snapshot();
        assert_eq!(state.control_seq, CONTROLS_KEPT as u64 + 2);
        assert_eq!(state.controls.len(), CONTROLS_KEPT);
        assert_eq!(state.controls.front().unwrap().0, 3);
        assert_eq!(state.controls.back().unwrap().0, state.control_seq);
        // Each one wakes the overlay, even though the toggle is the same again
        assert_eq!(state.generation, CONTROLS_KEPT as u64 + 2);
    }

    #[test]
    fn a_peek_wakes_the_overlay_once_and_leaving_the_layer_ends_it() {
        let hub = OverlayHub::default();
        hub.set_layer(Some("steno"));
        hub.set_peek(true);
        let on = hub.snapshot();
        assert!(on.tape_peek);
        hub.set_peek(true);
        assert_eq!(
            hub.snapshot().generation,
            on.generation,
            "no change, no wake"
        );
        hub.set_peek(false);
        assert!(!hub.snapshot().tape_peek);
        hub.set_peek(true);
        hub.set_layer(None);
        assert!(!hub.snapshot().tape_peek);
    }

    #[test]
    fn clearing_the_tape_empties_it_once() {
        let hub = OverlayHub::default();
        hub.push_stroke(1, String::new(), false);
        hub.push_stroke(2, String::new(), false);
        hub.clear_tape();
        let cleared = hub.snapshot();
        assert!(cleared.tape.is_empty());
        hub.clear_tape();
        assert_eq!(
            hub.snapshot().generation,
            cleared.generation,
            "nothing to clear"
        );
        hub.push_stroke(3, String::new(), false);
        assert_eq!(hub.snapshot().tape.len(), 1);
    }

    #[test]
    fn a_finished_stroke_goes_on_the_tape_and_clears_the_keys() {
        let hub = OverlayHub::default();
        hub.set_keys(0b101, 0b100);
        hub.push_stroke(0b101, "\"the\"".into(), false);
        hub.push_stroke(0b1, String::new(), true);
        let state = hub.snapshot();
        assert_eq!((state.chord, state.held), (0, 0));
        let seqs: Vec<u64> = state.tape.iter().map(|entry| entry.seq).collect();
        assert_eq!(seqs, [1, 2]);
        assert!(state.tape[1].unmatched);
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
    fn a_transparent_stroke_is_a_marked_line_in_the_same_run() {
        let hub = OverlayHub::default();
        hub.push_stroke(0b1, "\"a\"".into(), false);
        hub.push_transparent(0b10, "{:lookup}".into());
        hub.push_stroke(0b100, "\"b\"".into(), false);
        let flags: Vec<bool> = hub.snapshot().tape.iter().map(|e| e.transparent).collect();
        assert_eq!(flags, [false, true, false]);
    }

    #[test]
    fn a_repeated_stroke_counts_on_its_line_and_wakes_the_overlay() {
        let hub = OverlayHub::default();
        hub.push_stroke(0b1, "\"a\"".into(), false);
        hub.push_stroke(0b10, "\"b\"".into(), false);
        let before = hub.snapshot().generation;
        hub.push_repeat(0b10, "\"b\"".into(), false);
        hub.push_repeat(0b10, "\"b\"".into(), false);
        let state = hub.snapshot();
        assert_eq!(state.tape.len(), 2);
        assert_eq!(state.tape[1].repeats, 2);
        assert_eq!(state.generation, before + 2);
        // A repeat of a stroke that is not the newest line has no line to count on
        hub.push_repeat(0b1, "\"a\"".into(), false);
        assert_eq!(hub.snapshot().tape.len(), 3);
    }

    #[test]
    fn a_line_says_which_of_its_characters_later_lines_took_back() {
        let hub = OverlayHub::default();
        hub.push_stroke(1, "\" over\"".into(), false);
        hub.push_stroke(2, "\" ten\"".into(), false);
        // One reading of the run takes back six characters, over two lines
        hub.push_stroke(4, "-6 \"ture\"".into(), false);
        let gone = |hub: &OverlayHub| -> Vec<Vec<[u32; 2]>> {
            hub.snapshot().tape.iter().map(|e| e.gone.clone()).collect()
        };
        assert_eq!(gone(&hub), [vec![[3, 5]], vec![[0, 4]], vec![]]);
        // Held, an undo takes back more each time it repeats: "ture", then the " ov" left
        hub.push_stroke(8, "-4 \"\"".into(), false);
        hub.push_repeat(8, "-4 \"\"".into(), false);
        assert_eq!(gone(&hub)[..3], [vec![[0, 5]], vec![[0, 4]], vec![[0, 4]]]);
        // A late reading greys what its stroke typed without it
        hub.push_stroke(16, "? \"X\"".into(), true);
        hub.push_late("-1 \"ex\"".into(), false);
        let tape = hub.snapshot().tape;
        assert_eq!(tape[4].gone, [[0, 1]]);
        assert_eq!((tape[5].stroke, tape[5].gone.len()), (0, 0));
    }

    #[test]
    fn typing_by_hand_seals_the_tape_and_clearing_forgets_it() {
        let hub = OverlayHub::default();
        hub.push_stroke(1, "\" one\"".into(), false);
        let before = hub.snapshot().generation;
        hub.seal();
        assert_eq!(hub.snapshot().generation, before, "nothing to redraw");
        hub.push_stroke(2, "-3 \"\"".into(), false);
        assert!(hub.snapshot().tape[0].gone.is_empty(), "expected none");
        hub.clear_tape();
        hub.push_stroke(1, "\"a\"".into(), false);
        hub.push_stroke(2, "-1 \"\"".into(), false);
        assert_eq!(hub.snapshot().tape[0].gone, [[0, 1]]);
    }

    #[test]
    fn the_tape_keeps_only_the_newest_strokes() {
        let hub = OverlayHub::default();
        for _ in 0..TAPE_CAPACITY + 5 {
            hub.push_stroke(1, String::new(), false);
        }
        let state = hub.snapshot();
        assert_eq!(state.tape.len(), TAPE_CAPACITY);
        assert_eq!(state.tape.front().unwrap().seq, 6);
        assert_eq!(state.tape.back().unwrap().seq, TAPE_CAPACITY as u64 + 5);
    }

    #[test]
    fn a_lookup_is_shown_changed_and_cleared_and_leaving_steno_closes_it() {
        let hub = OverlayHub::default();
        hub.set_layer(Some("steno"));
        let view = |query: &str| LookupView {
            query: query.into(),
            ..LookupView::default()
        };
        hub.set_lookup(Some(view("can")));
        let first = hub.snapshot();
        assert_eq!(first.lookup, Some(view("can")));
        // Setting the same thing again changes nothing, so it doesn't wake the overlay
        hub.set_lookup(Some(view("can")));
        assert_eq!(hub.snapshot().generation, first.generation);
        hub.set_lookup(Some(view("candy")));
        assert!(hub.snapshot().generation > first.generation);

        hub.set_layer(None);
        assert_eq!(hub.snapshot().lookup, None);
    }

    #[test]
    fn leaving_steno_mid_stroke_clears_the_lit_keys() {
        let hub = OverlayHub::default();
        hub.set_layer(Some("steno"));
        hub.set_keys(0b1, 0b1);
        hub.set_layer(None);
        assert_eq!(hub.snapshot().chord, 0);
    }

    #[test]
    fn a_waiting_subscriber_wakes_on_a_change_and_skips_to_the_latest() {
        let hub = Arc::new(OverlayHub::default());
        let waiter = {
            let hub = Arc::clone(&hub);
            std::thread::spawn(move || {
                hub.wait_newer(0, Duration::from_secs(5), &AtomicBool::new(false))
            })
        };
        hub.set_keys(0b1, 0b1);
        hub.set_keys(0b11, 0b11);
        let seen = waiter.join().unwrap().expect("woken by the change");
        assert!(seen.generation >= 1);
        // Asking again from what it saw returns the newest state straight away, if newer
        let latest = hub.snapshot();
        if seen.generation != latest.generation {
            assert_eq!(
                hub.wait_newer(seen.generation, Duration::ZERO, &AtomicBool::new(false)),
                Some(latest)
            );
        }
    }

    #[test]
    fn waiting_with_nothing_new_times_out() {
        let hub = OverlayHub::default();
        let cancel = AtomicBool::new(false);
        assert_eq!(hub.wait_newer(0, Duration::from_millis(10), &cancel), None);
    }

    /// The overlay reads what the daemon writes with bincode, which has no field names: a field
    /// left out when empty shifts every field after it, and the first frame with a tape line
    /// fails to read
    #[test]
    fn a_snapshot_with_tape_lines_survives_the_wire() {
        let line = |gone: Vec<[u32; 2]>| TapeEntry {
            seq: 1,
            stroke: 0b101,
            text: "cat".into(),
            unmatched: false,
            repeats: 0,
            transparent: false,
            gone,
            read: false,
            split: Some(vec![0b11]),
            outline: None,
        };
        let sent = OverlaySnapshot {
            notation_seq: 3,
            notation: Some(NotationText(Arc::from("{}"))),
            generation: 7,
            tape: VecDeque::from([line(Vec::new()), line(vec![[0, 1]]), line(Vec::new())]),
            ..OverlaySnapshot::default()
        };
        let bytes = bincode::serialize(&sent).unwrap();
        let got: OverlaySnapshot = bincode::deserialize(&bytes).unwrap();
        assert_eq!(got, sent);
    }

    #[test]
    fn a_plugin_read_stroke_is_flagged_and_a_plain_one_is_not() {
        let hub = OverlayHub::default();
        hub.push_stroke(1, "\"a\"".into(), false);
        hub.push_read_stroke(2, "\"b\"".into(), false);
        hub.push_repeat_of(4, "\"c\"".into(), false, true);
        hub.push_late("-1 \"d\"".into(), false);
        let read: Vec<bool> = hub.snapshot().tape.iter().map(|line| line.read).collect();
        assert_eq!(read, [false, true, true, true]);
        // A repeat counts on the line it repeats and leaves its flag alone
        hub.push_repeat_of(4, "\"c\"".into(), false, false);
        assert!(hub
            .snapshot()
            .tape
            .iter()
            .all(|line| line.repeats == 0 || line.read));
    }

    #[test]
    fn a_notation_is_set_once_and_the_same_text_again_changes_nothing() {
        let hub = OverlayHub::default();
        let text: Arc<str> = Arc::from(r#"{"left": {"TPH": "N"}}"#);
        hub.set_layer_with(Some("steno"), None);
        let before = hub.snapshot();
        assert_eq!((before.notation_seq, before.notation.is_none()), (0, true));
        hub.set_layer_with(Some("steno"), Some(&text));
        let set = hub.snapshot();
        assert_eq!(set.notation_seq, 1);
        assert_eq!(set.notation.as_ref().map(|n| &*n.0), Some(&*text));
        // Every key event publishes it again: the same text is no change
        let copy: Arc<str> = Arc::from(&*text);
        hub.set_layer_with(Some("steno"), Some(&copy));
        assert_eq!(hub.snapshot().generation, set.generation);
        hub.set_layer_with(Some("steno"), None);
        assert_eq!(hub.snapshot().notation_seq, 2);
    }

    #[test]
    fn a_translations_lines_take_its_split_back_to_the_first_stroke_that_differs() {
        let hub = OverlayHub::default();
        hub.push_stroke(1, "\"a\"".into(), false);
        hub.push_stroke(2, "\"b\"".into(), false);
        hub.push_transparent(8, "lookup".into());
        hub.push_stroke(4, "\"c\"".into(), false);
        let before = hub.snapshot().generation;
        hub.set_splits(&[2, 4], &[Some(vec![]), Some(vec![4])]);
        let splits: Vec<Option<Vec<u32>>> = hub
            .snapshot()
            .tape
            .iter()
            .map(|e| e.split.clone())
            .collect();
        assert_eq!(splits, [None, Some(vec![]), None, Some(vec![4])]);
        assert_eq!(hub.snapshot().generation, before + 1);
        // The same again changes nothing; a stroke that is not there stops it
        hub.set_splits(&[2, 4], &[Some(vec![]), Some(vec![4])]);
        assert_eq!(hub.snapshot().generation, before + 1);
        hub.set_splits(&[9, 4], &[Some(vec![1]), None]);
        let splits: Vec<Option<Vec<u32>>> = hub
            .snapshot()
            .tape
            .iter()
            .map(|e| e.split.clone())
            .collect();
        assert_eq!(splits, [None, Some(vec![]), None, None]);
    }

    #[test]
    fn a_cancelled_wait_returns_at_once_without_a_change() {
        let hub = OverlayHub::default();
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            // An hour is far longer than the test: only the cancel can end this wait
            let waiter = scope.spawn(|| hub.wait_newer(0, Duration::from_secs(3600), &cancel));
            cancel.store(true, Ordering::Release);
            hub.wake();
            assert_eq!(waiter.join().unwrap(), None);
        });
    }

    #[test]
    fn keys_left_down_from_a_sent_stroke_do_not_redraw_it_piece_by_piece() {
        let hub = OverlayHub::default();
        hub.set_keys(0b11, 0b11);
        hub.clear_keys();
        hub.set_keys(0, 0b01);
        let state = hub.snapshot();
        assert_eq!((state.chord, state.held, state.last), (0, 0, 0b11));
        // A key outside it is a new stroke
        hub.set_keys(0b100, 0b100);
        assert_eq!(hub.snapshot().held, 0b100);
    }

    #[test]
    fn leaving_the_layer_wipes_the_keyboard() {
        let hub = OverlayHub::default();
        hub.set_layer(Some("steno"));
        hub.set_keys(0b11, 0);
        hub.set_layer(None);
        hub.set_layer(Some("steno"));
        let state = hub.snapshot();
        assert_eq!((state.chord, state.held, state.last), (0, 0, 0));
    }
}
