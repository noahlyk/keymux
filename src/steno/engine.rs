//! One steno layer's runtime state: which physical keys are stroke keys, the
//! chord in progress, and the translator that turns strokes into text.

use super::add_prompt::AddForm;
use super::chord::ChordState;
use super::dict::Dictionary;
use super::journal::{MachineId, SharedHistory};
use super::layout::{preset, Layout};
use super::live;
use super::lookup::{Lookup, LookupInput, LookupKey, LookupSearch};
use super::notation::{Notation, Split};
use super::overlay::OverlayHub;
use super::plugin::Chain;
use super::run_control::{Launcher, Runtime, Trust};
use super::setup::default_dictionaries;
use super::tape;
use super::translate::{OutputOp, StenoOutput, Translator};
use crate::config::{KeyAction, StenoConfig};
use crate::keycode::KeyCode;
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::warn;

/// An outline and how each of its strokes is written (see [`StenoEngine::display_splits`]).
type Display = (Vec<u32>, Vec<Option<Split>>);

/// How strokes are repeated and sent early. See `StenoConfig`.
#[derive(Debug, Clone, Copy)]
struct Timing {
    double_tap_window: Duration,
    repeat_delay: Duration,
    repeat_rate: Duration,
    repeat: bool,
    first_up: bool,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            double_tap_window: Duration::from_millis(300),
            repeat_delay: Duration::from_millis(300),
            repeat_rate: Duration::from_millis(40),
            repeat: true,
            first_up: true,
        }
    }
}

/// How often [`StenoEngine::tick`] looks for a plugin's late reading while one is due.
const LATE_POLL: Duration = Duration::from_millis(4);

/// A stroke that is being sent again and again because its keys are held after a double tap.
#[derive(Debug, Clone, Copy)]
struct Repeating {
    stroke: u32,
    next: Instant,
}

/// How long an entry added on the fly is kept in front of the dictionaries while no file read
/// holds it: long past any save, short enough that a save that failed is not kept for good.
const DEFINED_FOR: Duration = Duration::from_mins(5);

/// An entry added on the fly (see [`StenoEngine::define`]).
#[derive(Debug)]
struct Defined {
    /// Plover notation
    outline: String,
    text: String,
    at: Instant,
}

#[derive(Debug)]
pub struct StenoEngine {
    keys: HashMap<KeyCode, u32>,
    /// Stroke keys physically down, so a release can tell which of their bits are still pressed
    held_keys: HashSet<KeyCode>,
    /// Stroke bits a steno machine (Plover HID) holds down right now, from its last report (see
    /// [`Self::machine_keys`])
    machine_held: u32,
    /// Stroke bits the machine still holds from a chord that was let go (`discard_chord`): left
    /// out of its reports until it lets go of them, as a keyboard's swallowed keys are
    machine_ignored: u32,
    chord: ChordState,
    timing: Timing,
    /// The last stroke sent and when, to tell a double tap
    last: Option<(u32, Instant)>,
    /// The stroke held down is the last one again, pressed within the double tap window: the
    /// stroke and when it went down. It repeats once held for the repeat delay.
    arming: Option<(u32, Instant)>,
    repeating: Option<Repeating>,
    translator: Translator,
    /// The dictionary, first loaded and then again whenever its files change. `None` when
    /// there is nothing to follow.
    updates: Option<Receiver<Arc<Chain>>>,
    /// Entries added on the fly whose files may not have been read yet, oldest first: put in
    /// front of every dictionary that arrives until one holds them (see [`Self::define`])
    defined: Vec<Defined>,
    /// No dictionary has arrived yet, so strokes wait in `backlog`
    loading: bool,
    /// The dictionary that arrived is too small to be a real one. Worked out once when it
    /// arrives, since the key path asks on every press.
    too_small: bool,
    /// Strokes finished before the dictionaries arrived. Translated once they do.
    backlog: Vec<u32>,
    /// Where each stroke is recorded. `None` when the home directory is unknown.
    tape: Option<tape::Tape>,
    pub disabled_in_game_mode: bool,
    /// Where strokes are published for the on-screen overlay
    hub: &'static OverlayHub,
    /// The lookup that is open right now. While it is, keys are QWERTY input to it.
    lookup: Option<Lookup>,
    /// What strokes that are not keys type into the open window, translated on a history of its
    /// own (made with the first such stroke, gone with the window): a steno machine's or a
    /// lykboard's strokes
    window_translator: Option<Translator>,
    /// The history's length when a one-shot wrap was armed (see [`Self::drop_undone_wrap`])
    once_armed_at: Option<usize>,
    /// Finds the open lookup's rows off this thread; tests, which look at the result at once,
    /// have none and find them here
    lookup_search: Option<LookupSearch>,
    /// The layout stroke notation is read and written in, extra keys included, for the lookup
    layout: Layout,
    /// How strokes are written for people and read back: the layout, and the theory's notation
    /// file when its dictionary folders have one (read again each time the dictionaries load)
    notation: Notation,
    /// Whether `{:outline:next}` or `{:outline:explain}` is armed or following an outline (see
    /// [`super::outline_control`])
    outline: super::outline_control::Mode,
    /// A translator the strokes of raw mode are struck on silently, to say what they resolve to
    /// on their tape lines (made when the mode starts, dropped when it ends)
    raw_shadow: Option<super::translate::Translator>,
    /// What the stroke being translated resolves to, for its tape line (`=> national`), when an
    /// outline mode took it
    resolution: Option<String>,
    /// An outline mode took the stroke being translated: `Some(keys)`, with `keys` when it
    /// writes the layout's own keys (see [`super::overlay::TapeEntry::outline`])
    line_style: Option<bool>,
    /// `{:normal:next}`: the next stroke acts as it would with no mode on
    pass_next: bool,
    /// `{:outline:next:each}` / `{:outline:explain:each}`: the verb and style re-armed after
    /// each word, until the same command again or `{:normal}`
    outline_each: Option<(super::outline_control::Verb, super::outline_control::Style)>,
    /// `{:surround:each:...}`: the marks every word (or outline, in an outline mode) is typed
    /// between, until `{:normal}` or the same command again
    wrap_each: Option<super::action::Surround>,
    /// Which outline mode the preview and the overlay were last told of (see
    /// [`Self::outline_changed`])
    outline_seen: u8,
    /// How the stroke being translated is written, when an outline command typed the notation
    /// in its place: the outline it typed and each stroke's split (see [`Self::display_splits`]),
    /// so its tape line reads as the text it typed. Taken by [`Self::translate`].
    captured: Option<Display>,
    /// How the last translation that strokes made is written (see [`Self::display_splits`]),
    /// kept so `{:outline:last}` writes it as its tape lines read, a plugin's split included,
    /// after the plugin's report for it is gone
    last_display: Option<Display>,
    /// A stroke wrote `{:engine:toggle}` or `{:engine:suspend}` (or their legacy spellings): the layer should be left
    leave_requested: bool,
    fresh_on_enter: bool,
    /// Leaving the layer abandons a stroke in progress (`leave_mid_stroke: Discard`)
    discard_on_leave: bool,
    label: String,
    /// Where the dictionaries come from, to load them again after an unload
    source: Option<Source>,
    /// The dictionaries are unloaded (`{:engine:unload}`): the next stroke loads them
    unloaded: bool,
    /// Shared by every layer that caches in the same folder: one layer unloading unloads all
    scope: live::Scope,
    /// The scope's unload count as this layer last saw it
    epoch: u64,
    /// Runs the commands `{:run:NAME}` and `{:shell:CMD}` ask for (see [`super::run_control`])
    launcher: Launcher,
    /// Shows on the overlay what the chord held would type (see [`super::preview`])
    preview: Preview,
    /// A `{:tape:peek}` stroke went down in the chord held: the overlay shows the full tape
    /// until every key of the chord is up, and the stroke types nothing
    peeking: bool,
}

/// Whether and where the chord held is previewed.
#[derive(Debug, Default)]
enum Preview {
    /// Not at all (`overlay: (preview: false)`)
    #[default]
    Off,
    /// On the preview thread, while an overlay is subscribed
    Thread(super::preview::Previewer),
    /// Here, at once, whether or not an overlay is subscribed: for tests
    #[cfg(test)]
    Inline,
}

/// What a layer's dictionaries are loaded from.
#[derive(Debug, Clone)]
struct Source {
    roots: Vec<PathBuf>,
    cache_dir: PathBuf,
    trust: Trust,
}

/// Which set of dictionaries a layer stands for: the places they are loaded from, in order.
fn machine_id(roots: &[PathBuf]) -> MachineId {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    roots.hash(&mut hasher);
    hasher.finish()
}

impl StenoEngine {
    /// Build an engine from a layer's steno config.
    ///
    /// Dictionaries load on a background thread, so the daemon doesn't wait on
    /// a large file. Until they arrive, strokes wait in the chord. After that they follow their
    /// files: when one changes, the new dictionary is swapped in between two strokes.
    ///
    /// `home` is the session user's home directory, used to expand `~/` in
    /// dictionary paths and to place the tape. Relative dictionary paths are
    /// resolved against `config_dir`.
    pub fn from_config(
        config: &StenoConfig,
        disabled_in_game_mode: bool,
        config_dir: &Path,
        home: Option<&Path>,
        history: &SharedHistory,
        label: &str,
    ) -> Result<Self> {
        let runtime = Runtime::standard(config_dir);
        Self::from_config_with(
            config,
            disabled_in_game_mode,
            config_dir,
            home,
            history,
            label,
            runtime,
        )
    }

    /// Like [`Self::from_config`], with the commands the config defines and the dictionaries it
    /// trusts to run inline shell commands.
    #[allow(clippy::too_many_arguments)]
    pub fn from_config_with(
        config: &StenoConfig,
        disabled_in_game_mode: bool,
        config_dir: &Path,
        home: Option<&Path>,
        history: &SharedHistory,
        label: &str,
        runtime: Runtime,
    ) -> Result<Self> {
        let layout = Layout::plover_with_joins(&config.extra_keys, &config.join_keys)
            .map_err(|errors| anyhow!(errors.join("; ")))?;
        let preset = preset(&config.layout).map_err(|e| anyhow!(e))?;
        let overrides: HashMap<String, KeyAction> = config.layout_overrides.clone();
        let keys = layout
            .build_key_map(&preset, &overrides)
            .map_err(|errors| anyhow!(errors.join("; ")))?;

        // Without an explicit list, read the whole steno folder. Each entry is a file or a folder.
        let roots: Vec<PathBuf> = if config.dictionaries.is_empty() {
            default_dictionaries(config_dir)
        } else {
            config
                .dictionaries
                .iter()
                .map(|raw| resolve_dictionary_path(raw, config_dir, home))
                .collect()
        };
        let machine = machine_id(&roots);
        let cache_dir = super::setup::cache_dir(config_dir);
        let scope = live::scope(&cache_dir);
        // After an unload, a config reload that rebuilds the layers leaves the dictionaries
        // unloaded: they load when a stroke needs them
        let unloaded = scope.is_unloaded();
        let source = Source {
            roots,
            cache_dir,
            trust: runtime.trust,
        };
        let updates = (!unloaded).then(|| {
            live::subscribe_trusting(
                source.roots.clone(),
                source.cache_dir.clone(),
                layout.clone(),
                source.trust.clone(),
            )
        });

        // Every layer and keyboard writes to the one history; this layer's dictionaries are its machine
        let mut translator =
            Translator::with_history(Arc::new(Chain::default()), Arc::clone(history), machine);
        translator.set_options(super::formatter::Options {
            spaces_after: config.spaces_after,
            start_attached: config.start_attached,
            start_capitalized: config.start_capitalized,
            ..super::formatter::Options::default()
        });
        translator.set_stroke_classes(!config.disable_transparent);
        translator.set_undo_stops_at_barrier(config.undo_stops_at_barrier);
        translator.set_plugin_deadline(Duration::from_millis(u64::from(config.plugin_deadline_ms)));
        Ok(Self {
            keys,
            held_keys: HashSet::new(),
            machine_held: 0,
            machine_ignored: 0,
            chord: ChordState::new(),
            timing: Timing {
                double_tap_window: Duration::from_millis(u64::from(config.double_tap_window_ms)),
                repeat_delay: Duration::from_millis(u64::from(config.repeat_delay_ms)),
                repeat_rate: Duration::from_millis(u64::from(config.repeat_rate_ms.max(1))),
                repeat: !config.disable_repeat,
                first_up: !config.disable_first_up,
            },
            last: None,
            arming: None,
            repeating: None,
            translator,
            updates,
            defined: Vec::new(),
            loading: !unloaded,
            too_small: false,
            backlog: Vec::new(),
            tape: home
                .map(|home| tape::Tape::with_layout(tape::default_path(home), layout.clone())),
            disabled_in_game_mode,
            hub: OverlayHub::global(),
            lookup: None,
            window_translator: None,
            once_armed_at: None,
            lookup_search: (!cfg!(test)).then(|| LookupSearch::new(OverlayHub::global())),
            notation: Notation::plain(layout.clone()),
            layout,
            outline: super::outline_control::Mode::Off,
            raw_shadow: None,
            resolution: None,
            line_style: None,
            pass_next: false,
            outline_each: None,
            wrap_each: None,
            outline_seen: 0,
            captured: None,
            last_display: None,
            leave_requested: false,
            fresh_on_enter: config.fresh_on_enter,
            discard_on_leave: config.leave_mid_stroke == crate::config::LeaveMidStroke::Discard,
            label: label.to_string(),
            epoch: scope.epoch(),
            scope,
            unloaded,
            source: Some(source),
            launcher: runtime.launcher,
            preview: Preview::Off,
            peeking: false,
        })
    }

    /// The layer was entered. By default nothing changes: the history carries on. With
    /// `fresh_on_enter` the first word starts a new sentence, as it used to.
    pub fn enter(&mut self) {
        // A lookup left open before leaving the layer isn't carried over
        self.lookup = None;
        self.window_translator = None;
        // Raw mode is switched on and off on purpose, so it stays on through leaving the layer
        // and coming back; what is armed for the next stroke does not. Its shadow starts again
        // from what is typed now.
        if matches!(self.outline, super::outline_control::Mode::Raw(_)) {
            self.raw_shadow = Some(self.translator.shadow());
        } else if let Some((verb, style)) = self.outline_each {
            // The modal form is on purpose too: it is armed again for the next word
            self.outline = super::outline_control::Mode::Armed(verb, style);
            self.raw_shadow = None;
        } else {
            self.outline = super::outline_control::Mode::Off;
            self.raw_shadow = None;
        }
        self.outline_changed();
        if self.fresh_on_enter {
            self.start_fresh();
        }
    }

    /// This layer's dictionary once it has loaded, for suggestions on another thread.
    #[must_use]
    pub fn dictionary_handle(&self) -> Option<Arc<Dictionary>> {
        self.translator.dictionary_handle()
    }

    /// The name of the layer, for the tape.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Whether a live lookup is open. While it is, keys go through the layers as usual and
    /// what comes out types into it (see [`Self::lookup_input`]); nothing reaches the application.
    #[must_use]
    pub const fn lookup_active(&self) -> bool {
        self.lookup.is_some()
    }

    /// A key came out of the layers during an open lookup. It types into the query, edits it,
    /// or closes the lookup, and updates the overlay.
    pub fn lookup_input(&mut self, key: LookupKey) {
        if key == LookupKey::Enter && self.adding() {
            self.save_added();
            return;
        }
        let Some(lookup) = self.lookup.as_mut() else {
            return;
        };
        if lookup.apply(key) {
            self.publish_lookup();
        } else {
            self.close_lookup();
        }
    }

    /// A one-shot wrap (`{:surround:once:...}`) is not in the history, so taking back what it
    /// wrapped would arm it again for the next word: once undo is back where it was armed, it
    /// goes too. `before` is the history's length before the stroke.
    fn drop_undone_wrap(&mut self, before: Option<usize>) {
        let (Some(armed_at), Some(before)) = (self.once_armed_at, before) else {
            return;
        };
        let now = self.translator.history_len();
        if now < before && now <= armed_at {
            self.translator.disarm_surround();
            self.once_armed_at = None;
        }
    }

    /// Whether the open window is defining a translation.
    pub fn adding(&mut self) -> bool {
        self.lookup.as_mut().is_some_and(|l| l.form().is_some())
    }

    /// Whether steno keys still make strokes although a window is open: the add window's outline
    /// is being struck.
    pub fn takes_strokes(&mut self) -> bool {
        self.lookup
            .as_mut()
            .and_then(Lookup::form)
            .is_some_and(|form| form.takes_strokes())
    }

    /// A stroke while the outline is being filled in: one that types a new line or presses a key
    /// the window knows controls it, `*` takes a stroke back, anything else is the outline.
    fn add_stroke(&mut self, stroke: u32) {
        // Struck and gone: nothing stays lit on the keyboard
        self.hub.set_keys(0, 0);
        let control = self
            .layout
            .parse_stroke("*")
            .filter(|&star| star == stroke)
            .map(|_| LookupKey::Backspace)
            .or_else(|| {
                let output = self.translator.fresh().stroke(stroke)?;
                window_key(&output)
            });
        match control {
            // Moving on needs something to move on from
            Some(LookupKey::Enter | LookupKey::Next) => {
                if self
                    .lookup
                    .as_mut()
                    .and_then(Lookup::form)
                    .is_some_and(|form| !form.outline().is_empty())
                {
                    self.lookup_input(LookupKey::Next);
                }
            }
            Some(key) => self.lookup_input(key),
            None => {
                let text = self.layout.render_stroke(stroke);
                if let Some(form) = self.lookup.as_mut().and_then(Lookup::form) {
                    form.push_stroke(&text);
                }
                self.publish_lookup();
            }
        }
    }

    /// `Enter` on an add form: save it and close. With no text yet it only moves on to it; with
    /// the text left empty on an outline the save command owns, it removes that entry.
    fn save_added(&mut self) {
        let Some(lookup) = self.lookup.as_mut() else {
            return;
        };
        let key = lookup.form_strokes().map(|s| lookup.key_of(&s));
        let owned = lookup.form_owned();
        let (Some(key), Some(form)) = (key, lookup.form()) else {
            return;
        };
        if form.removes(owned.as_deref()) {
            // Unbound when the save command has rewritten its file and that has been read
            // An entry added a moment ago must not keep being put back in front of the dictionaries
            self.defined.retain(|defined| defined.outline != key);
            form.remove(key);
            self.close_lookup();
        } else if !form.text().is_empty() {
            let text = form.text().to_string();
            form.save(key.clone());
            self.close_lookup();
            // Strikeable at once; the saved file takes over when it has been read
            self.define(key, text);
        } else if form.takes_strokes() {
            self.lookup_input(LookupKey::Next);
        }
    }

    /// `{:add_translation}`: the window, empty.
    fn open_add(&mut self) {
        let form = AddForm::new(self.launcher.add_hooks());
        self.lookup = Some(Lookup::adding(self.notation.clone(), form));
        self.hub.set_keys(0, 0);
        self.publish_lookup();
    }

    /// Close the lookup, if one is open.
    pub fn close_lookup(&mut self) {
        self.window_translator = None;
        if self.lookup.take().is_some() {
            if let Some(search) = &self.lookup_search {
                search.cancel();
            }
            self.hub.set_lookup(None);
            // Whatever was lit on the keyboard went with the window
            self.hub.forget_keys();
        }
    }

    fn open_lookup(&mut self) {
        self.lookup = Some(Lookup::with_notation(self.notation.clone()));
        // The stroke that opened it is done: nothing is lit while you type a word
        self.hub.set_keys(0, 0);
        self.publish_lookup();
    }

    /// Show what the lookup has found so far on the overlay.
    fn publish_lookup(&self) {
        let Some(lookup) = &self.lookup else {
            return;
        };
        match &self.lookup_search {
            Some(search) => search.search(lookup, self.translator.fresh()),
            None => self
                .hub
                .set_lookup(Some(lookup.view(&self.translator.fresh()))),
        }
    }

    /// Publish to `hub` instead of the daemon's. Tests use this so they don't share state.
    #[cfg(test)]
    pub const fn set_hub(&mut self, hub: &'static OverlayHub) {
        self.hub = hub;
    }

    /// Whether there is no real dictionary: no theory is installed, and what is in the steno
    /// folder is only the starter entries or a few of your own. Still loading counts as set
    /// up, so the hint doesn't fire during startup.
    #[must_use]
    pub const fn needs_setup(&self) -> bool {
        !self.loading && self.too_small
    }

    /// Translate with `dict` from here on.
    ///
    /// This runs between two strokes, so it reads nothing and frees nothing big: the notation
    /// came with the dictionaries, worked out on the loader thread, and what is let go of is
    /// freed there ([`live::retire`]). Entries added on the fly that `dict` does not hold yet
    /// are put back in front of it, so none of them is missing for even one stroke.
    fn use_dictionary(&mut self, dict: Arc<Chain>) {
        let notation = dict.notation().cloned();
        live::retire(self.translator.replace_shared(dict));
        self.redefine();
        if let Some(notation) = notation {
            self.use_notation(notation);
        }
        self.rebase_preview();
        self.too_small = !self
            .translator
            .has_entries(super::setup::MIN_REAL_DICTIONARY);
    }

    /// Write and read strokes in `notation` from here on: the outline commands, the tape and the
    /// lookup do. Not compared with the one in use first: that compares every outline it spells.
    fn use_notation(&mut self, notation: Notation) {
        if let Some(tape) = &mut self.tape {
            tape.set_notation(notation.clone());
        }
        live::retire(std::mem::replace(&mut self.notation, notation));
    }

    /// An entry added on the fly: struck from the next stroke on, ahead of every dictionary,
    /// until a dictionary that arrives holds it (its file was read) or [`DEFINED_FOR`] passes
    /// (its save failed, which was said on the desktop).
    fn define(&mut self, outline: String, text: String) {
        self.translator.define(&outline, &text);
        self.defined.push(Defined {
            outline,
            text,
            at: Instant::now(),
        });
    }

    /// Put the entries added on the fly back in front of a dictionary that just arrived, oldest
    /// first so the newest wins, forgetting the ones it holds.
    fn redefine(&mut self) {
        let now = Instant::now();
        let dict = self.translator.chain();
        self.defined.retain(|defined| {
            now.duration_since(defined.at) < DEFINED_FOR
                && !dict.holds(&defined.outline, &defined.text)
        });
        for defined in &self.defined {
            self.translator.define(&defined.outline, &defined.text);
        }
    }

    /// Whether this physical key is a stroke key on this layer.
    #[must_use]
    pub fn owns(&self, key: KeyCode) -> bool {
        self.keys.contains_key(&key)
    }

    /// Start a fresh sentence, as when the layer is entered. See [`Translator::start_fresh`].
    pub fn start_fresh(&mut self) {
        self.translator.start_fresh();
        // A lookup left open when the layer was left must not still be eating keys
        self.lookup = None;
    }

    /// Back to normal: every mode and everything armed is let go. The outline modes (raw too),
    /// a `{:surround:next:...}`, a pending capital, case or join. What is typed, undo and an open
    /// lookup are not touched. `{:normal}` runs it, and [`Self::escape`] is the key that does.
    pub fn normal(&mut self) {
        self.outline = super::outline_control::Mode::Off;
        self.raw_shadow = None;
        self.resolution = None;
        self.captured = None;
        self.pass_next = false;
        self.outline_each = None;
        self.wrap_each = None;
        self.translator.clear_pending();
        self.outline_changed();
    }

    /// The escape key on the layer: [`Self::normal`], and a stroke in progress is let go too, as
    /// leaving the layer mid-stroke does (the keys still down type nothing).
    pub fn escape(&mut self) {
        self.discard_chord();
        self.normal();
        self.hub.forget_keys();
    }

    /// Whether leaving the layer abandons a stroke in progress.
    #[must_use]
    pub const fn discards_on_leave(&self) -> bool {
        self.discard_on_leave
    }

    /// Whether a chord is in progress: a key is down. A stroke already sent early leaves its still-held keys counted here.
    #[must_use]
    pub fn chord_in_progress(&self) -> bool {
        self.chord.held() != 0 || !self.held_keys.is_empty() || self.machine_held != 0
    }

    /// The layer was left mid-stroke and the stroke is abandoned: the chord is cleared, and a repeat in progress or about to start is cancelled.
    /// Strokes already sent, the history and the last stroke (for a double tap) are untouched.
    pub fn discard_chord(&mut self) {
        self.held_keys.clear();
        self.machine_ignored |= self.machine_held;
        self.machine_held = 0;
        self.chord.clear();
        self.arming = None;
        self.repeating = None;
        self.end_peek();
        self.publish_keys();
    }

    /// The chord held is a `{:tape:peek}` stroke (its own entry, keys landing in any order): show
    /// the full tape from now until every key is up. Once on it stays on, whatever other keys join.
    /// Not while the dictionaries load (the stroke waits in the backlog like any other), nor while
    /// a lookup or the add window takes the keys.
    fn start_peek(&mut self) {
        if self.peeking || self.loading || self.lookup.is_some() || !self.chord.is_fresh() {
            return;
        }
        if self.translator.is_tape_peek(self.chord.pending()) {
            self.peeking = true;
            self.hub.set_peek(true);
        }
    }

    /// Back to the configured tape height.
    fn end_peek(&mut self) {
        if std::mem::take(&mut self.peeking) {
            self.hub.set_peek(false);
        }
    }

    /// A stroke key went down.
    pub fn press(&mut self, key: KeyCode, now: Instant) {
        if let Some(&bit) = self.keys.get(&key) {
            // Loading starts with the first key down, so it overlaps the time the chord takes
            self.wake();
            self.held_keys.insert(key);
            self.press_bits(bit, now);
        }
    }

    /// Stroke bits went down, from a key or a steno machine.
    fn press_bits(&mut self, bit: u32, now: Instant) {
        let before = self.chord.held();
        let pending = self.chord.pending();
        self.chord.press(bit);
        if self.chord.held() != before {
            // Another key ends a repeat. It starts a new one only if this is the last
            // stroke again, pressed soon after it.
            self.repeating = None;
            self.arming = self.double_tap(now);
        }
        self.publish_keys();
        if self.chord.pending() != pending {
            self.start_peek();
            self.request_preview();
        }
    }

    /// A steno machine (Plover HID) reported the stroke keys it holds down now, as stroke bits of
    /// this layer's layout: whatever went down since its last report is pressed and whatever came
    /// up is released, exactly as keys of a keyboard would be, so a stroke is built, sent on the
    /// last key up (or first-up, a repeat, a plugin's `send_early`) and translated the same way.
    /// Keys that went down in the same report as others came up are pressed first, as Plover
    /// does: one report never splits a stroke in two. Returns output if this completed a stroke.
    pub fn machine_keys(&mut self, down: u32, now: Instant) -> Option<StenoOutput> {
        // Keys held through a discarded chord stay out until they have come up
        self.machine_ignored &= down;
        let down = down & !self.machine_ignored;
        let pressed = down & !self.machine_held;
        let lifted = self.machine_held & !down;
        if pressed != 0 {
            self.wake();
            self.machine_held |= pressed;
            self.press_bits(pressed, now);
        }
        if lifted == 0 {
            return None;
        }
        self.sync_unload();
        self.machine_held &= !lifted;
        let released = lifted & !self.still_held();
        self.release_bits(released, now)
    }

    /// The stroke bits some key, or the machine, still presses.
    fn still_held(&self) -> u32 {
        self.held_keys
            .iter()
            .filter_map(|other| self.keys.get(other))
            .fold(self.machine_held, |bits, &other| bits | other)
    }

    /// Preview what the chord held would type if let go now (see [`super::preview`]): only
    /// with the preview on, no `{:tape:peek}` held (it types nothing and has no live line), an
    /// overlay subscribed to see it showing the tape (no lookup open), the dictionaries in, and a
    /// stroke of its own in progress (not one already sent early, nor one following an outline,
    /// which types notation instead).
    fn request_preview(&mut self) {
        let chord = self.chord.pending();
        let wanted = chord != 0
            && self.chord.is_fresh()
            && self.lookup.is_none()
            && !self.loading
            && !self.peeking;
        let base = Self::preview_base(&self.outline, self.raw_shadow.as_ref(), &self.translator);
        match (&mut self.preview, base) {
            (Preview::Off, _) => {}
            (Preview::Thread(previewer), Some(base)) if wanted && self.hub.watched() => {
                previewer.request(base, &self.notation, chord);
            }
            (Preview::Thread(previewer), _) => previewer.cancel(),
            #[cfg(test)]
            (Preview::Inline, Some(base)) => {
                if wanted {
                    self.hub
                        .set_preview(super::preview::compute(base, &self.notation, chord));
                }
            }
            #[cfg(test)]
            (Preview::Inline, None) => {}
        }
    }

    /// The translator a held chord is previewed on: the real one, or in an outline mode the
    /// silent copy that says what strokes resolve to (raw mode's, or the one following an
    /// outline for `next`). `explain` types the entry itself, so it has no preview.
    fn preview_base<'a>(
        mode: &'a super::outline_control::Mode,
        raw: Option<&'a Translator>,
        real: &'a Translator,
    ) -> Option<&'a Translator> {
        use super::outline_control::{Mode, Verb};
        match mode {
            Mode::Off | Mode::Armed(Verb::Next, _) => Some(real),
            Mode::Raw(_) => raw,
            Mode::Following(following) if following.verb == Verb::Next => Some(&following.shadow),
            Mode::Armed(..) | Mode::Following(_) => None,
        }
    }

    /// A number for each outline mode and style (to see it change), and what the overlay's live
    /// line is told: `Some(keys)` where strokes are shown as what they resolve to.
    fn outline_state(&self) -> (u8, Option<bool>) {
        use super::outline_control::{Mode, Style, Verb};
        let keys = |style: Style| style == Style::Keys;
        match &self.outline {
            Mode::Off => (0, None),
            Mode::Raw(style) => (1 + 8 * u8::from(keys(*style)), Some(keys(*style))),
            Mode::Armed(Verb::Next, style) => (2 + 8 * u8::from(keys(*style)), Some(keys(*style))),
            Mode::Following(following) if following.verb == Verb::Next => (
                3 + 8 * u8::from(keys(following.style)),
                Some(keys(following.style)),
            ),
            Mode::Armed(..) | Mode::Following(_) => (4, None),
        }
    }

    /// The outline mode changed (or its silent copy was made again): the preview starts from
    /// the right translator, and the overlay is told how the live line reads (what the stroke
    /// resolves to, and in which way the stroke is written).
    fn outline_changed(&mut self) {
        let (code, shown) = self.outline_state();
        self.outline_seen = code;
        self.rebase_preview();
        self.cancel_preview();
        self.hub.set_outline(shown);
    }

    /// A preview being made is for a chord that is gone.
    fn cancel_preview(&self) {
        if let Preview::Thread(previewer) = &self.preview {
            previewer.cancel();
        }
    }

    /// The translator's dictionaries, notation or settings changed: previews start from them.
    const fn rebase_preview(&mut self) {
        if let Preview::Thread(previewer) = &mut self.preview {
            previewer.rebase();
        }
    }

    /// Turn the overlay's preview of the chord held on or off (`overlay: (preview: ..)`, with
    /// the overlay and its tape on). On, it runs on a thread of its own.
    pub fn set_preview(&mut self, on: bool) {
        self.preview = if on {
            super::preview::Previewer::spawn(self.hub).map_or(Preview::Off, Preview::Thread)
        } else {
            Preview::Off
        };
    }

    /// What a board's chords are previewed on, when the preview is on (`overlay: (preview:
    /// true)`): a [`Translator::shadow`] of this engine's translator, to follow the board's strokes
    /// on (its own history: nothing of the user's changes), and the notation. A lykboard
    /// translates its strokes itself; keymux follows them on the shadow so a chord held on the
    /// board previews exactly as one held here would.
    #[must_use]
    pub fn board_preview(&self) -> Option<(Translator, Notation)> {
        matches!(self.preview, Preview::Thread(_))
            .then(|| (self.translator.shadow(), self.notation.clone()))
    }

    /// A [`Self::board_preview`] shadow made before this engine's dictionaries last (re)loaded.
    #[must_use]
    pub fn board_preview_stale(&self, shadow: &Translator) -> bool {
        !self.translator.same_dictionaries(shadow)
    }

    /// Preview here and at once, for tests.
    #[cfg(test)]
    pub fn set_preview_inline(&mut self) {
        self.preview = Preview::Inline;
    }

    /// Show the stroke in progress on the overlay.
    fn publish_keys(&self) {
        self.hub.set_keys(self.chord.pending(), self.chord.held());
    }

    /// The stroke held down, if it is the last stroke again and pressed within the window.
    fn double_tap(&self, now: Instant) -> Option<(u32, Instant)> {
        let (stroke, at) = self.last?;
        (self.timing.repeat
            && self.chord.is_fresh()
            && self.chord.pending() == stroke
            && now.saturating_duration_since(at) <= self.timing.double_tap_window)
            .then_some((stroke, now))
    }

    /// A stroke key came up. Returns output if this completed a stroke.
    pub fn release(&mut self, key: KeyCode) -> Option<StenoOutput> {
        self.release_at(key, Instant::now())
    }

    /// [`Self::release`], at a given moment.
    pub fn release_at(&mut self, key: KeyCode, now: Instant) -> Option<StenoOutput> {
        let bit = *self.keys.get(&key)?;
        self.sync_unload();
        self.held_keys.remove(&key);
        // A combined key (an override binding one physical key to several stroke keys at
        // once) shares bits with the keys still down, so keep those
        let released = bit & !self.still_held();
        self.release_bits(released, now)
    }

    /// Stroke bits came up that no key, nor the machine, still presses.
    fn release_bits(&mut self, released: u32, now: Instant) -> Option<StenoOutput> {
        // Letting go of a key ends a repeat in progress and cancels one about to start
        self.arming = None;
        self.repeating = None;
        // A peek holds the stroke whole until its last key is up: nothing is sent early
        let finished = self
            .chord
            .release(released)
            .or_else(|| (!self.peeking).then(|| self.sent_early(released)).flatten());
        let Some(stroke) = finished else {
            self.publish_keys();
            return None;
        };
        self.cancel_preview();
        if self.peeking {
            self.end_peek();
            // The peek did its work while held: it types nothing, takes no place in the history
            // or on the tape, and is not a stroke to double tap. The keyboard shows it struck and
            // cleared, as for any other control.
            if self.translator.is_tape_peek(stroke) {
                self.hub.set_keys(stroke, self.chord.held());
                self.hub.clear_keys();
                return None;
            }
        }
        self.last = Some((stroke, now));
        // Say the keys are up before translating, not after: the overlay lights the finished
        // stroke the moment the last key leaves
        self.hub.set_keys(stroke, self.chord.held());
        self.on_stroke(stroke, false)
    }

    /// A key came up with others still down. A stroke whose dictionary entry carries
    /// `{:firstup}` is sent now (with `{:firstup:except=KEYS}`, only when a key outside KEYS came
    /// up: an exempt key coming up first sends nothing and the chord keeps waiting), or one a plugin's `send_early` asks for (a theory's sticky key,
    /// say), and the keys still down wait for another key to go with them.
    fn sent_early(&mut self, released: u32) -> Option<u32> {
        let (held, stroke) = (self.chord.held(), self.chord.pending());
        (!self.loading
            && released != 0
            && held != 0
            && self.chord.is_fresh()
            && ((self.timing.first_up
                && self
                    .translator
                    .first_up_exempt(stroke)
                    .is_some_and(|exempt| released & !exempt != 0))
                || self.translator.sends_early(held, stroke)))
        .then(|| self.chord.send_early())
        .flatten()
    }

    /// When [`Self::tick`] next has something to do without a key event: a held double tap to
    /// start repeating, the next repeat to send, or a late plugin reading to look for.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        // Armed the same way `repeat_tick` fires, so a deadline is never one it won't act on
        let repeat_starts = self
            .arming
            .filter(|&(stroke, _)| self.chord.is_fresh() && self.chord.pending() == stroke)
            .map(|(_, since)| since + self.timing.repeat_delay);
        let next_repeat = self.repeating.map(|repeating| repeating.next);
        // A plugin's reading came too late for the last stroke: look for it again shortly
        let late = self
            .translator
            .has_late()
            .then(|| Instant::now() + LATE_POLL);
        [repeat_starts, next_repeat, late]
            .into_iter()
            .flatten()
            .min()
    }

    /// Pick up finished dictionary loads and plugin readings that came too late, and send the
    /// next repeat of a held stroke. Returns output if strokes queued during loading were just
    /// translated, if a late reading replaced what its stroke typed, or if a repeat is due.
    /// A held stroke is never sent by the clock: only its keys coming up (or first-up) sends it.
    pub fn tick(&mut self, now: Instant) -> Option<StenoOutput> {
        self.sync_unload();
        if let Some(output) = self.poll_dictionary() {
            self.request_preview();
            return Some(output);
        }
        if let Some(output) = self.settle_late() {
            // The text before the chord held changed: what it would type may have too
            self.request_preview();
            return Some(output);
        }
        self.repeat_tick(now)
    }

    /// Start a repeat once a double tap has been held long enough, and send the next repeat
    /// when it is due.
    fn repeat_tick(&mut self, now: Instant) -> Option<StenoOutput> {
        if let Some((stroke, since)) = self.arming {
            let held_long = now.saturating_duration_since(since) >= self.timing.repeat_delay;
            if held_long && self.chord.is_fresh() && self.chord.pending() == stroke {
                self.arming = None;
                // A command (`{:engine:toggle}`, `{:run:NAME}`, ...) is sent once, on release, as usual
                if self.translator.is_command(stroke) {
                    return None;
                }
                // Sent now, so letting go of the keys must not send it again
                self.chord.mark_sent();
                self.repeating = Some(Repeating {
                    stroke,
                    next: now + self.timing.repeat_rate,
                });
                self.last = Some((stroke, now));
                return self.on_stroke(stroke, true);
            }
        }
        let repeating = self.repeating.as_mut()?;
        if now < repeating.next {
            return None;
        }
        repeating.next = now + self.timing.repeat_rate;
        let stroke = repeating.stroke;
        self.last = Some((stroke, now));
        self.on_stroke(stroke, true)
    }

    /// The last stroke was typed without a plugin's reading that came too late: once it is in,
    /// put the stroke right with it (see [`Translator::settle_late`]). On the tape as a `late`
    /// line: what the replacement typed, and the plugin's reading.
    fn settle_late(&mut self) -> Option<StenoOutput> {
        if !self.translator.late_ready() {
            return None;
        }
        let output = self.translator.settle_late()?;
        let read = self.translator.plugin_read();
        let unmatched = self.translator.was_unmatched();
        let unmarked = tape::describe(Some(&output), unmatched);
        let description = tape::mark_plugin(
            &unmarked,
            read.as_ref()
                .map(|(name, text)| (name.as_str(), text.as_str())),
        );
        if let Some(tape) = &mut self.tape {
            tape.note("late", &description);
        }
        // On the overlay too, under the line it greys, so what is in full colour is what is on
        // screen
        self.hub.push_late(unmarked, unmatched);
        self.last_display = self.split_of_last();
        if let Some((strokes, splits)) = &self.last_display {
            self.hub.set_splits(strokes, splits);
        }
        Some(output)
    }

    /// Swap in a dictionary when one arrives: the first, after which the strokes queued while
    /// waiting for it are translated, or a newer one after its files changed.
    fn poll_dictionary(&mut self) -> Option<StenoOutput> {
        let updates = self.updates.take()?;
        // Only the newest matters if several came in
        let mut newest = None;
        let mut closed = false;
        loop {
            match updates.try_recv() {
                Ok(dict) => newest = Some(dict),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }
        if closed {
            // Nothing will arrive any more. Steno stays without a dictionary instead of
            // waiting for one forever.
            if self.loading && newest.is_none() {
                newest = Some(Arc::new(Chain::default()));
            }
        } else {
            self.updates = Some(updates);
        }
        self.use_dictionary(newest?);
        // A dictionary that replaces a working one leaves nothing waiting
        if !std::mem::replace(&mut self.loading, false) {
            return None;
        }
        let mut merged = Merged::default();
        let mut queue = std::mem::take(&mut self.backlog).into_iter();
        while let Some(stroke) = queue.next() {
            if let Some(output) = self.translate(stroke, false) {
                merged.push(output);
            }
            // A stroke in the queue unloaded the dictionaries: the strokes after it wait, in
            // order, for them to load again
            if self.unloaded {
                self.backlog = queue.collect();
                if !self.backlog.is_empty() {
                    self.begin_load();
                }
                break;
            }
        }
        merged.finish()
    }

    /// Something needs the dictionaries: if they are unloaded, start loading them. Strokes wait
    /// in the backlog (in order, none dropped) until they arrive.
    fn wake(&mut self) {
        self.sync_unload();
        if self.unloaded {
            self.begin_load();
        }
    }

    /// Subscribe to the dictionaries again, on the loader thread: this thread never waits.
    fn begin_load(&mut self) {
        let Some(source) = &self.source else {
            return;
        };
        self.updates = Some(live::subscribe_trusting(
            source.roots.clone(),
            source.cache_dir.clone(),
            self.layout.clone(),
            source.trust.clone(),
        ));
        self.loading = true;
        self.unloaded = false;
        self.epoch = self.scope.epoch();
        tracing::debug!("steno dictionaries loading again for layer {}", self.label);
    }

    /// Another layer unloaded the dictionaries they share: drop this layer's copy too.
    fn sync_unload(&mut self) {
        let epoch = self.scope.epoch();
        if epoch == self.epoch {
            return;
        }
        self.epoch = epoch;
        if self.source.is_some() && !self.unloaded {
            self.release_dictionary();
            // Strokes were waiting for a load that was cut off: load again for them
            if !self.backlog.is_empty() {
                self.begin_load();
            }
        }
    }

    /// Drop this layer's dictionaries, chain, plugin instances and lookup search, and give the
    /// memory back. What was typed stays in the history. See [`super::engine_control`].
    fn release_dictionary(&mut self) {
        // An open lookup is closed: its search holds a copy of the dictionary, and is cancelled
        self.close_lookup();
        self.translator.set_shared(Arc::new(Chain::default()));
        self.rebase_preview();
        self.updates = None;
        self.loading = false;
        self.too_small = false;
        self.unloaded = true;
    }

    /// `{:engine:unload}`. A second one while unloaded does nothing.
    fn unload(&mut self) {
        let Some(source) = &self.source else {
            tracing::info!("steno engine has no files to load again, so it is not unloaded");
            return;
        };
        if self.unloaded {
            return;
        }
        let dir = source.cache_dir.clone();
        self.release_dictionary();
        // The loader thread drops what it holds and trims the heap; this thread goes on
        let _ = live::unload(&dir);
        self.epoch = self.scope.epoch();
    }

    /// A stroke is done. `repeated` is a repeat of the stroke before it, from holding the keys.
    fn on_stroke(&mut self, stroke: u32, repeated: bool) -> Option<StenoOutput> {
        self.wake();
        if self.loading {
            self.backlog.push(stroke);
            self.publish_keys();
            return None;
        }
        self.translate(stroke, repeated)
    }

    /// Translate a stroke. A repeat counts on the stroke's tape line instead of adding lines.
    fn translate(&mut self, stroke: u32, repeated: bool) -> Option<StenoOutput> {
        // The add window is filling in its outline: the stroke goes there, not to the text
        if self.takes_strokes() {
            self.add_stroke(stroke);
            return None;
        }
        // Another window is open and the stroke reached the engine (a steno machine, a lykboard
        // whose strokes keymux takes): what it types goes into the window
        if self.lookup_active() {
            self.window_stroke(stroke);
            return None;
        }
        // Armed by `{:outline:next}` or `{:outline:explain}`, or following the outline one
        // started: the stroke types notation instead of translating or acting
        // The wrap mode wraps each word: armed afresh before each stroke
        let history = self.once_armed_at.map(|_| self.translator.history_len());
        if let Some(wrap) = &self.wrap_each {
            self.translator.arm_surround(wrap);
        }
        let output = match std::mem::take(&mut self.outline) {
            // `{:normal:next}`: this one stroke acts as ever, the mode stays on, and raw mode's
            // copy keeps up with it
            mode if std::mem::take(&mut self.pass_next) => {
                self.outline = mode;
                if let Some(shadow) = &mut self.raw_shadow {
                    let _ = shadow.stroke(stroke);
                }
                self.translator.stroke(stroke)
            }
            // A repeat from holding the keys joins the held run undo takes back as one
            super::outline_control::Mode::Off if repeated => self.translator.repeat_stroke(stroke),
            super::outline_control::Mode::Off => self.translator.stroke(stroke),
            super::outline_control::Mode::Armed(verb, style) => {
                self.begin_outline(verb, style, stroke)
            }
            super::outline_control::Mode::Following(following) => {
                self.follow_outline(following, stroke)
            }
            super::outline_control::Mode::Raw(style) => self.raw_stroke(style, stroke),
        };
        self.drop_undone_wrap(history);
        // What an outline mode made of this stroke is for its own tape line only
        let (resolution, line_style) = (self.resolution.take(), self.line_style.take());
        // A transparent stroke is on the tape (dimmed, marked `~` in the file) but not part of
        // the text: its line says what it ran, so describe it before the commands are consumed
        let transparent = self.translator.was_transparent();
        let ran = transparent.then(|| tape::describe(output.as_ref(), false));
        // A stroke that only runs an engine command (suspend, ...) typed nothing, so it has no
        // place on the tape: the tape shows what was written, and a line for it would only be
        // one more thing to undo past. Plover's undo already skips such a stroke.
        // The overlay controls are transparent strokes too (they leave the history and the join
        // alone) but, like other command strokes, they stay off the tape.
        let command_only =
            (!transparent && is_command_only(output.as_ref())) || is_control_only(output.as_ref());
        let output = self.run_commands(output);
        // The modal form is armed again for the next word
        if let (Some((verb, style)), super::outline_control::Mode::Off) =
            (self.outline_each, &self.outline)
        {
            self.outline = super::outline_control::Mode::Armed(verb, style);
        }
        if self.outline_state().0 != self.outline_seen {
            self.outline_changed();
        }
        if command_only {
            tracing::debug!("steno command stroke {stroke:#x} kept off the tape");
            self.hub.clear_keys();
            return output;
        }
        if let Some(description) = ran {
            if let Some(tape) = &mut self.tape {
                tape.stroke(stroke, &format!("~ {description}"));
            }
            self.hub.push_transparent(stroke, description);
            return output;
        }
        let unmatched = self.translator.was_unmatched();
        let mut description = tape::describe(output.as_ref(), unmatched);
        if let Some(resolved) = resolution {
            description = format!("{description}  {} {resolved}", super::erasure::RESOLVES);
        }
        if !repeated && !unmatched {
            if let Some(better) = self.suggestion_for(stroke) {
                description = format!("{description}  {better}");
            }
        }
        // How the stroke is written (see `display_splits`): for a stroke an outline command took,
        // as the outline it typed in its place, so the line reads as the text; otherwise as the
        // translation it ends, or, ending none (undo, a retro command), as an outline of its own
        let decided = self.captured.take().or_else(|| {
            self.last_display = self.split_of_last();
            self.last_display.clone()
        });
        let (strokes, splits) = decided
            .filter(|(strokes, splits)| {
                strokes.last() == Some(&stroke) && splits.len() == strokes.len()
            })
            .unwrap_or_else(|| {
                let splits = self.display_splits(&[stroke], &[], &[]);
                (vec![stroke], splits)
            });
        if let Some(tape) = &mut self.tape {
            // The tape file says which plugin read the word, and as what; the overlay only flags that one did
            let read = self.translator.plugin_read();
            let marked = tape::mark_plugin(
                &description,
                read.as_ref()
                    .map(|(name, text)| (name.as_str(), text.as_str())),
            );
            let own = splits.last().cloned().flatten();
            tape.stroke_as(
                stroke,
                &marked,
                repeated,
                own.as_deref(),
                line_style == Some(true),
            );
        }
        // Same description as the tape file, so the overlay and `keymux steno tape` agree
        let read = self.translator.plugin_read().is_some();
        if repeated {
            self.hub
                .push_repeat_of(stroke, description, unmatched, read);
        } else if read {
            self.hub.push_read_stroke(stroke, description, unmatched);
        } else {
            self.hub.push_stroke(stroke, description, unmatched);
        }
        self.hub.set_splits(&strokes, &splits);
        if let Some(keys) = line_style {
            self.hub.mark_outline(stroke, keys);
        }
        output
    }

    /// The outline that would have written what `stroke` just finished in fewer strokes, as the
    /// tape's note `>OUTLINE` (`3>OUTLINE` when it writes three words), if the dictionary has one
    /// (see [`super::suggest`]). Nothing for a stroke that ended no word, or that a plugin read.
    fn suggestion_for(&self, stroke: u32) -> Option<String> {
        if self.translator.plugin_read().is_some() {
            return None;
        }
        let recent = self.translator.recent_words(super::suggest::MAX_WORDS);
        // Only the stroke that ended the newest word: not an undo, not a stroke that took
        // words back
        if recent.last()?.0.last() != Some(&stroke) {
            return None;
        }
        let (better, words) = super::suggest::shorter_outline(&self.translator, &recent)?;
        let outline = self.notation.render_strokes(&better);
        Some(if words > 1 {
            format!("{words}>{outline}")
        } else {
            format!(">{outline}")
        })
    }

    /// Run the engine commands in an output, and return the rest of it.
    fn run_commands(&mut self, output: Option<StenoOutput>) -> Option<StenoOutput> {
        let Some(StenoOutput::Ops(ops)) = output else {
            return output;
        };
        let mut rest = Vec::new();
        for op in ops {
            match op {
                OutputOp::Command(command) => {
                    let outline = command
                        .strip_prefix(super::outline_control::COMMAND)
                        .and_then(|args| args.strip_prefix(':'));
                    match outline {
                        Some(args) => {
                            let typed = self.run_outline_control(args);
                            rest.extend(typed.map(StenoOutput::into_ops).unwrap_or_default());
                        }
                        None => self.run_command(&command),
                    }
                }
                other => rest.push(other),
            }
        }
        StenoOutput::from_ops(rest)
    }

    /// The first stroke after `{:outline:next}` or `{:outline:explain}`: struck on a shadow of
    /// the translator to see what it makes, its outline (and entry) typed in its place, and the
    /// outline followed from there. A stroke that makes no translation of its own (a transparent
    /// one, the arming stroke included, or a macro such as undo) types its own notation once.
    fn begin_outline(
        &mut self,
        verb: super::outline_control::Verb,
        style: super::outline_control::Style,
        stroke: u32,
    ) -> Option<StenoOutput> {
        use super::outline_control::{explanation, Following, Mode, Verb};
        let mut shadow = self.translator.shadow();
        let base = shadow.text();
        if let Some(followed) = shadow.follow_stroke(stroke) {
            let groups: Vec<_> = shadow.plugin_groups().cloned().into_iter().collect();
            let (text, display) = self.outline_text(verb, style, &followed, &groups);
            let output = self.translator.type_text(&text);
            self.captured = Some(display);
            if verb == Verb::Next {
                self.resolution = Some(resolved_text(&base, &shadow.text()));
                self.line_style = Some(style == super::outline_control::Style::Keys);
            }
            self.outline = Mode::Following(Box::new(Following {
                verb,
                style,
                base,
                shadow,
                typed: text,
                groups,
            }));
            return output;
        }
        // In the modal form the mode's own controls and undo run, as in raw mode: `*` takes
        // the last outline back
        if self.outline_each.is_some() && runs_in_raw_mode(&self.translator.explain(stroke)) {
            return self.translator.stroke(stroke);
        }
        let splits = self.display_splits(&[stroke], &[], &[]);
        let notation = self.render_styled(style, &[stroke], &splits);
        self.captured = Some((vec![stroke], splits));
        let text = if verb == Verb::Explain {
            let entry = self.translator.explain(stroke);
            explanation(&notation, &[entry])
        } else {
            notation
        };
        self.translator.type_text(&text)
    }

    /// A stroke while an outline is followed: if it grows the outline (as the engine groups it,
    /// or because a mod says it continues it), the outline is typed again in place of the old
    /// text; otherwise following ends and the stroke translates as usual.
    fn follow_outline(
        &mut self,
        mut following: Box<super::outline_control::Following>,
        stroke: u32,
    ) -> Option<StenoOutput> {
        let grown = following
            .shadow
            .follow_stroke(stroke)
            .filter(|followed| followed.grew || self.translator.outline_continues(stroke));
        match grown {
            Some(followed) if self.translator.last_typed_is(&following.typed) => {
                if let Some(groups) = following.shadow.plugin_groups() {
                    following.groups.push(groups.clone());
                }
                let (text, display) = self.outline_text(
                    following.verb,
                    following.style,
                    &followed,
                    &following.groups,
                );
                let output = self.translator.retype_text(&text);
                self.captured = Some(display);
                if following.verb == super::outline_control::Verb::Next {
                    self.resolution =
                        Some(resolved_text(&following.base, &following.shadow.text()));
                    self.line_style = Some(following.style == super::outline_control::Style::Keys);
                }
                following.typed = text;
                self.outline = super::outline_control::Mode::Following(following);
                output
            }
            // The modal form: the stroke that starts the next word starts its outline
            _ => match self.outline_each {
                Some((verb, style)) => self.begin_outline(verb, style, stroke),
                None => self.translator.stroke(stroke),
            },
        }
    }

    /// What `{:outline:next}` (the notation) or `{:outline:explain}` (and the entries) types for
    /// a followed outline, and how its strokes are written in it (for their tape lines).
    /// `groups` are the plugins' reports on strokes struck while it was followed.
    fn outline_text(
        &self,
        verb: super::outline_control::Verb,
        style: super::outline_control::Style,
        followed: &super::translate::Followed,
        groups: &[(Vec<u32>, Vec<Vec<u32>>)],
    ) -> (String, Display) {
        let splits = self.display_splits(&followed.strokes, &followed.parts, groups);
        let notation = self.render_styled(style, &followed.strokes, &splits);
        let text = if verb == super::outline_control::Verb::Explain {
            super::outline_control::explanation(&notation, &followed.entries)
        } else {
            notation
        };
        (text, (followed.strokes.clone(), splits))
    }

    /// How each stroke of an outline is written for people: the one decision behind the tape
    /// file, the overlay's tape lines and the text the outline commands type, so they all read
    /// alike (see [`super::preview::splits_of`]). The outline's own split when the notation file
    /// knows it, else the split a plugin reported for it (`groups`), else none. An outline of
    /// several translations (`parts`, a run a mod joins) that is not known whole is written a
    /// translation at a time, each as its own outline would be (`parts` empty: one translation).
    /// Nothing with Plover's notation.
    fn display_splits(
        &self,
        strokes: &[u32],
        parts: &[Vec<u32>],
        groups: &[(Vec<u32>, Vec<Vec<u32>>)],
    ) -> Vec<Option<Split>> {
        if self.notation.is_plain() {
            return vec![None; strokes.len()];
        }
        let reported = |outline: &[u32]| groups.iter().rev().find(|(read, _)| read == outline);
        let whole = super::preview::splits_of(&self.notation, strokes, reported(strokes));
        if parts.len() < 2 || whole.iter().any(Option::is_some) || parts.concat() != strokes {
            return whole;
        }
        parts
            .iter()
            .flat_map(|part| super::preview::splits_of(&self.notation, part, reported(part)))
            .collect()
    }

    /// An outline written in `style`: as [`Self::render_display`] says, or in the layout's own
    /// keys, no theory notation in it (an alias such as `NĪT` is `TPHAOEUT`).
    fn render_styled(
        &self,
        style: super::outline_control::Style,
        strokes: &[u32],
        splits: &[Option<Split>],
    ) -> String {
        match style {
            super::outline_control::Style::Notation => self.render_display(strokes, splits),
            super::outline_control::Style::Keys => {
                Notation::plain(self.layout.clone()).render_strokes(strokes)
            }
        }
    }

    /// A stroke in raw mode (`{:outline:raw}`): its own notation is typed as a word instead of
    /// translating it, so what is struck reads as steno. A stroke with no translation of its own
    /// (a macro such as undo, a transparent control, the toggle itself) still runs, so `*` takes
    /// the last stroke back and the toggle stroke ends the mode.
    fn raw_stroke(
        &mut self,
        style: super::outline_control::Style,
        stroke: u32,
    ) -> Option<StenoOutput> {
        self.outline = super::outline_control::Mode::Raw(style);
        // Only the mode's own controls run: everything else, other commands and outline
        // controls included, is a stroke to read as steno
        if runs_in_raw_mode(&self.translator.explain(stroke)) {
            // The shadow takes it too, so an undo takes back what the last stroke resolved to
            if let Some(shadow) = &mut self.raw_shadow {
                let _ = shadow.stroke(stroke);
            }
            return self.translator.stroke(stroke);
        }
        self.resolution = self
            .raw_shadow
            .as_mut()
            .map(|shadow| resolve(shadow, stroke));
        self.line_style = Some(style == super::outline_control::Style::Keys);
        let splits = self.display_splits(&[stroke], &[], &[]);
        let text = self.render_styled(style, &[stroke], &splits);
        self.captured = Some((vec![stroke], splits));
        self.translator.type_text(&text)
    }

    /// An outline written as [`Self::display_splits`] says, its strokes separated by `/`: the
    /// notation file's own way of writing it when it has one, else each stroke grouped as its
    /// split says, a stroke with none as a stroke the notation knows nothing about. Each stroke
    /// reads as its tape line does.
    fn render_display(&self, strokes: &[u32], splits: &[Option<Split>]) -> String {
        if self.notation.is_plain() || self.notation.outline_override(strokes).is_some() {
            return self.notation.render_strokes(strokes);
        }
        strokes
            .iter()
            .zip(splits)
            .map(|(&bits, split)| {
                self.notation
                    .render_stroke_pieces_split(bits, split.as_deref())
                    .into_iter()
                    .map(|piece| piece.text)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The theory notation file's text, for the overlay; `None` for Plover's notation.
    #[must_use]
    pub const fn notation_source(&self) -> Option<&Arc<str>> {
        self.notation.source()
    }

    /// The last translation's strokes and how each one splits for people (see
    /// [`super::notation::Split`]), by precedence: the notation file's own entry for that
    /// outline, then what the plugin that read it reported, then the table (`None`). Nothing
    /// without a notation file, so Plover's notation costs nothing here.
    fn split_of_last(&self) -> Option<(Vec<u32>, Vec<Option<Split>>)> {
        if self.notation.is_plain() {
            return None;
        }
        let strokes = self.translator.last_outline();
        if strokes.is_empty() {
            return None;
        }
        let splits = self.split_of(&strokes);
        Some((strokes, splits))
    }

    fn split_of(&self, strokes: &[u32]) -> Vec<Option<Split>> {
        let groups: Vec<_> = self
            .translator
            .plugin_groups()
            .cloned()
            .into_iter()
            .collect();
        self.display_splits(strokes, &[], &groups)
    }

    /// `{:outline:last}`, `{:outline:next}` and `{:outline:explain}` (see
    /// [`super::outline_control`]), as the engine command `outline:VERB`: `next` and `explain`
    /// arm the one-shot mode, `last` returns what typing the last outline made.
    fn run_outline_control(&mut self, args: &str) -> Option<StenoOutput> {
        use super::outline_control::{verb_of, Mode, Verb};
        match verb_of(args) {
            // The modal form: the same command again ends it
            // The modal form only switches on: `{:normal}` or Escape is the way out. A wrap mode
            // from before goes with the old mode; an entry that wants one sets it after this.
            Some((verb @ (Verb::Next | Verb::Explain), style, true)) => {
                if self.outline_each != Some((verb, style)) {
                    self.outline_each = Some((verb, style));
                    self.raw_shadow = None;
                    self.outline = Mode::Armed(verb, style);
                }
                if self.wrap_each.take().is_some() {
                    self.translator.disarm_surround();
                }
            }
            Some((verb @ (Verb::Next | Verb::Explain), style, false)) => {
                self.outline_each = None;
                self.outline = Mode::Armed(verb, style);
            }
            // The same stroke ends raw mode; the other style switches to it
            Some((Verb::Raw, style, _)) => {
                self.outline_each = None;
                self.outline = match self.outline {
                    Mode::Raw(on) if on == style => Mode::Off,
                    _ => Mode::Raw(style),
                };
                self.raw_shadow = match self.outline {
                    Mode::Raw(_) => self
                        .raw_shadow
                        .take()
                        .or_else(|| Some(self.translator.shadow())),
                    _ => None,
                };
            }
            Some((Verb::Last, style, _)) => {
                let strokes = self.translator.last_outline();
                if !strokes.is_empty() {
                    // As its tape lines were written, a plugin's split included
                    let splits = self
                        .last_display
                        .as_ref()
                        .filter(|(shown, _)| *shown == strokes)
                        .map_or_else(
                            || self.display_splits(&strokes, &[], &[]),
                            |(_, splits)| splits.clone(),
                        );
                    let notation = self.render_styled(style, &strokes, &splits);
                    return self.translator.type_text(&notation);
                }
            }
            None => warn!("unknown outline control `{args}`"),
        }
        None
    }

    /// Run one engine command, as an action carries it (`toggle` for `{:engine:toggle}` or the legacy
    /// `{PLOVER:TOGGLE}`; see [`super::meta::native_spelling`]). What has a
    /// counterpart in keymux is done: `suspend` and `toggle` leave the steno layer (see
    /// [`Self::take_leave_request`]), `lookup` opens the live lookup, `set_config` sets how a
    /// session starts. The rest are legacy commands of Plover's windows and do nothing here.
    fn run_command(&mut self, command: &str) {
        let (name, args) = command.split_once(':').unwrap_or((command, ""));
        match name.trim().to_lowercase().as_str() {
            "suspend" | "toggle" => self.leave_requested = true,
            // The layer's own keys turn steno on again, so there is nothing to resume
            "resume" => {}
            // An entry's whole value hides an outline at load; as text of a stroke it does nothing
            "deleted" => {}
            "lookup" if self.lookup.is_none() => self.open_lookup(),
            "lookup" => {}
            "add_translation" if self.lookup.is_none() => self.open_add(),
            "add_translation" => {}
            "normal" if args.trim().eq_ignore_ascii_case("next") => self.pass_next = true,
            "normal" => self.normal(),
            "surround" if super::meta::surround_once(args).is_some() => {
                // `{:surround:once:...}`: as `{:surround:next:...}`, from a stroke that types
                // nothing (a transparent one): armed now, for the next text typed
                if let Some(once) = super::meta::surround_once(args) {
                    self.translator.arm_surround(&once);
                    self.once_armed_at = Some(self.translator.history_len());
                }
            }
            "surround" => {
                // Only switches on, or to other marks: `{:normal}` or Escape is the way out
                self.wrap_each = super::meta::surround_each(args);
                if self.wrap_each.is_none() {
                    self.translator.disarm_surround();
                }
            }
            "run" => self.launcher.run_named(args),
            "shell" => self.launcher.run_shell(args),
            "set_config" => self.set_config(args),
            super::engine_control::COMMAND => {
                if super::engine_control::is_unload(args.split_once(':').map_or("", |(_, p)| p)) {
                    self.unload();
                }
            }
            super::overlay_control::COMMAND => {
                let (name, param) = args.split_once(':').unwrap_or((args, ""));
                self.run_overlay_control(name, param);
            }
            "suggestions" | "configure" | "focus" | "quit" => {
                tracing::info!(
                    "steno command `{name}` has no counterpart in keymux, so it does nothing"
                );
            }
            other => warn!("unknown steno command `{other}`"),
        }
    }

    /// `{:overlay:hide}`, `{:tape:clear}`, `{:lookup:toggle}`, ...: see [`super::overlay_control`].
    /// Separate from [`Self::run_command`] so it merges apart from Plover's own commands.
    fn run_overlay_control(&mut self, name: &str, param: &str) {
        use super::overlay_control::{parse, Control, Verb};
        match parse(name, param) {
            Some(Control::View(command)) => self.hub.control(command),
            Some(Control::ClearTape) => self.hub.clear_tape(),
            // Acted on while its keys were held (see `start_peek`); a peek stroke that reaches
            // here (struck while the dictionaries loaded) has nothing left to do
            Some(Control::PeekTape) => {}
            Some(Control::Lookup(verb)) => match (verb, self.lookup.is_some()) {
                (Verb::Show | Verb::Toggle, false) => self.open_lookup(),
                (Verb::Hide | Verb::Toggle, true) => self.close_lookup(),
                _ => {}
            },
            None => warn!("unknown overlay control `{name}:{param}`"),
        }
    }

    /// Whether `text` is just `stroke`'s keys, in this layer's or in Plover's: what is typed for
    /// a stroke nothing reads.
    #[must_use]
    pub fn is_raw_stroke(&self, stroke: u32, text: &str) -> bool {
        stroke != 0
            && [&self.layout, &Layout::plover()]
                .iter()
                .any(|layout| layout.render_raw_stroke(stroke) == text.trim())
    }

    /// A stroke a lykboard's brain translated, on the overlay: its keys and what it typed there
    /// (`combo`: a key combination instead of text). Display only; `stroke` 0 is a line with no
    /// stroke of its own.
    pub fn show_board_stroke(&mut self, stroke: u32, backspaces: u16, text: &str, combo: bool) {
        // A peek takes no line: keymux shows it while its keys are held (`board_peek`)
        if !combo
            && backspaces == 0
            && text.is_empty()
            && stroke != 0
            && self.translator.is_tape_peek(stroke)
        {
            return;
        }
        // The brain types a stroke nothing reads as the stroke itself, in this layer's keys or
        // in Plover's
        let unmatched = !combo && backspaces == 0 && self.is_raw_stroke(stroke, text);
        let description = if combo {
            text.replace(' ', "")
        } else {
            let output = if backspaces == 0 {
                StenoOutput::Type(text.to_string())
            } else {
                StenoOutput::Retype {
                    backspaces: usize::from(backspaces),
                    text: text.to_string(),
                }
            };
            tape::describe(Some(&output), unmatched)
        };
        if stroke == 0 {
            self.hub.push_late(description, unmatched);
            return;
        }
        self.hub.set_keys(stroke, 0);
        self.hub.push_stroke(stroke, description, unmatched);
        let splits = self.display_splits(&[stroke], &[], &[]);
        self.hub.set_splits(&[stroke], &splits);
    }

    /// A stroke while a window is open that does not take strokes as an outline: what it types
    /// is typed into the window, a new line and a tab being its Enter and Tab, and its commands
    /// (closing the window) run.
    fn window_stroke(&mut self, stroke: u32) {
        self.hub.set_keys(0, 0);
        let translator = self.window_translator.get_or_insert_with(|| {
            let mut fresh = self.translator.fresh();
            let mut options = fresh.options();
            options.start_attached = true;
            options.start_capitalized = false;
            options.spaces_after = false;
            fresh.set_options(options);
            fresh
        });
        let Some(output) = translator.stroke(stroke) else {
            return;
        };
        for op in output.into_ops() {
            match op {
                OutputOp::Backspaces(n) => {
                    for _ in 0..n {
                        self.lookup_input(LookupKey::Backspace);
                    }
                }
                OutputOp::Text(text) => {
                    for c in text.chars() {
                        self.lookup_input(match c {
                            '\n' => LookupKey::Enter,
                            '\t' => LookupKey::Next,
                            c => LookupKey::Char(c),
                        });
                    }
                }
                OutputOp::Keys(keys) => {
                    let ops = StenoOutput::Ops(vec![OutputOp::Keys(keys)]);
                    if let Some(key) = window_key(&ops) {
                        self.lookup_input(key);
                    }
                }
                OutputOp::Command(command) => self.run_command(&command),
            }
        }
    }

    /// A key of a keyboard keymux grabbed while a window is open (a lykboard's own): typed into
    /// it as the layers' keys are, Esc and Enter closing it (Enter saves an add form).
    pub fn window_key_event(&mut self, input: &mut LookupInput, key: KeyCode, pressed: bool) {
        if let Some(key) = input.key(key, pressed) {
            self.lookup_input(key);
        }
    }

    /// The keys held on a lykboard (`chord`, 0 when all are up): a `{:tape:peek}` chord shows
    /// the full tape while it is held, as keymux's own strokes do.
    pub fn board_peek(&mut self, chord: u32) {
        if chord == 0 {
            self.end_peek();
        } else if !self.peeking
            && !self.loading
            && self.lookup.is_none()
            && self.translator.is_tape_peek(chord)
        {
            self.peeking = true;
            self.hub.set_peek(true);
        }
    }

    /// An engine command from a board's stroke that only the PC can do: the overlay's own, the
    /// lookup and add windows and `{:run:NAME}`. The board does the rest itself.
    pub fn board_command(&mut self, command: &str) {
        let (name, _) = command.split_once(':').unwrap_or((command, ""));
        match name.trim().to_ascii_lowercase().as_str() {
            "lookup" | "add_translation" | "run" | super::overlay_control::COMMAND => {
                // The dictionaries the windows search may have been let go
                self.wake();
                self.run_command(command);
            }
            _ => {}
        }
    }

    /// `{PLOVER:set_config:'start_attached':True,...}`: the options of a session that keymux has.
    fn set_config(&mut self, args: &str) {
        let mut options = self.translator.options();
        for (key, value) in config_pairs(args) {
            let truth = value.eq_ignore_ascii_case("true");
            match key.as_str() {
                "start_attached" => options.start_attached = truth,
                "start_capitalized" => options.start_capitalized = truth,
                "space_placement" => {
                    options.spaces_after = value.eq_ignore_ascii_case("After Output");
                }
                other => tracing::info!("steno option `{other}` is not one keymux has"),
            }
        }
        self.translator.set_options(options);
    }

    /// Whether a stroke asked to leave the steno layer. Asking again is up to the next stroke.
    pub fn take_leave_request(&mut self) -> bool {
        std::mem::take(&mut self.leave_requested)
    }

    /// Block until the dictionaries are loaded. Tests use this so they don't race
    /// the loader thread.
    #[cfg(test)]
    pub fn wait_until_loaded(&mut self) {
        self.wake();
        if self.loading {
            if let Some(Ok(dict)) = self.updates.as_ref().map(Receiver::recv) {
                self.use_dictionary(dict);
            }
            self.loading = false;
        }
    }
}

/// What an output means to a window that is taking strokes, when it is one of its controls.
fn window_key(output: &StenoOutput) -> Option<LookupKey> {
    let in_text = |text: &str| {
        let blank = text.trim_matches(' ');
        match blank {
            "\n" => Some(LookupKey::Enter),
            "\t" => Some(LookupKey::Next),
            _ => None,
        }
    };
    let in_keys = |keys: &[(KeyCode, bool)]| {
        keys.iter().find_map(|&(key, _)| match key {
            KeyCode::KC_ENT => Some(LookupKey::Enter),
            KeyCode::KC_TAB => Some(LookupKey::Next),
            KeyCode::KC_ESC => Some(LookupKey::Close),
            KeyCode::KC_UP => Some(LookupKey::Up),
            KeyCode::KC_DOWN => Some(LookupKey::Down),
            KeyCode::KC_BSPC => Some(LookupKey::Backspace),
            _ => None,
        })
    };
    match output {
        StenoOutput::Type(text) | StenoOutput::Retype { text, .. } => in_text(text),
        StenoOutput::Ops(ops) => ops.iter().find_map(|op| match op {
            OutputOp::Text(text) => in_text(text),
            OutputOp::Keys(keys) => in_keys(keys),
            _ => None,
        }),
    }
}

/// Whether an output is nothing but engine commands: no text, no keys, no backspaces.
fn is_command_only(output: Option<&StenoOutput>) -> bool {
    match output {
        Some(StenoOutput::Ops(ops)) => {
            !ops.is_empty() && ops.iter().all(|op| matches!(op, OutputOp::Command(_)))
        }
        _ => false,
    }
}

/// Whether an output is nothing but overlay controls (`{:overlay:toggle}`, `{:tape:clear}`, ...).
fn is_control_only(output: Option<&StenoOutput>) -> bool {
    let prefix = format!("{}:", super::overlay_control::COMMAND);
    let engine_prefix = format!("{}:", super::engine_control::COMMAND);
    match output {
        Some(StenoOutput::Ops(ops)) => {
            !ops.is_empty()
                && ops.iter().all(|op| {
                    matches!(op, OutputOp::Command(c)
                        if c.starts_with(&prefix) || c.starts_with(&engine_prefix))
                })
        }
        _ => false,
    }
}

#[cfg(test)]
impl StenoEngine {
    /// An engine over `dict`, keys from the qwerty preset with `overrides`, writing no tape:
    /// for a test to drive key by key.
    pub(crate) fn for_tests(
        dict: Dictionary,
        overrides: &HashMap<String, crate::config::KeyAction>,
    ) -> Self {
        use super::layout::build_key_map;
        let too_small = !dict.has_at_least(super::setup::MIN_REAL_DICTIONARY);
        Self {
            keys: build_key_map(&preset("qwerty").unwrap(), overrides).unwrap(),
            held_keys: HashSet::new(),
            machine_held: 0,
            machine_ignored: 0,
            chord: ChordState::new(),
            timing: Timing::default(),
            last: None,
            arming: None,
            repeating: None,
            translator: Translator::new(dict),
            updates: None,
            defined: Vec::new(),
            loading: false,
            too_small,
            backlog: Vec::new(),
            tape: None,
            disabled_in_game_mode: true,
            hub: OverlayHub::global(),
            lookup: None,
            window_translator: None,
            once_armed_at: None,
            lookup_search: None,
            notation: Notation::plain(Layout::plover()),
            layout: Layout::plover(),
            outline: super::outline_control::Mode::Off,
            raw_shadow: None,
            resolution: None,
            line_style: None,
            pass_next: false,
            outline_each: None,
            wrap_each: None,
            outline_seen: 0,
            captured: None,
            last_display: None,
            leave_requested: false,
            fresh_on_enter: false,
            discard_on_leave: false,
            label: String::new(),
            source: None,
            unloaded: false,
            scope: live::Scope::default(),
            epoch: 0,
            launcher: Launcher::new(
                HashMap::new(),
                std::sync::Arc::new(super::run_control::UserRunner {
                    config_dir: PathBuf::new(),
                    uid: None,
                }),
            ),
            preview: Preview::Off,
            peeking: false,
        }
    }

    /// Give the tape the notation in use, as a dictionary arriving with a new one does: for a
    /// test that put in a tape of its own after the dictionaries loaded.
    pub(crate) fn notation_to_tape(&mut self) {
        if let Some(tape) = &mut self.tape {
            tape.set_notation(self.notation.clone());
        }
    }

    /// The stroke bits each physical key presses.
    pub(crate) fn key_map(&self) -> &HashMap<KeyCode, u32> {
        &self.keys
    }
}

/// Several outputs combined into one, so a backlog replays as a single edit. Typing that a later
/// output deletes again is never sent.
#[derive(Default)]
struct Merged {
    ops: Vec<OutputOp>,
}

impl Merged {
    fn push(&mut self, output: StenoOutput) {
        for op in output.into_ops() {
            let OutputOp::Backspaces(count) = op else {
                self.ops.push(op);
                continue;
            };
            let mut remaining = count;
            // Take back what this backlog typed first; the rest was already on screen
            while remaining > 0 {
                let Some(OutputOp::Text(text)) = self.ops.last_mut() else {
                    break;
                };
                let len = text.chars().count();
                if len > remaining {
                    *text = text.chars().take(len - remaining).collect();
                    remaining = 0;
                } else {
                    remaining -= len;
                    self.ops.pop();
                }
            }
            if remaining > 0 {
                self.ops.push(OutputOp::Backspaces(remaining));
            }
        }
    }

    fn finish(self) -> Option<StenoOutput> {
        StenoOutput::from_ops(self.ops)
    }
}

/// The `'key':value` pairs of a Python dictionary body, with quotes taken off. Commas inside
/// quotes don't separate pairs.
fn config_pairs(args: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut part = String::new();
    let mut quote: Option<char> = None;
    let mut push = |part: &mut String| {
        if let Some((key, value)) = part.split_once(':') {
            let clean = |text: &str| text.trim().trim_matches(['\'', '"']).to_string();
            pairs.push((clean(key), clean(value)));
        }
        part.clear();
    };
    for c in args.chars() {
        match (c, quote) {
            ('\'' | '"', None) => {
                quote = Some(c);
                part.push(c);
            }
            (c2, Some(q)) if c2 == q => {
                quote = None;
                part.push(c2);
            }
            (',', None) => push(&mut part),
            _ => part.push(c),
        }
    }
    push(&mut part);
    pairs
}

/// Resolve a dictionary path from config: `~/` goes to `home`, relative paths to `config_dir`.
#[must_use]
pub fn resolve_dictionary_path(raw: &str, config_dir: &Path, home: Option<&Path>) -> PathBuf {
    if let (Some(rest), Some(home)) = (raw.strip_prefix("~/"), home) {
        return home.join(rest);
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        config_dir.join(path)
    }
}

/// Whether a stroke whose entry is `entry` runs in a modal outline mode (raw mode, the `each`
/// forms) instead of being typed as its outline. What only changes what is seen runs, always:
/// the overlay, tape and keyboard views, the lookup, leaving the layer. So do the modes' own
/// controls (raw mode, the `each` forms, `{:normal}`, `{:normal:next}`, the wrap mode) and undo
/// and redo, however a theory spells them. Everything that writes is steno to read: words,
/// other commands, and the one-shot outline commands.
fn runs_in_raw_mode(entry: &super::outline_control::Entry) -> bool {
    let super::outline_control::Entry::Found(text) = entry else {
        return false;
    };
    let text = text.to_ascii_lowercase();
    let text = text.trim();
    let modal_outline = text.contains("{:outline:") && text.contains(":each}");
    modal_outline
        || text.starts_with("=undo")
        || text.starts_with("=redo")
        || [
            "{:outline:raw",
            "{:normal",
            "{:surround:each:",
            "{:undo",
            "{:redo",
            // What only changes what is seen, or where the keys go
            "{:overlay:",
            "{:tape:",
            "{:keyboard:",
            "{:lookup",
            "{plover:lookup",
            "{:engine:",
        ]
        .iter()
        .any(|control| text.contains(control))
}

/// What `stroke` resolves to on `shadow`, struck there: the text it adds (or, where it takes
/// earlier text back and types over it, the text now there), `(none)` for nothing.
fn resolve(shadow: &mut super::translate::Translator, stroke: u32) -> String {
    let before = shadow.text();
    let _ = shadow.stroke(stroke);
    resolved_text(&before, &shadow.text())
}

/// The text `after` has beyond `before`, or all of `after` where it does not carry on from it.
fn resolved_text(before: &str, after: &str) -> String {
    let added = after.strip_prefix(before).unwrap_or(after).trim();
    if added.is_empty() {
        "(none)".to_owned()
    } else {
        added.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steno::translate::UNDO_STROKE;

    fn engine_with_dict(json: &str) -> StenoEngine {
        engine_with_dict_and_overrides(json, &HashMap::new())
    }

    fn engine_with_dict_and_overrides(
        json: &str,
        overrides: &HashMap<String, crate::config::KeyAction>,
    ) -> StenoEngine {
        let mut dict = Dictionary::default();
        dict.merge_json(json, &Layout::plover()).unwrap();
        StenoEngine::for_tests(dict, overrides)
    }

    fn key_for(engine: &StenoEngine, bit: u32) -> KeyCode {
        *engine.keys.iter().find(|(_, b)| **b == bit).unwrap().0
    }

    #[test]
    fn combined_key_keeps_bits_that_another_held_key_still_presses() {
        // The default preset has no combined keys any more, but an override can still add
        // one, and the chord logic around it is unchanged.
        let mut overrides = HashMap::new();
        overrides.insert(
            "A-+O-".to_string(),
            crate::config::KeyAction::Key(KeyCode::KC_X),
        );
        let mut engine = engine_with_dict_and_overrides(r#"{"AO": "ao"}"#, &overrides);
        let now = Instant::now();
        let a_bit = 1 << crate::steno::layout::slot_by_name("A-").unwrap();
        let o_bit = 1 << crate::steno::layout::slot_by_name("O-").unwrap();
        let a_key = key_for(&engine, a_bit);
        let combined_key = key_for(&engine, a_bit | o_bit);

        // Letting go of the lone A- key must not lift A-, since the combined key still presses it
        engine.press(a_key, now);
        engine.press(combined_key, now);
        assert!(engine.release(a_key).is_none());
        // The combined key was the last one held, so the stroke A- O- completes
        let out = engine.release(combined_key);
        assert!(matches!(out, Some(StenoOutput::Type(ref text)) if text.trim() == "ao"));
    }

    #[test]
    fn chord_types_dictionary_text() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let now = Instant::now();
        let k = key_for(&engine, 1 << 2);
        let a = key_for(&engine, 1 << 7);
        let t = key_for(&engine, 1 << 18);
        engine.press(k, now);
        engine.press(a, now);
        engine.press(t, now);
        assert_eq!(engine.release(a), None);
        assert_eq!(engine.release(k), None);
        assert_eq!(
            engine.release(t),
            Some(StenoOutput::Type("cat".to_string()))
        );
    }

    #[test]
    fn a_chord_held_for_hours_is_sent_only_when_a_key_comes_up() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let now = Instant::now();
        let keys = [1 << 2, 1 << 7, 1 << 18].map(|bit| key_for(&engine, bit));
        for key in keys {
            engine.press(key, now);
        }
        // Hours later, still held: no tick sends it, and nothing asks to be woken for it
        let later = now + Duration::from_hours(6);
        let ticked = engine.tick(later);
        assert_eq!(ticked, None, "a held stroke was sent by the clock");
        assert_eq!(
            engine.next_deadline(),
            None,
            "nothing is due while keys are held"
        );
        assert_eq!(engine.release_at(keys[1], later), None);
        assert_eq!(engine.release_at(keys[0], later), None);
        // It still sends normally when the last key comes up
        assert_eq!(
            engine.release_at(keys[2], later),
            Some(StenoOutput::Type("cat".to_string()))
        );
    }

    #[test]
    fn unknown_stroke_types_its_keys() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let now = Instant::now();
        let k = key_for(&engine, 1 << 2);
        engine.press(k, now);
        assert_eq!(engine.release(k), Some(StenoOutput::Type("K-".into())));
    }

    #[test]
    fn strokes_made_before_the_dictionary_arrives_type_once_it_does() {
        let mut engine = engine_with_dict("{}");
        let (sender, updates) = std::sync::mpsc::channel();
        engine.updates = Some(updates);
        engine.loading = true;
        engine.translator = Translator::new(Dictionary::default());

        let now = Instant::now();
        let keys = [1 << 2, 1 << 7, 1 << 18].map(|bit| key_for(&engine, bit));
        for key in keys {
            engine.press(key, now);
        }
        for key in keys {
            // Still loading, so the stroke waits in the backlog
            assert_eq!(engine.release(key), None);
        }

        let mut dict = Dictionary::default();
        dict.merge_json(r#"{"KAT": "cat"}"#, &Layout::plover())
            .unwrap();
        sender.send(Arc::new(Chain::from(dict))).unwrap();
        assert_eq!(engine.tick(now), Some(StenoOutput::Type("cat".to_string())));
    }

    #[test]
    fn owns_only_stroke_keys() {
        let engine = engine_with_dict("{}");
        let k = key_for(&engine, 1 << 2);
        assert!(engine.owns(k));
        assert!(!engine.owns(KeyCode::KC_ESC));
    }

    #[test]
    fn dictionary_paths_resolve() {
        let config_dir = Path::new("/etc/keymux");
        let home = Path::new("/home/alice");
        assert_eq!(
            resolve_dictionary_path("~/steno/main.json", config_dir, Some(home)),
            PathBuf::from("/home/alice/steno/main.json")
        );
        assert_eq!(
            resolve_dictionary_path("main.json", config_dir, Some(home)),
            PathBuf::from("/etc/keymux/main.json")
        );
        assert_eq!(
            resolve_dictionary_path("/usr/share/x.json", config_dir, Some(home)),
            PathBuf::from("/usr/share/x.json")
        );
    }

    #[test]
    fn from_config_rejects_unknown_preset() {
        let config = StenoConfig {
            layout: "dvorak".to_string(),
            extra_keys: Vec::new(),
            join_keys: Vec::new(),
            layout_overrides: HashMap::new(),
            dictionaries: Vec::new(),
            plugin_deadline_ms: 30,
            translation_timeout_ms: None,
            spaces_after: false,
            start_attached: true,
            start_capitalized: false,
            double_tap_window_ms: 300,
            repeat_delay_ms: 300,
            repeat_rate_ms: 40,
            disable_repeat: false,
            disable_first_up: false,
            disable_transparent: false,
            undo_stops_at_barrier: true,
            fresh_on_enter: false,
            disable_typing_history: false,
            typing_layout: "us".to_string(),
            leave_mid_stroke: crate::config::LeaveMidStroke::default(),
        };
        let history =
            crate::steno::journal::new_shared(crate::steno::formatter::Formatter::default());
        let err = StenoEngine::from_config(&config, true, Path::new("."), None, &history, "test")
            .unwrap_err();
        assert!(err.to_string().contains("unknown steno layout preset"));
    }

    #[test]
    fn backlogged_key_presses_and_text_all_come_out_in_order() {
        use crate::keycode::KeyCode;
        let press = |key| OutputOp::Keys(vec![(key, true), (key, false)]);
        let mut merged = Merged::default();
        merged.push(StenoOutput::Ops(vec![press(KeyCode::KC_LEFT)]));
        merged.push(StenoOutput::Type("cat".into()));
        merged.push(StenoOutput::Ops(vec![press(KeyCode::KC_RGHT)]));
        assert_eq!(
            merged.finish(),
            Some(StenoOutput::Ops(vec![
                press(KeyCode::KC_LEFT),
                OutputOp::Text("cat".into()),
                press(KeyCode::KC_RGHT),
            ]))
        );
    }

    #[test]
    fn backlogged_typing_that_a_later_output_deletes_is_never_sent() {
        let mut merged = Merged::default();
        merged.push(StenoOutput::Type("per".into()));
        merged.push(StenoOutput::Retype {
            backspaces: 3,
            text: "perfect".into(),
        });
        merged.push(StenoOutput::Retype {
            backspaces: 2,
            text: String::new(),
        });
        assert_eq!(merged.finish(), Some(StenoOutput::Type("perfe".into())));

        let mut merged = Merged::default();
        merged.push(StenoOutput::Type("ab".into()));
        merged.push(StenoOutput::Retype {
            backspaces: 5,
            text: "x".into(),
        });
        // Three of the five were already on screen
        assert_eq!(
            merged.finish(),
            Some(StenoOutput::Retype {
                backspaces: 3,
                text: "x".into()
            })
        );
    }

    #[test]
    fn stroke_names_render_for_the_tape() {
        use crate::steno::layout::render_stroke;
        assert_eq!(render_stroke(1 << 2 | 1 << 7 | 1 << 18), "KAT");
    }

    fn kat_keys(engine: &StenoEngine) -> [KeyCode; 3] {
        [1 << 2, 1 << 7, 1 << 18].map(|bit| key_for(engine, bit))
    }

    fn typed(output: Option<StenoOutput>) -> String {
        match output {
            Some(StenoOutput::Type(text)) => text,
            other => panic!("expected typed text, got {other:?}"),
        }
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a marker, not a format
    fn a_marked_stroke_is_sent_when_its_first_key_comes_up_and_rearms_on_the_next_key() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat{:firstup}"}"#);
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert!(typed(engine.release(t)).contains("cat"));
        // The keys still down alone send nothing
        assert_eq!(engine.release(a), None);
        // Another key with the one still held is a stroke of its own
        engine.press(a, now);
        engine.press(t, now);
        assert!(typed(engine.release(t)).contains("cat"));
        assert_eq!(engine.release(a), None);
        assert_eq!(engine.release(k), None);
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a marker, not a format
    fn tapping_one_key_again_while_the_rest_are_held_repeats_the_stroke() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat{:firstup}"}"#);
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert!(typed(engine.release(t)).contains("cat"));
        for _ in 0..3 {
            engine.press(t, now);
            assert!(typed(engine.release(t)).contains("cat"));
        }
        assert_eq!(engine.release(a), None);
        assert_eq!(engine.release(k), None);
    }

    const EXCEPT_DICT: &str = r#"{"KAT": "cat{:firstup:except=-T}"}"#;

    #[test]
    fn lifting_an_exempt_key_first_sends_nothing_and_the_first_other_key_up_sends_the_whole_stroke()
    {
        let mut engine = engine_with_dict(EXCEPT_DICT);
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert_eq!(engine.release(t), None);
        // Pressing the exempt key again changes nothing: it is still part of the stroke
        engine.press(t, now);
        assert_eq!(engine.release(t), None);
        assert!(typed(engine.release(a)).contains("cat"));
        // Held keys now wait as with plain `{:firstup}`
        assert_eq!(engine.release(k), None);
    }

    #[test]
    fn an_exception_list_sends_on_the_first_other_key_while_the_exempt_key_is_still_down() {
        let mut engine = engine_with_dict(EXCEPT_DICT);
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert!(typed(engine.release(k)).contains("cat"));
        assert_eq!(engine.release(a), None);
        assert_eq!(engine.release(t), None);
    }

    #[test]
    fn a_chord_of_only_exempt_keys_is_sent_on_the_last_key_up() {
        let mut engine = engine_with_dict(r#"{"T": "tee{:firstup:except=T}"}"#);
        let t = key_for(
            &engine,
            1 << crate::steno::layout::slot_by_name("T-").unwrap(),
        );
        engine.press(t, Instant::now());
        assert!(typed(engine.release(t)).contains("tee"));
    }

    #[test]
    fn an_exception_list_is_ignored_when_first_up_is_disabled() {
        let mut engine = engine_with_dict(EXCEPT_DICT);
        engine.timing.first_up = false;
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert_eq!(engine.release(k), None);
        assert_eq!(engine.release(a), None);
        assert!(typed(engine.release(t)).contains("cat"));
    }

    #[test]
    fn an_unmarked_stroke_still_waits_for_its_last_key() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert_eq!(engine.release(t), None);
        assert_eq!(engine.release(a), None);
        assert!(typed(engine.release(k)).contains("cat"));
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a marker, not a format
    fn the_marker_can_be_turned_off() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat{:firstup}"}"#);
        engine.timing.first_up = false;
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        assert_eq!(engine.release(t), None);
        assert_eq!(engine.release(a), None);
        assert!(typed(engine.release(k)).contains("cat"));
    }

    fn tap(
        engine: &mut StenoEngine,
        keys: [KeyCode; 3],
        down: Instant,
        up: Instant,
    ) -> Option<StenoOutput> {
        for key in keys {
            engine.press(key, down);
        }
        let mut out = None;
        for key in keys {
            out = engine.release_at(key, up).or(out);
        }
        out
    }

    #[test]
    fn a_late_plugin_reading_lands_on_a_tick_and_goes_on_the_tape() {
        let (go, gate) = std::sync::mpsc::channel::<()>();
        // A dictionary of one entry: with none at all, no stroke is looked up anywhere
        let mut dict = Dictionary::default();
        dict.merge_json(r#"{"TKOG": "dog"}"#, &Layout::plover())
            .unwrap();
        let chain = Chain::test_with_reader(
            dict,
            Layout::plover(),
            Box::new(
                move |outline: &str, _: &str, _: Option<&crate::steno::strokes::Window>| {
                    let _ = gate.recv();
                    Some(outline.to_lowercase())
                },
            ),
        );
        let mut engine = engine_with_dict("{}");
        engine.translator = Translator::with_shared(
            Arc::new(chain),
            super::super::formatter::Options {
                start_attached: true,
                ..super::super::formatter::Options::default()
            },
        );
        engine
            .translator
            .set_plugin_deadline(Duration::from_millis(5));
        let dir = crate::test_dir::TestDir::new("keymux-engine-late");
        let path = dir.join("tape.txt");
        engine.tape = Some(tape::Tape::with_layout(path.clone(), Layout::plover()));
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.set_hub(hub);
        let keys = kat_keys(&engine);
        let t0 = Instant::now();
        let raw = typed(tap(&mut engine, keys, t0, t0 + Duration::from_millis(30)));
        // As its keys, the way any stroke that matched nothing is typed
        assert_eq!(raw, "KA-T", "typed at once, without the reading");
        let due = engine.next_deadline().expect("the engine looks again soon");
        assert!(due <= Instant::now() + LATE_POLL);
        assert_eq!(engine.tick(Instant::now()), None, "not in yet");
        go.send(()).unwrap();
        let started = Instant::now();
        let replaced = loop {
            if let Some(output) = engine.tick(Instant::now()) {
                break output;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "never landed");
            std::thread::yield_now();
        };
        assert_eq!(engine.translator.text(), "kat");
        assert!(
            matches!(replaced, StenoOutput::Retype { backspaces: 4, ref text } if text == "kat"),
            "{replaced:?}"
        );
        assert_eq!(engine.next_deadline(), None, "nothing more to look for");
        engine.tape.as_ref().unwrap().flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        // A miss says what it typed after its `?`
        assert!(
            lines[0].contains("KAT") && lines[0].ends_with("? \"KA-T\""),
            "{text}"
        );
        assert!(
            lines[1].contains("late") && lines[1].ends_with("plugin:reader \"kat\""),
            "{text}"
        );
        // On the overlay, the late reading is a line of its own, and what the stroke typed
        // without it ("KA-T") is grey: taken back
        let tape = hub.snapshot().tape;
        assert_eq!(tape.len(), 2, "{tape:?}");
        assert!(tape[0].unmatched);
        assert_eq!(tape[0].gone, [[0, 4]]);
        assert_eq!((tape[1].stroke, tape[1].text.as_str()), (0, "-4 \"kat\""));
        assert!(tape[1].gone.is_empty(), "expected none");
        assert!(
            !tape[0].read && tape[1].read,
            "only the plugin's line is a reading: {tape:?}"
        );
    }

    #[test]
    fn the_overlay_previews_the_chord_held_and_the_release_types_it() {
        use super::super::preview::Kind;
        let mut engine = engine_with_dict(r#"{"KA": "ka", "KAT": "cat", "TP-PL": "{.}"}"#);
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.set_hub(hub);
        engine.set_preview_inline();
        let [k, a, t] = kat_keys(&engine);
        let t0 = Instant::now();
        let shown = |hub: &OverlayHub| hub.snapshot().preview.map(|p| (p.kind, p.text));
        engine.press(k, t0);
        assert_eq!(
            shown(hub),
            Some((Kind::Unmatched, String::new())),
            "K- alone is nothing"
        );
        engine.press(a, t0);
        assert_eq!(shown(hub), Some((Kind::Text, "ka".into())));
        engine.press(t, t0);
        assert_eq!(shown(hub), Some((Kind::Text, "cat".into())));
        // Letting go of a key keeps the chord, and its preview
        assert_eq!(engine.release_at(t, t0), None);
        assert_eq!(shown(hub), Some((Kind::Text, "cat".into())));
        let mut out = None;
        for key in [k, a] {
            out = engine.release_at(key, t0).or(out);
        }
        assert_eq!(typed(out), "cat", "the release types what was previewed");
        assert_eq!(shown(hub), None, "the stroke went, and its preview with it");
        assert_eq!(hub.snapshot().chord, 0);
    }

    #[test]
    fn raw_mode_previews_what_the_chord_resolves_to_and_marks_its_line() {
        use super::super::outline_control::{Mode, Style};
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.set_hub(hub);
        engine.set_preview_inline();
        engine.outline = Mode::Raw(Style::Keys);
        engine.raw_shadow = Some(engine.translator.shadow());
        engine.outline_changed();
        assert_eq!(hub.snapshot().outline, Some(true));
        let [k, a, t] = kat_keys(&engine);
        let t0 = Instant::now();
        for key in [k, a, t] {
            engine.press(key, t0);
        }
        // Before letting go: what it resolves to, not the notation it will type
        let shown = hub.snapshot().preview.map(|p| p.text);
        assert_eq!(shown.as_deref(), Some("cat"));
        let mut out = None;
        for key in [k, a, t] {
            out = engine.release_at(key, t0).or(out);
        }
        assert_eq!(typed(out), "KAT");
        let tape = hub.snapshot().tape;
        assert_eq!(
            tape.back().unwrap().outline,
            Some(true),
            "keys written plain"
        );
        // Normal again: the preview is the real one, and the line carries no mark
        engine.normal();
        assert_eq!(hub.snapshot().outline, None);
        for key in [k, a, t] {
            engine.press(key, t0);
        }
        assert_eq!(
            hub.snapshot().preview.map(|p| p.text).as_deref(),
            Some("cat")
        );
    }

    /// Real key timing, through the real preview thread: T, P, H, A, O, E, U, -T pressed one by
    /// one about 19 ms apart (about 150 ms in all), an overlay subscribed the way `keymux
    /// overlay` is. Every key's preview reaches the hub before the next key goes down, and the
    /// overlay draws it (its frame skip counts the preview), all before any key comes up.
    #[test]
    fn each_key_held_is_previewed_and_drawn_before_the_next_key_and_before_any_release() {
        use super::super::overlay::OverlaySnapshot;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Mutex;
        const GAP: Duration = Duration::from_millis(19);
        let mut engine = engine_with_dict(
            r#"{"T": "it", "TP": "if", "TPH": "in", "TPHAO": "no", "TPHAOE": "knee",
                "TPHAOEU": "nigh", "TPHAOEUT": "night"}"#,
        );
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.set_hub(hub);
        engine.set_preview(true);
        let layout = Layout::plover();
        let keys = ["T", "P", "H", "A", "O", "E", "U", "-T"]
            .map(|key| layout.parse_stroke(key).unwrap())
            .map(|bit| (bit, key_for(&engine, bit)));
        // (chord, what the live line shows) for each key down so far
        let expected = ["it", "if", "in", "?", "no", "knee", "nigh", "night"];

        // The overlay's subscription (see `ipc::serve_overlay`): every newer frame, as it comes
        let frames: Mutex<Vec<(Instant, OverlaySnapshot)>> = Mutex::default();
        let stop = AtomicBool::new(false);
        let watching = hub.watch();
        let mut pressed_at = Vec::new();
        // The first frame number is taken here, not in the watcher, and the keys wait until the
        // watcher runs: a slow machine that starts the thread late must not lose the first frames.
        let start = hub.snapshot().generation;
        let ready = std::sync::Barrier::new(2);
        let released_at = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut seen = start;
                ready.wait();
                while !stop.load(Ordering::Acquire) {
                    if let Some(frame) = hub.wait_newer(seen, Duration::from_millis(5), &stop) {
                        seen = frame.generation;
                        frames.lock().unwrap().push((Instant::now(), frame));
                    }
                }
            });
            ready.wait();
            for (_, key) in keys {
                pressed_at.push(Instant::now());
                engine.press(key, Instant::now());
                std::thread::sleep(GAP);
            }
            let released_at = Instant::now();
            let mut out = None;
            for (_, key) in keys {
                out = engine.release_at(key, Instant::now()).or(out);
            }
            assert_eq!(typed(out), "night", "the release types the last preview");
            std::thread::sleep(GAP);
            stop.store(true, Ordering::Release);
            hub.wake();
            released_at
        });
        drop(watching);
        let frames = frames.into_inner().unwrap();

        let mut chord = 0;
        for (i, ((bit, _), want)) in keys.iter().zip(expected).enumerate() {
            chord |= bit;
            let pressed = pressed_at[i];
            let next = pressed_at.get(i + 1).copied().unwrap_or(released_at);
            let shown = frames.iter().find(|(_, f)| {
                f.chord == chord
                    && f.preview
                        .as_ref()
                        .is_some_and(|p| p.chord == chord && p.shown() == want)
            });
            let Some((at, _)) = shown else {
                panic!("no frame previewed key {i} ({want}): {frames:#?}");
            };
            assert!(
                *at < next,
                "key {i}'s preview came {:?} after it went down, after the next key ({GAP:?})",
                *at - pressed
            );
            assert!(*at < released_at, "before any release");
        }

        // The overlay's side: a frame it would skip as unchanged is never drawn. Each key's
        // preview must be on a frame that is drawn, before the release.
        #[cfg(feature = "overlay")]
        {
            let mut latest = OverlaySnapshot::default();
            let mut drawn = Vec::new();
            for (at, frame) in &frames {
                if !crate::overlay::same_on_screen(&latest, frame) {
                    drawn.push((*at, frame.clone()));
                }
                latest = frame.clone();
            }
            let mut chord = 0;
            for (i, ((bit, _), want)) in keys.iter().zip(expected).enumerate() {
                chord |= bit;
                assert!(
                    drawn.iter().any(|(at, f)| *at < released_at
                        && f.chord == chord
                        && f.preview
                            .as_ref()
                            .is_some_and(|p| p.chord == chord && p.shown() == want)),
                    "the overlay never draws key {i}'s preview ({want}) while it is held"
                );
            }
        }
    }

    #[test]
    fn a_stroke_a_plugin_read_is_flagged_on_the_overlay_tape_and_a_dictionary_entry_is_not() {
        let mut dict = Dictionary::default();
        dict.merge_json(r#"{"TKOG": "dog"}"#, &Layout::plover())
            .unwrap();
        let chain = Chain::test_with_reader(
            dict,
            Layout::plover(),
            Box::new(
                |outline: &str, _: &str, _: Option<&crate::steno::strokes::Window>| {
                    Some(outline.to_lowercase())
                },
            ),
        );
        let mut engine = engine_with_dict("{}");
        engine.translator =
            Translator::with_shared(Arc::new(chain), super::super::formatter::Options::default());
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.set_hub(hub);
        let t0 = Instant::now();
        let keys = kat_keys(&engine);
        let _ = tap(&mut engine, keys, t0, t0 + Duration::from_millis(30));
        let tape = hub.snapshot().tape;
        assert_eq!(tape.len(), 1, "{tape:?}");
        assert!(tape[0].read && tape[0].output().contains("kat"), "{tape:?}");
    }

    #[test]
    fn an_outline_the_notation_writes_its_own_way_splits_all_its_tape_lines() {
        let splits = |hub: &OverlayHub| -> Vec<Option<Vec<u32>>> {
            hub.snapshot()
                .tape
                .iter()
                .map(|e| e.split.clone())
                .collect()
        };
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        for file in [None, Some(r#"{"outlines": {"KAT/KAT": "KAT/KAT"}}"#)] {
            let mut engine = engine_with_dict(r#"{"KAT": "cat", "KAT/KAT": "cats"}"#);
            let hub: &'static OverlayHub = Box::leak(Box::default());
            engine.set_hub(hub);
            if let Some(file) = file {
                engine.notation = Notation::from_json(Layout::plover(), file).unwrap();
            }
            let keys = kat_keys(&engine);
            let _ = tap(&mut engine, keys, t0, t0 + ms(30));
            assert_eq!(splits(hub), [None], "a lone KAT is the table's");
            let _ = tap(&mut engine, keys, t0 + ms(400), t0 + ms(430));
            if file.is_some() {
                // KAT/KAT is an entry of the file's own: both of its lines take its split
                assert_eq!(splits(hub), [Some(vec![]), Some(vec![])]);
            } else {
                assert_eq!(splits(hub), [None, None], "no file: nothing is split");
            }
        }
    }

    #[test]
    fn tap_then_press_and_hold_repeats_until_released() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        assert!(typed(tap(&mut engine, keys, t0, t0 + ms(50))).contains("cat"));
        // Pressed again soon after, and held
        let second = t0 + ms(150);
        for key in keys {
            engine.press(key, second);
        }
        assert_eq!(engine.tick(second + ms(200)), None);
        assert!(typed(engine.tick(second + ms(310))).contains("cat"));
        assert_eq!(engine.tick(second + ms(330)), None);
        assert!(typed(engine.tick(second + ms(360))).contains("cat"));
        // No time limit: still going a minute later
        assert!(typed(engine.tick(second + ms(60_000))).contains("cat"));
        // Letting go sends nothing more, and ends it
        for key in keys {
            assert_eq!(engine.release_at(key, second + ms(60_010)), None);
        }
        assert_eq!(engine.tick(second + ms(60_100)), None);
    }

    #[test]
    fn a_held_repeat_is_one_tape_line_with_a_count() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.hub = hub;
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, keys, t0, t0 + ms(50));
        let second = t0 + ms(150);
        for key in keys {
            engine.press(key, second);
        }
        // The first repeat once held long enough, then three more
        for at in [310, 360, 400, 440] {
            assert!(typed(engine.tick(second + ms(at))).contains("cat"));
        }
        // One line for the tap and all its repeats, which counts them
        let tape = hub.snapshot().tape;
        assert_eq!(tape.len(), 1, "{tape:?}");
        assert_eq!(tape[0].repeats, 4);
        // Letting go ends it: tapping the stroke again is a line of its own
        for key in keys {
            engine.release_at(key, second + ms(450));
        }
        tap(&mut engine, keys, second + ms(1000), second + ms(1050));
        assert_eq!(hub.snapshot().tape.len(), 2);
    }

    /// Strike `keys` at `at`: down, and up 30 ms later.
    fn strike_keys(engine: &mut StenoEngine, keys: &[KeyCode], at: Instant) {
        for &key in keys {
            engine.press(key, at);
        }
        for &key in keys {
            let _ = engine.release_at(key, at + Duration::from_millis(30));
        }
    }

    /// Tap `keys` at `at`, press them again and hold them for `repeats` repeats, then let go.
    /// Returns when they came up.
    fn hold_keys(engine: &mut StenoEngine, keys: &[KeyCode], at: Instant, repeats: u64) -> Instant {
        let ms = Duration::from_millis;
        strike_keys(engine, keys, at);
        let second = at + ms(150);
        for &key in keys {
            engine.press(key, second);
        }
        // The first repeat once held for the repeat delay, then one every 40 ms
        let mut now = second;
        for n in 0..repeats {
            now = second + ms(310 + 40 * n);
            assert!(engine.tick(now).is_some(), "repeat {n} was not sent");
        }
        let up = now + ms(5);
        for &key in keys {
            assert_eq!(engine.release_at(key, up), None);
        }
        up
    }

    #[test]
    fn one_undo_takes_back_a_held_repeat_whole() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat", "A": "ay"}"#);
        let kat = kat_keys(&engine);
        let a = [key_for(&engine, 1 << 7)];
        let star = [key_for(&engine, UNDO_STROKE)];
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        strike_keys(&mut engine, &a, t0);
        let up = hold_keys(&mut engine, &kat, t0 + ms(1000), 4);
        assert_eq!(engine.translator.text(), "ay cat cat cat cat cat");
        // The tap and its four repeats are one tape line, and one undo
        strike_keys(&mut engine, &star, up + ms(1000));
        assert_eq!(engine.translator.text(), "ay");
        // The next undo goes on to the stroke before
        strike_keys(&mut engine, &star, up + ms(2000));
        assert_eq!(engine.translator.text(), "");
    }

    #[test]
    fn a_stroke_after_a_held_repeat_is_undone_alone() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat", "A": "ay"}"#);
        let kat = kat_keys(&engine);
        let a = [key_for(&engine, 1 << 7)];
        let star = [key_for(&engine, UNDO_STROKE)];
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        let up = hold_keys(&mut engine, &kat, t0, 3);
        strike_keys(&mut engine, &a, up + ms(1000));
        assert_eq!(engine.translator.text(), "cat cat cat cat ay");
        strike_keys(&mut engine, &star, up + ms(2000));
        assert_eq!(engine.translator.text(), "cat cat cat cat");
        strike_keys(&mut engine, &star, up + ms(3000));
        assert_eq!(engine.translator.text(), "");
    }

    #[test]
    fn holding_undo_still_takes_back_one_thing_per_repeat() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat", "A": "ay"}"#);
        let kat = kat_keys(&engine);
        let a = [key_for(&engine, 1 << 7)];
        let star = [key_for(&engine, UNDO_STROKE)];
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        for n in 0..4 {
            strike_keys(&mut engine, &a, t0 + ms(1000 * n));
        }
        let up = hold_keys(&mut engine, &kat, t0 + ms(5000), 2);
        strike_keys(&mut engine, &a, up + ms(1000));
        assert_eq!(engine.translator.text(), "ay ay ay ay cat cat cat ay");
        // Tap `*` (the last "ay"), then hold it for three repeats: the run of cats, then two
        // of the "ay"s, one each
        hold_keys(&mut engine, &star, up + ms(2000), 3);
        assert_eq!(engine.translator.text(), "ay ay");
    }

    #[test]
    fn a_second_press_after_the_window_is_not_a_repeat() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, keys, t0, t0 + ms(50));
        let late = t0 + ms(500);
        for key in keys {
            engine.press(key, late);
        }
        assert_eq!(engine.tick(late + ms(900)), None);
    }

    #[test]
    fn a_second_press_of_another_stroke_is_not_a_repeat() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat", "KA": "ka"}"#);
        let [k, a, t] = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, [k, a, t], t0, t0 + ms(50));
        let second = t0 + ms(150);
        engine.press(k, second);
        engine.press(a, second);
        assert_eq!(engine.tick(second + ms(800)), None);
    }

    #[test]
    fn repeating_can_be_turned_off() {
        let mut engine = engine_with_dict(r#"{"KAT": "cat"}"#);
        engine.timing.repeat = false;
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, keys, t0, t0 + ms(50));
        for key in keys {
            engine.press(key, t0 + ms(150));
        }
        assert_eq!(engine.tick(t0 + ms(900)), None);
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
    fn a_command_stroke_never_repeats() {
        let mut engine = engine_with_dict(r#"{"KAT": "{:lookup}"}"#);
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, keys, t0, t0 + ms(50));
        for key in keys {
            engine.press(key, t0 + ms(150));
        }
        assert_eq!(engine.tick(t0 + ms(600)), None);
        assert!(engine.repeating.is_none() && engine.arming.is_none());
        assert_eq!(engine.tick(t0 + ms(900)), None);
    }

    #[test]
    fn only_a_stroke_that_is_nothing_but_commands_stays_off_the_tape() {
        let command = || OutputOp::Command("LOOKUP".to_owned());
        assert!(is_command_only(Some(&StenoOutput::Ops(vec![command()]))));
        assert!(is_command_only(Some(&StenoOutput::Ops(vec![
            command(),
            command()
        ]))));
        let with_text = StenoOutput::Ops(vec![command(), OutputOp::Text("a".to_owned())]);
        assert!(!is_command_only(Some(&with_text)));
        let with_backspace = StenoOutput::Ops(vec![OutputOp::Backspaces(1), command()]);
        assert!(!is_command_only(Some(&with_backspace)));
        assert!(!is_command_only(Some(&StenoOutput::Type("a".to_owned()))));
        assert!(!is_command_only(None));
    }

    fn engine_with_hub(json: &str) -> (StenoEngine, &'static OverlayHub) {
        let mut engine = engine_with_dict(json);
        let hub: &'static OverlayHub = Box::leak(Box::default());
        engine.hub = hub;
        (engine, hub)
    }

    fn stroke_of(text: &str) -> u32 {
        Layout::plover().parse_stroke(text).unwrap()
    }

    // A lykboard's strokes: what keymux does with a command the board's brain sent is what it does with its own stroke
    // of the same entry. The command strings are the ones the board sends (its `brain-core/tests/keyboard.rs`).

    /// An engine over `{"KAT": entry}` with its own hub, commands recorded.
    fn board_engine(
        entry: &str,
    ) -> (
        StenoEngine,
        &'static OverlayHub,
        std::sync::Arc<super::super::run_control::tests::Recorder>,
    ) {
        let entry = serde_json::to_string(entry).unwrap();
        let (mut engine, hub) = engine_with_hub(&format!(
            r#"{{"KAT": {entry}, "TKOG": "dog", "*": "=undo"}}"#
        ));
        let recorder = std::sync::Arc::new(super::super::run_control::tests::Recorder::default());
        engine.launcher = Launcher::new(
            HashMap::from([("screenshot".to_string(), "shoot".to_string())]),
            recorder.clone(),
        );
        (engine, hub, recorder)
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn a_boards_command_does_what_keymuxs_own_stroke_of_the_entry_does() {
        for (entry, command) in [
            ("{:lookup}", "lookup"),
            ("{PLOVER:LOOKUP}", "LOOKUP"),
            ("{:add_translation}", "add_translation"),
            ("{PLOVER:ADD_TRANSLATION}", "ADD_TRANSLATION"),
            ("{:lookup:open}", "overlay_control:lookup:open"),
            ("{:lookup:close}", "overlay_control:lookup:close"),
            ("{:lookup:toggle}", "overlay_control:lookup:toggle"),
            ("{:overlay:show}", "overlay_control:overlay:show"),
            ("{:overlay:hide}", "overlay_control:overlay:hide"),
            ("{:overlay:toggle}", "overlay_control:overlay:toggle"),
            ("{:keyboard:toggle}", "overlay_control:keyboard:toggle"),
            ("{:tape:toggle}", "overlay_control:tape:toggle"),
            ("{:tape:clear}", "overlay_control:tape:clear"),
            ("{:run:screenshot}", "run:screenshot"),
        ] {
            let (mut own, own_hub, own_ran) = board_engine(entry);
            let (mut board, board_hub, board_ran) = board_engine(entry);
            assert!(own.translate(stroke_of("KAT"), false).is_none(), "{entry}");
            board.board_command(command);
            let (a, b) = (own_hub.snapshot(), board_hub.snapshot());
            assert_eq!(a.lookup, b.lookup, "{entry}");
            assert_eq!(a.controls, b.controls, "{entry}");
            assert_eq!(own_ran.ran(), board_ran.ran(), "{entry}");
            assert_eq!(own.lookup_active(), board.lookup_active(), "{entry}");
        }
        let (mut board, _, ran) = board_engine("x");
        for never in ["shell:rm -rf x", "suspend", "set_config:'a':True", "normal"] {
            board.board_command(never);
        }
        assert!(ran.ran().is_empty() && !board.take_leave_request());
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn a_boards_strokes_type_into_the_open_lookup() {
        let (mut engine, hub, _) = board_engine("{:lookup}");
        engine.board_command("lookup");
        let now = Instant::now();
        let _ = engine.machine_keys(stroke_of("TKOG"), now);
        assert_eq!(engine.machine_keys(0, now), None, "nothing typed to the PC");
        assert_eq!(hub.snapshot().lookup.unwrap().query, "dog");
        let _ = engine.machine_keys(stroke_of("*"), now);
        let _ = engine.machine_keys(0, now);
        assert_eq!(hub.snapshot().lookup.unwrap().query, "");
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn a_translation_is_added_from_the_boards_strokes() {
        let (mut engine, _, _) = board_engine("cat");
        engine.board_command("add_translation");
        let now = Instant::now();
        let strike = |engine: &mut StenoEngine, bits| {
            let _ = engine.machine_keys(bits, now);
            assert_eq!(engine.machine_keys(0, now), None);
        };
        let (kat, tkog) = (stroke_of("KAT"), stroke_of("TKOG"));
        let new = stroke_of("STKPW");
        strike(&mut engine, new);
        assert!(engine.takes_strokes());
        // The text field: moved on to from the window, typed by the board's own keys
        let mut input = LookupInput::new(crate::steno::typing::TypingLayout::Us);
        engine.window_key_event(&mut input, KeyCode::KC_ENT, true);
        assert!(!engine.takes_strokes() && engine.lookup_active());
        // A stroke writes into the field, a key of the board does too
        strike(&mut engine, kat);
        engine.window_key_event(&mut input, KeyCode::KC_S, true);
        strike(&mut engine, tkog);
        engine.window_key_event(&mut input, KeyCode::KC_ENT, true);
        assert!(!engine.lookup_active(), "saved and closed");
        let out = engine.translate(new, false).map(StenoOutput::into_ops);
        assert_eq!(out, Some(vec![OutputOp::Text("cats dog".to_string())]));
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn the_boards_escape_closes_the_window_and_keeps_what_is_armed() {
        let (mut engine, _, _) = board_engine("{:surround:each:`}");
        engine.translate(stroke_of("KAT"), false);
        engine.board_command("lookup");
        engine.close_lookup();
        assert!(
            engine.wrap_each.is_some(),
            "closing a window is not {{:normal}}"
        );
    }

    #[test]
    fn the_boards_escape_closes_the_window() {
        let (mut engine, hub, _) = board_engine("x");
        engine.board_command("lookup");
        let mut input = LookupInput::new(crate::steno::typing::TypingLayout::Us);
        engine.window_key_event(&mut input, KeyCode::KC_ESC, true);
        assert!(!engine.lookup_active());
        assert_eq!(hub.snapshot().lookup, None);
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)]
    fn a_tape_peek_held_on_the_board_shows_the_tape_and_takes_no_line() {
        let (mut engine, hub, _) = board_engine("{:tape:peek}");
        let kat = stroke_of("KAT");
        engine.board_peek(kat);
        assert!(hub.snapshot().tape_peek);
        engine.board_peek(kat | stroke_of("TKOG"));
        assert!(hub.snapshot().tape_peek, "stays on while more keys join");
        engine.board_peek(0);
        assert!(!hub.snapshot().tape_peek);
        engine.show_board_stroke(kat, 0, "", false);
        assert!(hub.snapshot().tape.is_empty());
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // commands, not formats
    fn the_outline_is_struck_and_a_new_line_stroke_moves_on_to_the_text() {
        let (mut engine, hub) = engine_with_hub(
            r#"{"PHRUD": "{:add_translation}", "R-R": "{^~|\n^}", "*": "=undo", "KAT": "cat"}"#,
        );
        engine.translate(stroke_of("PHRUD"), false);
        assert!(engine.takes_strokes());
        let line = |hub: &OverlayHub| hub.snapshot().lookup.unwrap().rows[0].clone();
        // Nothing struck yet: R-R has nothing to move on from
        engine.translate(stroke_of("R-R"), false);
        assert!(engine.takes_strokes());
        for outline in ["KAT", "TKOG", "-T"] {
            assert!(engine.translate(stroke_of(outline), false).is_none());
        }
        engine.translate(stroke_of("*"), false);
        assert_eq!(line(hub).outline, "KAT/TKOG");
        engine.translate(stroke_of("R-R"), false);
        assert!(!engine.takes_strokes());
        // The outline stays on its line, with the text to be typed beside it
        assert_eq!(
            (line(hub).outline.as_str(), line(hub).text.as_str()),
            ("KAT/TKOG", "_")
        );
        // None of it reached the text
        assert_eq!(engine.translator.text(), "");
        engine.lookup_input(LookupKey::Char('x'));
        engine.lookup_input(LookupKey::Enter);
        assert!(!engine.lookup_active());
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // commands, not formats
    fn undoing_what_a_one_shot_wrap_wrapped_drops_the_wrap() {
        let (mut engine, _hub) = engine_with_hub(
            r#"{"WR*P": "{:transparent}{:surround:once:`}", "KAT": "cat", "TKOG": "dog", "*": "=undo"}"#,
        );
        let typed = |engine: &mut StenoEngine, strokes: &str| {
            for stroke in strokes.split(' ') {
                engine.translate(stroke_of(stroke), false);
            }
            engine.translator.text()
        };
        assert_eq!(typed(&mut engine, "KAT WR*P TKOG"), "cat `dog`");
        assert_eq!(typed(&mut engine, "*"), "cat");
        assert_eq!(typed(&mut engine, "TKOG"), "cat dog");
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
    fn enter_saves_once_there_is_an_outline_and_a_text() {
        let (mut engine, hub) = engine_with_hub(r#"{"PHRUD": "{:add_translation}", "KAT": "cat"}"#);
        engine.translate(stroke_of("PHRUD"), false);
        // Nothing to save yet: it stays open
        engine.lookup_input(LookupKey::Enter);
        assert!(engine.adding());
        engine.translate(stroke_of("KAT"), false);
        assert_eq!(hub.snapshot().lookup.unwrap().query, "Conflict");
        engine.lookup_input(LookupKey::Enter);
        assert!(!engine.takes_strokes());
        for c in "kit".chars() {
            engine.lookup_input(LookupKey::Char(c));
        }
        assert_eq!(hub.snapshot().lookup.unwrap().query, "Unique");
        hub.set_keys(stroke_of("R-R"), 0);
        engine.lookup_input(LookupKey::Enter);
        assert!(!engine.lookup_active());
        // The new entry types at once, over the one it replaced
        engine.translate(stroke_of("KAT"), false);
        assert_eq!(engine.translator.text(), "kit");
        let after = hub.snapshot();
        assert_eq!(after.lookup, None);
        assert_eq!((after.chord, after.held), (0, 0));
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
    fn the_lookup_stroke_is_a_transparent_line_on_the_tape_and_opens_the_lookup() {
        let (mut engine, hub) = engine_with_hub(r#"{"PHRUP": "{:lookup}", "KAT": "cat"}"#);
        engine.translate(stroke_of("KAT"), false);
        engine.translate(stroke_of("PHRUP"), false);
        assert!(engine.lookup_active());
        let tape = hub.snapshot().tape;
        assert_eq!(tape.len(), 2);
        assert!(!tape[0].transparent);
        assert!(tape[1].transparent);
        assert!(tape[1].text.contains("lookup"), "{:?}", tape[1].text);
        // Nothing was added to the text, and the next word carries on from "cat"
        engine.close_lookup();
        engine.translate(stroke_of("KAT"), false);
        assert_eq!(engine.translator.text(), "cat cat");
    }

    #[test]
    fn a_phrase_written_a_word_at_a_time_is_suggested_as_its_shorter_outline() {
        let (mut engine, hub) = engine_with_hub(
            r#"{"-T": "the", "EU": "I", "WAUPBT": "want", "TO": "to", "EUPB": "I want", "EUPBT": "I want to"}"#,
        );
        engine.translate(stroke_of("EU"), false);
        let tape = hub.snapshot().tape;
        assert!(
            !tape[0].text.contains('>'),
            "one stroke is as short as it gets: {tape:?}"
        );
        engine.translate(stroke_of("WAUPBT"), false);
        let tape = hub.snapshot().tape;
        assert!(
            tape[1].text.ends_with("  2>EUPB"),
            "the pair has a one-stroke phrase: {tape:?}"
        );
        engine.translate(stroke_of("TO"), false);
        let tape = hub.snapshot().tape;
        assert!(
            tape[2].text.ends_with("  3>EUPBT"),
            "the longest phrase with a saving wins: {tape:?}"
        );
        // The hint is not output: what the line typed is what it typed
        assert_eq!(
            crate::steno::erasure::typed_len(&crate::steno::erasure::pieces(tape[2].output())),
            " to".chars().count()
        );
    }

    #[test]
    fn a_word_already_written_the_shortest_way_is_not_suggested_and_an_undo_is_not_either() {
        let (mut engine, hub) =
            engine_with_hub(r#"{"-T": "the", "EUPB": "I want", "KAT": "cat", "*": "=undo"}"#);
        engine.translate(stroke_of("EUPB"), false);
        engine.translate(stroke_of("KAT"), false);
        engine.translate(stroke_of("*"), false);
        let tape = hub.snapshot().tape;
        assert!(tape.iter().all(|line| !line.text.contains('>')), "{tape:?}");
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
    fn with_the_classes_off_the_lookup_stroke_is_off_the_tape_as_before() {
        let (mut engine, hub) = engine_with_hub(r#"{"PHRUP": "{:lookup}"}"#);
        engine.translator.set_stroke_classes(false);
        engine.translate(stroke_of("PHRUP"), false);
        assert!(engine.lookup_active());
        assert!(hub.snapshot().tape.is_empty());
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // commands, not formats
    fn native_and_legacy_commands_leave_the_layer_and_the_tape_shows_the_native_name() {
        let (mut engine, hub) = engine_with_hub(
            r#"{"A": "{:engine:toggle}", "E": "{PLOVER:SUSPEND}", "O": "{:engine:suspend}", "PHRUP": "{:lookup}", "KAT": "cat"}"#,
        );
        for outline in ["A", "E", "O"] {
            assert!(!engine.take_leave_request(), "{outline}");
            engine.translate(stroke_of(outline), false);
            assert!(
                engine.take_leave_request(),
                "{outline} asks to leave the layer"
            );
        }
        engine.translate(stroke_of("PHRUP"), false);
        assert!(engine.lookup_active());
        let lines: Vec<String> = hub
            .snapshot()
            .tape
            .iter()
            .map(|line| line.text.clone())
            .collect();
        assert!(
            lines
                .iter()
                .all(|line| !line.to_lowercase().contains("plover")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("{:lookup}")),
            "{lines:?}"
        );
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // markers, not formats
    fn a_transparent_stroke_sent_on_its_first_key_up_leaves_the_text_and_spacing_alone() {
        let (mut engine, hub) =
            engine_with_hub(r#"{"TKOG": "dog", "KAT": "{:transparent}{:firstup}{plover:focus}"}"#);
        engine.translate(stroke_of("TKOG"), false);
        let [k, a, t] = kat_keys(&engine);
        let now = Instant::now();
        for key in [k, a, t] {
            engine.press(key, now);
        }
        // Sent on the first key up, with the others still held; a transparent line, no output
        assert_eq!(engine.release(t), None);
        assert_eq!(hub.snapshot().tape.len(), 2);
        assert!(hub.snapshot().tape[1].transparent);
        // Tapping a held key again is another transparent stroke
        engine.press(t, now);
        assert_eq!(engine.release(t), None);
        assert_eq!(hub.snapshot().tape.len(), 3);
        assert_eq!(engine.release(a), None);
        assert_eq!(engine.release(k), None);
        engine.translate(stroke_of("TKOG"), false);
        assert_eq!(engine.translator.text(), "dog dog");
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a marker, not a format
    fn a_transparent_stroke_never_repeats() {
        let mut engine = engine_with_dict(r#"{"KAT": "{:transparent}"}"#);
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, keys, t0, t0 + ms(50));
        for key in keys {
            engine.press(key, t0 + ms(150));
        }
        assert_eq!(engine.tick(t0 + ms(600)), None);
        assert!(engine.repeating.is_none() && engine.arming.is_none());
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
    fn keys_typed_into_an_open_lookup_never_reach_the_translator_or_tape() {
        let (mut engine, hub) = engine_with_hub(r#"{"PHRUP": "{:lookup}", "KAT": "cat"}"#);
        engine.translate(stroke_of("PHRUP"), false);
        for c in "kat".chars() {
            engine.lookup_input(LookupKey::Char(c));
        }
        assert_eq!(engine.translator.text(), "");
        assert_eq!(
            hub.snapshot().tape.len(),
            1,
            "only the lookup stroke itself"
        );
    }

    /// The keys of the stroke written `text`, in steno order.
    fn keys_of(engine: &StenoEngine, text: &str) -> Vec<KeyCode> {
        let bits = Layout::plover().parse_stroke(text).unwrap();
        (0..32)
            .filter(|bit| bits & (1 << bit) != 0)
            .map(|bit| key_for(engine, 1 << bit))
            .collect()
    }

    #[allow(clippy::literal_string_with_formatting_args)] // a meta, not a format
    const PEEK_DICT: &str = r#"{"PHRO*T": "{:tape:peek}", "KAT": "cat", "PHRO": "plo", "PHRO*TS": "plots", "*": "=undo"}"#;

    #[test]
    fn a_peek_shows_the_full_tape_while_held_and_types_nothing() {
        let (mut engine, hub) = engine_with_hub(PEEK_DICT);
        strike(&mut engine, "KAT");
        let now = Instant::now();
        let keys = keys_of(&engine, "PHRO*T");
        // The keys land one by one: on the moment the chord is the peek, not before
        for (i, &key) in keys.iter().enumerate() {
            assert!(!hub.snapshot().tape_peek, "on before key {i}");
            engine.press(key, now);
        }
        assert!(
            hub.snapshot().tape_peek,
            "on with every key down, before any is up"
        );
        assert_eq!(
            hub.snapshot().held,
            stroke_of("PHRO*T"),
            "the keys light as ever"
        );
        // And come up one by one: still on until the last
        let (last, rest) = keys.split_last().unwrap();
        for &key in rest {
            assert_eq!(engine.release_at(key, now), None);
            assert!(hub.snapshot().tape_peek, "off before every key is up");
        }
        assert_eq!(engine.release_at(*last, now), None, "it types nothing");
        let state = hub.snapshot();
        assert!(!state.tape_peek);
        assert_eq!(state.tape.len(), 1, "never on the tape");
        assert_eq!((state.chord, state.held), (0, 0));
        assert_eq!(state.control_seq, 0, "not a view command");
        assert_eq!(engine.translator.text(), "cat");
        // Not in the history: undo takes back the word before it
        strike(&mut engine, "*");
        assert_eq!(engine.translator.text(), "");
    }

    #[test]
    fn a_peek_stays_on_when_another_key_joins_and_that_stroke_is_translated() {
        let (mut engine, hub) = engine_with_hub(PEEK_DICT);
        let now = Instant::now();
        for key in keys_of(&engine, "PHRO*T") {
            engine.press(key, now);
        }
        let s = key_for(&engine, stroke_of("-S"));
        engine.press(s, now);
        assert!(hub.snapshot().tape_peek, "once on, it stays on");
        let mut out = None;
        for key in keys_of(&engine, "PHRO*TS") {
            out = engine.release_at(key, now).or(out);
        }
        assert!(!hub.snapshot().tape_peek);
        assert_eq!(engine.translator.text(), "plots");
        assert!(out.is_some());
    }

    #[test]
    fn a_peek_held_never_repeats_and_letting_go_of_the_layer_ends_it() {
        let (mut engine, hub) = engine_with_hub(PEEK_DICT);
        let keys = keys_of(&engine, "PHRO*T");
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        // A double tap held: no repeat, no text
        strike_keys(&mut engine, &keys, t0);
        for &key in &keys {
            engine.press(key, t0 + ms(150));
        }
        assert!(hub.snapshot().tape_peek);
        assert_eq!(engine.tick(t0 + ms(900)), None);
        assert!(engine.repeating.is_none());
        engine.discard_chord();
        assert!(!hub.snapshot().tape_peek, "a discarded chord ends it");
        assert_eq!(engine.translator.text(), "");
        assert!(hub.snapshot().tape.is_empty());
    }

    /// Strike the stroke written `text`, all its keys down and up together.
    fn strike(engine: &mut StenoEngine, text: &str) -> Option<StenoOutput> {
        let bits = Layout::plover().parse_stroke(text).unwrap();
        let now = Instant::now();
        let keys: Vec<KeyCode> = (0..32)
            .filter(|bit| bits & (1 << bit) != 0)
            .map(|bit| key_for(engine, 1 << bit))
            .collect();
        for key in &keys {
            engine.press(*key, now);
        }
        let mut out = None;
        for key in &keys {
            out = engine.release_at(*key, now).or(out);
        }
        out
    }

    const CONTROL_DICT: &str = r#"{"KAT": "{:overlay:toggle}", "TKOG": "cat", "-G": "{:tape:clear}",
        "PWAT": "{:tape:sideways}", "-T": "{:lookup:open}", "-D": "{:lookup:toggle}"}"#;

    #[test]
    fn overlay_control_entries_type_nothing_and_publish_view_commands() {
        use super::super::overlay_control::{Part, Verb, ViewCommand};
        let (mut engine, hub) = engine_with_hub(CONTROL_DICT);
        assert_eq!(strike(&mut engine, "KAT"), None, "nothing is typed");
        let state = hub.snapshot();
        assert_eq!(state.tape.len(), 0, "a control stroke stays off the tape");
        assert_eq!(
            state.controls.back().map(|entry| entry.1),
            Some(ViewCommand {
                part: Part::Overlay,
                verb: Verb::Toggle
            })
        );
        assert_eq!(state.control_seq, 1);
        strike(&mut engine, "KAT");
        assert_eq!(
            hub.snapshot().control_seq,
            2,
            "striking it again runs it again"
        );
    }

    #[test]
    fn a_control_stroke_never_repeats_when_held() {
        let (mut engine, hub) = engine_with_hub(CONTROL_DICT);
        let keys = kat_keys(&engine);
        let ms = Duration::from_millis;
        let t0 = Instant::now();
        tap(&mut engine, keys, t0, t0 + ms(50));
        for key in keys {
            engine.press(key, t0 + ms(150));
        }
        assert_eq!(engine.tick(t0 + ms(600)), None);
        assert!(engine.repeating.is_none() && engine.arming.is_none());
        assert_eq!(hub.snapshot().control_seq, 1);
    }

    #[test]
    fn clearing_the_tape_empties_the_overlays_tape_and_is_not_a_view_command() {
        let (mut engine, hub) = engine_with_hub(CONTROL_DICT);
        strike(&mut engine, "TKOG");
        assert_eq!(hub.snapshot().tape.len(), 1);
        assert_eq!(strike(&mut engine, "-G"), None);
        let state = hub.snapshot();
        assert!(state.tape.is_empty());
        assert_eq!(state.control_seq, 0);
    }

    #[test]
    fn the_lookup_control_opens_closes_and_toggles_it() {
        let (mut engine, _hub) = engine_with_hub(CONTROL_DICT);
        assert_eq!(strike(&mut engine, "-T"), None);
        assert!(engine.lookup_active());
        // Opening it again leaves it open
        engine.run_overlay_control("lookup", "open");
        assert!(engine.lookup_active());
        engine.run_overlay_control("lookup", "toggle");
        assert!(!engine.lookup_active());
        engine.run_overlay_control("lookup", "toggle");
        assert!(engine.lookup_active());
        engine.run_overlay_control("lookup", "close");
        engine.run_overlay_control("lookup", "close");
        assert!(!engine.lookup_active());
    }

    const OUTLINE_DICT: &str = r#"{"KAT": "cat", "TKOG": "dog", "KAT/TKOG": "catdog", "-L": "{:outline:last}",
        "-B": "{:outline:next}", "-T": "{:overlay:toggle}", "SKWRO*EUBGS": "joy", "*": "=undo",
        "-D": "{:outline:explain}", "-G": "{^ing}"}"#;

    #[test]
    fn outline_last_types_the_outline_of_the_last_translation() {
        let (mut engine, hub) = engine_with_hub(OUTLINE_DICT);
        strike(&mut engine, "SKWRO*EUBGS");
        strike(&mut engine, "-L");
        assert_eq!(engine.translator.text(), "joy SKWRO*EUBGS");
        // The typed notation is never the last outline, and the control stroke is transparent
        strike(&mut engine, "-L");
        assert_eq!(engine.translator.text(), "joy SKWRO*EUBGS SKWRO*EUBGS");
        assert_eq!(hub.snapshot().tape.len(), 3);
    }

    #[test]
    fn outline_last_of_a_multi_stroke_entry_is_every_stroke() {
        let (mut engine, _hub) = engine_with_hub(OUTLINE_DICT);
        strike(&mut engine, "KAT");
        strike(&mut engine, "TKOG");
        assert_eq!(engine.translator.text(), "catdog");
        strike(&mut engine, "-L");
        assert_eq!(engine.translator.text(), "catdog KAT/TKOG");
    }

    #[test]
    fn outline_last_with_nothing_typed_types_nothing_and_undo_takes_it_back() {
        let (mut engine, _hub) = engine_with_hub(OUTLINE_DICT);
        assert_eq!(strike(&mut engine, "-L"), None);
        strike(&mut engine, "KAT");
        strike(&mut engine, "-L");
        assert_eq!(engine.translator.text(), "cat KAT");
        strike(&mut engine, "*");
        assert_eq!(engine.translator.text(), "cat");
        strike(&mut engine, "*");
        assert_eq!(engine.translator.text(), "");
    }

    #[test]
    fn outline_next_types_the_next_strokes_notation_once() {
        let (mut engine, _hub) = engine_with_hub(OUTLINE_DICT);
        strike(&mut engine, "TKOG");
        assert_eq!(strike(&mut engine, "-B"), None);
        strike(&mut engine, "KAT");
        assert_eq!(engine.translator.text(), "dog KAT");
        strike(&mut engine, "KAT");
        assert_eq!(engine.translator.text(), "dog KAT cat");
    }

    #[test]
    fn outline_next_struck_twice_types_its_own_notation() {
        let (mut engine, _hub) = engine_with_hub(OUTLINE_DICT);
        strike(&mut engine, "-B");
        strike(&mut engine, "-B");
        assert_eq!(engine.translator.text(), "-B");
        // The mode cleared: the next stroke translates
        strike(&mut engine, "KAT");
        assert_eq!(engine.translator.text(), "-B cat");
        // Cancelling is striking anything and undoing it
        strike(&mut engine, "-B");
        strike(&mut engine, "TKOG");
        strike(&mut engine, "*");
        assert_eq!(engine.translator.text(), "-B cat");
    }

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // dictionary entries, not formats
    fn outline_explain_types_the_stroke_and_its_entry_unexecuted() {
        let (mut engine, hub) = engine_with_hub(OUTLINE_DICT);
        strike(&mut engine, "KAT");
        assert_eq!(strike(&mut engine, "-D"), None);
        strike(&mut engine, "-G");
        assert_eq!(engine.translator.text(), "cat -G -> {^ing}");
        // One-shot: the next stroke translates
        strike(&mut engine, "-G");
        assert_eq!(engine.translator.text(), "cat -G -> {^ing}ing");
        strike(&mut engine, "*");
        // A command is shown, not run; the explain stroke itself, struck twice, explains itself
        strike(&mut engine, "-D");
        strike(&mut engine, "-T");
        assert_eq!(
            hub.snapshot().control_seq,
            0,
            "the overlay control did not run"
        );
        strike(&mut engine, "-D");
        strike(&mut engine, "-D");
        strike(&mut engine, "-D");
        strike(&mut engine, "*");
        assert_eq!(
            engine.translator.text(),
            "cat -G -> {^ing} -T -> {:overlay:toggle} -D -> {:outline:explain} * -> =undo"
        );
        // Only the stroke's own entry, never the longer one it starts; nothing for an unknown one
        strike(&mut engine, "-D");
        strike(&mut engine, "KAT");
        strike(&mut engine, "-D");
        strike(&mut engine, "-Z");
        assert!(
            engine
                .translator
                .text()
                .ends_with("=undo KAT -> cat -Z -> (none)"),
            "{}",
            engine.translator.text()
        );
        // Undone like a word
        strike(&mut engine, "*");
        assert!(engine.translator.text().ends_with("KAT -> cat"));
    }

    #[test]
    fn outline_next_does_not_run_commands_or_undo() {
        let (mut engine, hub) = engine_with_hub(OUTLINE_DICT);
        strike(&mut engine, "KAT");
        strike(&mut engine, "-B");
        strike(&mut engine, "-T");
        assert_eq!(
            hub.snapshot().control_seq,
            0,
            "the overlay control did not run"
        );
        assert_eq!(engine.translator.text(), "cat -T");
        strike(&mut engine, "-B");
        strike(&mut engine, "*");
        assert_eq!(engine.translator.text(), "cat -T *");
        // The typed notation is undone like a word
        strike(&mut engine, "*");
        assert_eq!(engine.translator.text(), "cat -T");
    }

    #[test]
    fn a_bad_control_does_nothing() {
        let (mut engine, hub) = engine_with_hub(CONTROL_DICT);
        assert_eq!(strike(&mut engine, "PWAT"), None);
        engine.run_overlay_control("tape", "sideways");
        engine.run_overlay_control("overlay", "");
        assert_eq!(hub.snapshot().control_seq, 0);
    }
}

#[cfg(test)]
#[path = "engine_unload_tests.rs"]
mod unload_tests;

#[cfg(test)]
#[path = "engine_swap_tests.rs"]
mod swap_tests;

#[cfg(test)]
#[path = "send_early_tests.rs"]
mod send_early_tests;

#[cfg(test)]
#[path = "outline_follow_tests.rs"]
mod outline_follow_tests;

#[cfg(test)]
#[path = "run_tests.rs"]
mod run_tests;
