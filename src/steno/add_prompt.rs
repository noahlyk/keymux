//! Define a translation on the fly: the lookup window's second form (`{:add_translation}`).
//!
//! The outline is **struck**: while that field is open the steno keys stay steno, and each stroke
//! goes into it (`*` takes the last one back). The stroke that types a new line (or `Return`, or
//! `Tab`) moves on to the text, which is typed on the plain keyboard as in the lookup. `Enter`
//! saves (twice to replace something), `Esc` cancels. The rows say what the outline types now and
//! offer free outlines; `Up`/`Down` takes one.
//!
//! Two optional commands of the config's `commands` let another tool plug in. Both run as the
//! user, and get the typed text only through the environment, never as part of a command line:
//!
//! - `steno_add_suggest`: `KEYMUX_ADD_TEXT` in, one `OUTLINE<TAB>note` line out per suggestion.
//! - `steno_add_save`: `KEYMUX_ADD_OUTLINE` and `KEYMUX_ADD_TEXT` in; it saves the entry and
//!   makes it live. With it, the "private" field keeps an entry in `00-user.json` instead.

use super::lookup::LookupKey;
use super::overlay::{LookupMode, LookupRow, LookupView};
use super::run_control::Runner;
use std::sync::{Arc, Mutex};

/// The config commands a form may call, and what runs them.
#[derive(Clone)]
pub struct Hooks {
    pub suggest: Option<String>,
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
    Keep,
}

/// Suggestions for one text, shared with the thread that finds them.
type Found = Arc<Mutex<(String, Vec<(String, String)>)>>;

#[derive(Clone)]
pub struct AddForm {
    outline: String,
    text: String,
    field: Field,
    private: bool,
    /// `Enter` was pressed once on an outline that types something else
    confirmed: bool,
    /// The suggestion `Up`/`Down` took last
    picked: Option<usize>,
    found: Found,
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
            confirmed: false,
            picked: None,
            found: Found::default(),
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
        self.confirmed = false;
    }

    /// `Enter` before there is any text only moves on to it.
    #[must_use]
    pub const fn wants_text(&self) -> bool {
        self.text.is_empty() && !self.outline.is_empty()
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
        let choices = self.has_choice();
        match key {
            LookupKey::Next => {
                self.field = match self.field {
                    Field::Outline => Field::Text,
                    Field::Text if choices => Field::Keep,
                    Field::Text | Field::Keep => Field::Outline,
                };
                return;
            }
            LookupKey::Up | LookupKey::Down => {
                self.pick(key == LookupKey::Down);
            }
            LookupKey::Char(c) => match self.field {
                Field::Outline => self.outline.extend(c.to_uppercase()),
                Field::Text => self.text.push(c),
                Field::Keep => self.private = !self.private,
            },
            LookupKey::Backspace => match self.field {
                // A whole stroke at a time
                Field::Outline => {
                    let end = self.outline.rfind('/').unwrap_or(0);
                    self.outline.truncate(end);
                }
                Field::Text => drop(self.text.pop()),
                Field::Keep => self.private = !self.private,
            },
            LookupKey::Enter | LookupKey::Close | LookupKey::Ignore => return,
        }
        self.confirmed = false;
    }

    const fn has_choice(&self) -> bool {
        self.hooks.save.is_some()
    }

    fn suggestions(&self) -> Vec<(String, String)> {
        let found = self
            .found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if found.0 == self.text {
            found.1.clone()
        } else {
            Vec::new()
        }
    }

    fn pick(&mut self, down: bool) {
        let all = self.suggestions();
        if all.is_empty() {
            return;
        }
        let next = match self.picked {
            None => 0,
            Some(at) if down => (at + 1) % all.len(),
            Some(at) => (at + all.len() - 1) % all.len(),
        };
        self.picked = Some(next);
        self.outline.clone_from(&all[next].0);
    }

    /// Ask the suggest hook about the text, once per text. Blocks: call it off the typing thread.
    pub fn find_suggestions(&self) {
        let Some(command) = &self.hooks.suggest else {
            return;
        };
        if self.text.is_empty()
            || self
                .found
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0
                == self.text
        {
            return;
        }
        let output = self
            .hooks
            .runner
            .output(command, &[("KEYMUX_ADD_TEXT", &self.text)]);
        let lines = match output {
            Ok(out) => out
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| {
                    let (outline, note) = l.split_once('\t').unwrap_or((l, ""));
                    (outline.trim().to_string(), note.trim().to_string())
                })
                .collect(),
            Err(why) => {
                tracing::warn!("steno_add_suggest: {why}");
                Vec::new()
            }
        };
        *self
            .found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (self.text.clone(), lines);
    }

    /// Whether this `Enter` may save over `taken`: the second one does.
    pub const fn confirm(&mut self) -> bool {
        std::mem::replace(&mut self.confirmed, true)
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

    /// The window: `typed` is the outline in Plover notation when it reads as one, `now` what
    /// it types today.
    #[must_use]
    pub fn view(&self, typed: Option<(String, Vec<u32>)>, now: Option<&str>) -> LookupView {
        // The panel is narrow: the query line holds only the field being typed in, and the
        // others are rows of their own
        let keep = if self.private { "private" } else { "theory" };
        let query = match self.field {
            Field::Outline => format!("stroke {}_", self.outline),
            Field::Text => format!("types {}_", self.text),
            Field::Keep => format!("keep {keep}_"),
        };
        let (outline, strokes) = typed.clone().unwrap_or_default();
        let status = match (typed, now) {
            _ if self.outline.is_empty() => None,
            (None, _) => Some("not an outline yet".to_string()),
            (Some(_), Some(now)) if now != self.text && self.confirmed => {
                Some(format!("Enter replaces {now}"))
            }
            (Some(_), Some(now)) => Some(format!("taken: {now}")),
            (Some(_), None) => Some("free".to_string()),
        };
        let row = |text: String, outline: String| LookupRow { text, outline };
        // Nearest the query line first
        let mut rows = Vec::new();
        rows.extend(status.map(|status| row(status, outline)));
        if self.field != Field::Text && !self.text.is_empty() {
            rows.push(row(format!("types {}", self.text), String::new()));
        }
        if self.field != Field::Keep && self.has_choice() {
            rows.push(row(format!("keep {keep}"), String::new()));
        }
        rows.extend(
            self.suggestions()
                .into_iter()
                .map(|(outline, note)| row(note, outline)),
        );
        let help = match self.field {
            Field::Outline => "R-R next · * undo",
            Field::Text | Field::Keep => "Enter save · Esc",
        };
        rows.push(row(help.to_string(), String::new()));
        LookupView {
            query,
            rows,
            hint: strokes.first().copied().unwrap_or(0),
            strokes,
            mode: LookupMode::Add,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steno::layout::Layout;
    use crate::steno::lookup::Lookup;
    use crate::steno::notation::Notation;
    use std::sync::mpsc;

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
            Ok("VAOEZ\tfrom via\n".to_string())
        }
    }

    fn form(save: Option<&str>) -> (AddForm, mpsc::Receiver<Ran>) {
        let (send, ran) = mpsc::channel();
        let hooks = Hooks {
            suggest: Some("suggest".to_string()),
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

    #[test]
    fn tab_moves_between_the_outline_and_the_text() {
        let (mut form, _ran) = form(None);
        type_in(&mut form, "kat");
        form.apply(LookupKey::Next);
        type_in(&mut form, "Cat");
        assert_eq!((form.outline(), form.text()), ("KAT", "Cat"));
        // No save hook: there is no "keep" field, so Tab goes round to the outline
        form.apply(LookupKey::Next);
        form.push_stroke("TKOG");
        assert_eq!(form.outline(), "KAT/TKOG");
        form.apply(LookupKey::Backspace);
        assert_eq!(form.outline(), "KAT");
    }

    #[test]
    fn a_suggestion_is_taken_with_down() {
        let (mut form, _ran) = form(None);
        form.apply(LookupKey::Next);
        type_in(&mut form, "vias");
        form.find_suggestions();
        form.apply(LookupKey::Down);
        assert_eq!(form.outline(), "VAOEZ");
    }

    #[test]
    fn the_second_enter_confirms_and_typing_takes_that_back() {
        let (mut form, _ran) = form(None);
        assert!(!form.confirm());
        assert!(form.confirm());
        form.apply(LookupKey::Char('a'));
        assert!(!form.confirm());
    }

    #[test]
    fn text_reaches_commands_only_through_the_environment() {
        for (private, command) in [(false, "hook"), (true, SAVE_OWN)] {
            let (mut form, ran) = form(Some("hook"));
            form.apply(LookupKey::Next);
            type_in(&mut form, "$(rm -rf x)");
            form.apply(LookupKey::Next);
            if private {
                form.apply(LookupKey::Char(' '));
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
    fn the_window_says_what_the_outline_types() {
        let (form, _ran) = form(None);
        let mut lookup = Lookup::adding(Notation::plain(Layout::plover()), form);
        for c in "kat".chars() {
            lookup.apply(LookupKey::Char(c));
        }
        assert_eq!(
            lookup.form_strokes().map(|s| lookup.key_of(&s)),
            Some("KAT".to_string())
        );
        let view = lookup
            .form()
            .unwrap()
            .view(Some(("KAT".into(), vec![1])), Some("cat"));
        assert_eq!(view.mode, LookupMode::Add);
        assert_eq!(view.rows[0].text, "taken: cat");
        assert_eq!(view.query, "stroke KAT_");
    }
}
