//! Define a translation on the fly: the lookup window's second form (`{:add_translation}`).
//!
//! First the outline, which is **struck**: the steno keys stay steno and each stroke goes into it
//! (`*` takes the last one back). Above it: [`NO_CONFLICTS`], or [`CONFLICT`] with the entry in
//! the way and that word's other outlines. The stroke that types a new line (or `Return`, or
//! `Tab`) moves on to the text, typed on the plain keyboard as in the lookup. Above that:
//! [`UNIQUE`], or [`DUPLICATE`] with the outlines that already type it. `Enter` saves, `Esc`
//! cancels, `Tab` in the text keeps the entry private (with a save command), and `Backspace` on
//! empty text goes back to the outline. With the text left empty on an outline the save command
//! owns an entry for, the verdict is [`REMOVE`], that entry is shown, and `Enter` unbinds it.
//!
//! The optional `steno_add_save` command of the config's `commands` lets another tool save the
//! entry. It runs as the user and gets `KEYMUX_ADD_OUTLINE` and `KEYMUX_ADD_TEXT` in the
//! environment, never as part of a command line. An empty `KEYMUX_ADD_TEXT` asks it to remove
//! its entry for the outline. When the window opens it is run once with `KEYMUX_ADD_LIST=1`
//! (and neither of the others) and may print the entries it can remove as a JSON object of
//! outlines to text; anything else means it removes none.

use super::lookup::LookupKey;
use super::overlay::{LookupMode, LookupRow, LookupView};
use super::run_control::Runner;
use std::sync::Arc;

/// The verdicts the window shows; the overlay colours them.
pub const NO_CONFLICTS: &str = "No Conflicts";
pub const CONFLICT: &str = "Conflict";
pub const UNIQUE: &str = "Unique";
pub const DUPLICATE: &str = "Duplicate";
pub const REMOVE: &str = "Remove";
/// The titles of the two pages.
const STROKE_TITLE: &str = "Add (stroke outline)";
const TYPE_TITLE: &str = "Add (type translation)";
const PRIVATE_TITLE: &str = "Add private (type translation)";

/// What the form's outline types today.
#[derive(Debug, Clone)]
pub enum Outlook {
    /// A dictionary has an entry for it; `others` are further outlines of that word
    Taken { entry: String, others: Vec<String> },
    /// No entry (what a plugin would make of it is no loss)
    Free,
}

/// The config command a form may call, and what runs it.
#[derive(Clone)]
pub struct Hooks {
    pub save: Option<String>,
    pub runner: Arc<dyn Runner>,
}

/// Saves a private entry (and every entry when no save hook is configured).
const SAVE_OWN: &str = r#"keymux steno add "$KEYMUX_ADD_OUTLINE" "$KEYMUX_ADD_TEXT""#;
/// Says so on the desktop when a save fails: the window is gone by then.
const FAILED: &str = "notify-send -u critical keymux 'The new entry was not saved (see the log)'";
/// The same when a removal fails.
const NOT_REMOVED: &str =
    "notify-send -u critical keymux 'The entry was not removed (see the log)'";

/// The entries a save command can remove, as it listed them: outline (as written) and text.
type Owned = Arc<std::sync::OnceLock<Vec<(String, String)>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Field {
    #[default]
    Outline,
    Text,
}

#[derive(Clone)]
pub struct AddForm {
    outline: String,
    text: String,
    field: Field,
    private: bool,
    hooks: Hooks,
    /// Filled in on a thread of its own when the window opens
    owned: Owned,
}

impl std::fmt::Debug for AddForm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddForm")
            .field("outline", &self.outline)
            .field("field", &self.field)
            .finish_non_exhaustive()
    }
}

impl AddForm {
    /// An empty form. With a save command, asks it on a thread of its own which entries it can
    /// remove.
    #[must_use]
    pub fn new(hooks: Hooks) -> Self {
        let owned = Owned::default();
        if let Some(hook) = hooks.save.clone() {
            let (owned, runner) = (Arc::clone(&owned), Arc::clone(&hooks.runner));
            std::thread::spawn(move || {
                let listed = runner
                    .output(&hook, &[("KEYMUX_ADD_LIST", "1")])
                    .ok()
                    .and_then(|out| serde_json::from_str(&out).ok())
                    .map(|map: serde_json::Map<String, serde_json::Value>| {
                        map.into_iter()
                            .filter_map(|(k, v)| Some((k, v.as_str()?.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();
                let _ = owned.set(listed);
            });
        }
        Self {
            outline: String::new(),
            text: String::new(),
            field: Field::default(),
            private: false,
            hooks,
            owned,
        }
    }

    /// The entries the save command can remove, outline (as it wrote it) and text; none until
    /// it has answered.
    #[must_use]
    pub fn owned(&self) -> &[(String, String)] {
        self.owned.get().map_or(&[], Vec::as_slice)
    }

    /// Whether `Enter` now unbinds the outline: the text is left empty and `owned` is the save
    /// command's entry for it.
    #[must_use]
    pub fn removes(&self, owned: Option<&str>) -> bool {
        self.field == Field::Text && self.text.is_empty() && owned.is_some()
    }

    /// Whether strokes go into the form now: the outline is the field being filled in.
    #[must_use]
    pub fn takes_strokes(&self) -> bool {
        self.field == Field::Outline
    }

    /// A struck stroke, in notation, added to the outline.
    pub fn push_stroke(&mut self, stroke: &str) {
        if !self.outline.is_empty() {
            self.outline.push('/');
        }
        self.outline.push_str(stroke);
    }

    #[must_use]
    pub fn outline(&self) -> &str {
        self.outline.trim()
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// A key other than `Enter` and `Esc`.
    pub fn apply(&mut self, key: LookupKey) {
        match (self.field, key) {
            (Field::Outline, LookupKey::Next) => self.field = Field::Text,
            (Field::Outline, LookupKey::Char(c)) => self.outline.extend(c.to_uppercase()),
            // A whole stroke at a time
            (Field::Outline, LookupKey::Backspace) => {
                let end = self.outline.rfind('/').unwrap_or(0);
                self.outline.truncate(end);
            }
            (Field::Text, LookupKey::Next) => {
                self.private = !self.private && self.hooks.save.is_some();
            }
            (Field::Text, LookupKey::Char(c)) => self.text.push(c),
            // Backspace on empty text goes back to the outline
            (Field::Text, LookupKey::Backspace) if self.text.is_empty() => {
                self.field = Field::Outline;
            }
            (Field::Text, LookupKey::Backspace) => drop(self.text.pop()),
            _ => {}
        }
    }

    /// Save `outline` (Plover notation) on a thread of its own.
    pub fn save(&self, outline: String) {
        let command = match &self.hooks.save {
            Some(hook) if !self.private => hook.clone(),
            _ => SAVE_OWN.to_string(),
        };
        self.send(command, outline, self.text.clone());
    }

    /// Have the save command remove its entry for `outline` (Plover notation): it gets an empty
    /// text. Nothing happens without a save command.
    pub fn remove(&self, outline: String) {
        if let Some(hook) = self.hooks.save.clone() {
            self.send(hook, outline, String::new());
        }
    }

    /// Run `command` with the outline and text in its environment, on a thread of its own.
    fn send(&self, command: String, outline: String, text: String) {
        let runner = Arc::clone(&self.hooks.runner);
        std::thread::spawn(move || {
            let env = [
                ("KEYMUX_ADD_OUTLINE", outline.as_str()),
                ("KEYMUX_ADD_TEXT", text.as_str()),
            ];
            if let Err(why) = runner.output(&command, &env) {
                let (what, notice) = if text.is_empty() {
                    ("removed", NOT_REMOVED)
                } else {
                    ("saved", FAILED)
                };
                tracing::error!("the steno entry was not {what}: {why}");
                runner.run(notice);
            }
        });
    }

    /// The window. `typed` is the outline in Plover notation, its strokes and what it types
    /// today; `existing` the outlines that already type the text; `owned` the save command's
    /// entry for the outline, which an empty text removes.
    ///
    /// The query line holds only the verdict. The rows are written as the tape and the lookup
    /// write theirs, strokes then text, nearest the verdict first: the entry being made, the
    /// other outlines it is about, and the page's title.
    #[must_use]
    pub fn view(
        &self,
        typed: Option<(String, Vec<u32>, Outlook)>,
        existing: Vec<String>,
        owned: Option<&str>,
    ) -> LookupView {
        let row = |text: &str, outline: &str| LookupRow {
            text: text.to_string(),
            outline: outline.to_string(),
        };
        let (outline, strokes, outlook) =
            typed.map_or_else(Default::default, |(o, s, l)| (o, s, Some(l)));
        let mut rows = Vec::new();
        let (verdict, title, played) = match self.field {
            Field::Outline => {
                let verdict = match outlook {
                    Some(Outlook::Taken { entry, others }) if entry != self.text => {
                        rows.push(row(&entry, &outline));
                        rows.extend(others.iter().map(|other| row(&entry, other)));
                        CONFLICT
                    }
                    Some(_) => {
                        rows.push(row("", &outline));
                        NO_CONFLICTS
                    }
                    None => "",
                };
                // The stroke just struck stays on the keyboard
                let last = strokes.last().copied().into_iter().collect();
                (verdict, STROKE_TITLE, last)
            }
            Field::Text => {
                rows.push(row(&format!("{}_", self.text), &outline));
                let verdict = match () {
                    () if self.removes(owned) => {
                        rows.extend(owned.map(|entry| row(entry, &outline)));
                        REMOVE
                    }
                    () if self.text.is_empty() => "",
                    () if existing.is_empty() => UNIQUE,
                    () => DUPLICATE,
                };
                rows.extend(
                    existing
                        .iter()
                        .filter(|other| **other != outline)
                        .map(|other| row(&self.text, other)),
                );
                let title = if self.private {
                    PRIVATE_TITLE
                } else {
                    TYPE_TITLE
                };
                (verdict, title, strokes)
            }
        };
        // A title has no text beside it: the overlay writes it across the whole panel
        rows.push(row("", title));
        LookupView {
            query: verdict.to_string(),
            rows,
            hint: played.first().copied().unwrap_or(0),
            strokes: played,
            mode: LookupMode::Add,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Mutex};

    /// What each command was run with.
    type Ran = (String, Vec<(String, String)>);

    /// Records what it runs; asked for the save command's entries, it lists `listing`.
    struct Records(Mutex<mpsc::Sender<Ran>>, &'static str);

    impl Runner for Records {
        fn run(&self, _: &str) {}

        fn output(&self, command: &str, env: &[(&str, &str)]) -> Result<String, String> {
            if env.iter().any(|(k, _)| *k == "KEYMUX_ADD_LIST") {
                return Ok(self.1.to_string());
            }
            let env = env
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            let _ = self.0.lock().unwrap().send((command.to_string(), env));
            Ok(String::new())
        }
    }

    fn form(save: Option<&str>) -> (AddForm, mpsc::Receiver<Ran>) {
        listing(save, "{}")
    }

    /// A form whose save command can remove the entries `listed` (JSON), once it has said so.
    fn listing(save: Option<&str>, listed: &'static str) -> (AddForm, mpsc::Receiver<Ran>) {
        let (send, ran) = mpsc::channel();
        let hooks = Hooks {
            save: save.map(str::to_string),
            runner: Arc::new(Records(Mutex::new(send), listed)),
        };
        let form = AddForm::new(hooks);
        if save.is_some() {
            form.owned.wait();
        }
        (form, ran)
    }

    fn type_in(form: &mut AddForm, text: &str) {
        for c in text.chars() {
            form.apply(LookupKey::Char(c));
        }
    }

    fn shown(view: &LookupView) -> Vec<(&str, &str)> {
        view.rows
            .iter()
            .map(|r| (r.outline.as_str(), r.text.as_str()))
            .collect()
    }

    #[test]
    fn the_outline_says_whether_something_is_in_the_way() {
        let (mut form, _ran) = form(None);
        form.push_stroke("KAT");
        let typed = |outlook| Some(("KAT".to_string(), vec![1], outlook));
        let free = form.view(typed(Outlook::Free), Vec::new(), None);
        assert_eq!(free.query, NO_CONFLICTS);
        assert_eq!(shown(&free), [("KAT", ""), (STROKE_TITLE, "")]);
        let taken = Outlook::Taken {
            entry: "cat".into(),
            others: vec!["KAT/KAT".into()],
        };
        let view = form.view(typed(taken), Vec::new(), None);
        assert_eq!(view.query, CONFLICT);
        assert_eq!(
            shown(&view),
            [("KAT", "cat"), ("KAT/KAT", "cat"), (STROKE_TITLE, "")]
        );
    }

    #[test]
    fn the_text_says_whether_it_has_an_outline_already() {
        let (mut form, _ran) = form(None);
        form.push_stroke("KAT");
        form.apply(LookupKey::Next);
        assert_eq!(form.view(None, Vec::new(), None).query, "");
        type_in(&mut form, "vias");
        let typed = || Some(("KAT".to_string(), vec![1, 2], Outlook::Free));
        let unique = form.view(typed(), Vec::new(), None);
        assert_eq!(unique.query, UNIQUE);
        assert_eq!(shown(&unique), [("KAT", "vias_"), (TYPE_TITLE, "")]);
        // The outline is played on the keyboard from this page on
        assert_eq!(unique.strokes, [1, 2]);
        let duplicate = form.view(typed(), vec!["TKOG".into()], None);
        assert_eq!(duplicate.query, DUPLICATE);
        assert_eq!(
            shown(&duplicate),
            [("KAT", "vias_"), ("TKOG", "vias"), (TYPE_TITLE, "")]
        );
    }

    #[test]
    fn backspace_on_empty_text_goes_back_to_the_outline_a_stroke_at_a_time() {
        let (mut form, _ran) = form(None);
        form.push_stroke("KAT");
        form.push_stroke("TKOG");
        form.apply(LookupKey::Next);
        form.apply(LookupKey::Backspace);
        assert!(form.takes_strokes());
        form.apply(LookupKey::Backspace);
        assert_eq!(form.outline(), "KAT");
    }

    #[test]
    fn text_reaches_commands_only_through_the_environment() {
        for (private, command) in [(false, "hook"), (true, SAVE_OWN)] {
            let (mut form, ran) = form(Some("hook"));
            form.apply(LookupKey::Next);
            type_in(&mut form, "$(rm -rf x)");
            if private {
                form.apply(LookupKey::Next);
            }
            form.save("KAT".to_string());
            let (ran, env) = ran.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            assert_eq!(ran, command);
            assert_eq!(
                env[1],
                ("KEYMUX_ADD_TEXT".to_string(), "$(rm -rf x)".to_string())
            );
        }
    }

    #[test]
    fn the_save_command_says_which_entries_it_can_remove() {
        let (listed, _ran) = listing(Some("hook"), r#"{"KAT": "kitten", "TKOG": 3}"#);
        assert_eq!(listed.owned(), [("KAT".to_string(), "kitten".to_string())]);
        let (listed, _ran) = listing(Some("hook"), "not json");
        assert_eq!(listed.owned(), []);
        let (none, _ran) = form(None);
        assert_eq!(none.owned(), []);
    }

    #[test]
    fn an_empty_text_on_an_owned_entry_is_a_removal() {
        let (mut form, ran) = form(Some("hook"));
        form.push_stroke("KAT");
        let typed = || {
            let taken = Outlook::Taken {
                entry: "kitten".into(),
                others: Vec::new(),
            };
            Some(("KAT".to_string(), vec![1], taken))
        };
        // The outline page is as before
        assert_eq!(
            form.view(typed(), Vec::new(), Some("kitten")).query,
            CONFLICT
        );
        assert!(!form.removes(Some("kitten")));
        form.apply(LookupKey::Next);
        let view = form.view(typed(), Vec::new(), Some("kitten"));
        assert_eq!(view.query, REMOVE);
        assert_eq!(
            shown(&view),
            [("KAT", "_"), ("KAT", "kitten"), (TYPE_TITLE, "")]
        );
        // Not owned: nothing to remove, and no verdict
        assert_eq!(form.view(typed(), Vec::new(), None).query, "");
        assert!(!form.removes(None));
        // A text typed is an entry again
        type_in(&mut form, "cat");
        assert!(!form.removes(Some("kitten")));
        assert_eq!(form.view(typed(), Vec::new(), Some("kitten")).query, UNIQUE);
        form.apply(LookupKey::Backspace);
        form.apply(LookupKey::Backspace);
        form.apply(LookupKey::Backspace);
        assert!(form.removes(Some("kitten")));
        form.remove("KAT".to_string());
        let (command, env) = ran.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(command, "hook");
        assert_eq!(
            env,
            [
                ("KEYMUX_ADD_OUTLINE".to_string(), "KAT".to_string()),
                ("KEYMUX_ADD_TEXT".to_string(), String::new())
            ]
        );
    }
}
