//! Define a translation on the fly: the lookup window's second form (`{:add_translation}`).
//!
//! First the outline, which is **struck**: the steno keys stay steno and each stroke goes into it
//! (`*` takes the last one back). Above it: [`NO_CONFLICTS`], or [`CONFLICT`] with the entry in
//! the way and that word's other outlines. The stroke that types a new line (or `Return`, or
//! `Tab`) moves on to the text, typed on the plain keyboard as in the lookup. Above that:
//! [`UNIQUE`], or [`DUPLICATE`] with the outlines that already type it. `Enter` saves, `Esc`
//! cancels, `Tab` in the text keeps the entry private (with a save command), and `Backspace` on
//! empty text goes back to the outline.
//!
//! The optional `steno_add_save` command of the config's `commands` lets another tool save the
//! entry. It runs as the user and gets `KEYMUX_ADD_OUTLINE` and `KEYMUX_ADD_TEXT` in the
//! environment, never as part of a command line.

use super::lookup::LookupKey;
use super::overlay::{LookupMode, LookupRow, LookupView};
use super::run_control::Runner;
use std::sync::Arc;

/// The verdicts the window shows; the overlay colours them.
pub const NO_CONFLICTS: &str = "No Conflicts";
pub const CONFLICT: &str = "Conflict";
pub const UNIQUE: &str = "Unique";
pub const DUPLICATE: &str = "Duplicate";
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
    #[must_use]
    pub fn new(hooks: Hooks) -> Self {
        Self {
            outline: String::new(),
            text: String::new(),
            field: Field::default(),
            private: false,
            hooks,
        }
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
        let (text, runner) = (self.text.clone(), Arc::clone(&self.hooks.runner));
        std::thread::spawn(move || {
            let env = [
                ("KEYMUX_ADD_OUTLINE", outline.as_str()),
                ("KEYMUX_ADD_TEXT", text.as_str()),
            ];
            if let Err(why) = runner.output(&command, &env) {
                tracing::error!("the new steno entry was not saved: {why}");
                runner.run(FAILED);
            }
        });
    }

    /// The window. `typed` is the outline in Plover notation, its strokes and what it types
    /// today; `existing` the outlines that already type the text.
    ///
    /// The query line holds only the verdict. The rows are written as the tape and the lookup
    /// write theirs, strokes then text, nearest the verdict first: the entry being made, the
    /// other outlines it is about, and the page's title.
    #[must_use]
    pub fn view(
        &self,
        typed: Option<(String, Vec<u32>, Outlook)>,
        existing: Vec<String>,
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

    struct Records(Mutex<mpsc::Sender<Ran>>);

    impl Runner for Records {
        fn run(&self, _: &str) {}

        fn output(&self, command: &str, env: &[(&str, &str)]) -> Result<String, String> {
            let env = env
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect();
            let _ = self.0.lock().unwrap().send((command.to_string(), env));
            Ok(String::new())
        }
    }

    fn form(save: Option<&str>) -> (AddForm, mpsc::Receiver<Ran>) {
        let (send, ran) = mpsc::channel();
        let hooks = Hooks {
            save: save.map(str::to_string),
            runner: Arc::new(Records(Mutex::new(send))),
        };
        (AddForm::new(hooks), ran)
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
        let free = form.view(typed(Outlook::Free), Vec::new());
        assert_eq!(free.query, NO_CONFLICTS);
        assert_eq!(shown(&free), [("KAT", ""), (STROKE_TITLE, "")]);
        let taken = Outlook::Taken {
            entry: "cat".into(),
            others: vec!["KAT/KAT".into()],
        };
        let view = form.view(typed(taken), Vec::new());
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
        assert_eq!(form.view(None, Vec::new()).query, "");
        type_in(&mut form, "vias");
        let typed = || Some(("KAT".to_string(), vec![1, 2], Outlook::Free));
        let unique = form.view(typed(), Vec::new());
        assert_eq!(unique.query, UNIQUE);
        assert_eq!(shown(&unique), [("KAT", "vias_"), (TYPE_TITLE, "")]);
        // The outline is played on the keyboard from this page on
        assert_eq!(unique.strokes, [1, 2]);
        let duplicate = form.view(typed(), vec!["TKOG".into()]);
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
}
