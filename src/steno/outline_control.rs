//! `{:outline:last}`, `{:outline:next}` and `{:outline:explain}`: type a stroke's own steno
//! notation as text, to paste into notes, and what it looks up to.
//!
//! `{:outline:last}` types the outline of the last translation: every stroke of it, in the
//! layer's notation (the layout's, or the theory's own when it ships one, see
//! [`super::notation`]), joined with `/` (`SKWRO*EUBGS`, `KAT/-S`). That is the translation the
//! text on screen comes from: the last one in the history that strokes made, so an undo moves it
//! back and these commands themselves never count. With nothing to name it types nothing.
//!
//! `{:outline:next}` arms a mode that follows the next translation: the strokes after it
//! translate as ever, but silently (nothing they would type, run or press happens), only to see
//! how the engine groups them, and the notation of that translation is typed instead. A stroke
//! that grows it (the next stroke of a multi-stroke entry, `KPA/TKAOEU`, or a stroke a plugin
//! joins onto the word before, `TPHAT/+STKPWAEUGS`) types the whole outline again in place of the
//! old one, the engine's usual taking back and typing over. The first stroke that starts a
//! translation of its own ends the mode and is translated as usual. A mod can make some strokes
//! always continue the outline (`outline_continues`, see [`super::plugin`]). A first stroke that
//! makes no translation of its own (a transparent one such as the arming stroke itself, or a macro
//! such as undo) types its own notation once, without running, and the mode clears: striking the
//! arming stroke twice types its own notation. To cancel, strike anything and undo what it typed.
//!
//! `{:outline:explain}` does the same, typing the outline and the raw text of the entry it looks
//! up to, unexecuted: `+*-G -> {^ing}`, `KPA/TKAOEU -> today`. An entry a plugin read is shown as
//! its plain text, a stroke a plugin did not answer in time as `(plugin late)`, and a stroke with
//! nothing at all as `(none)`. Where a mod continued the outline past what the engine grouped, the
//! entries of its translations are shown in order, separated by spaces. A first stroke with no
//! translation of its own shows that one stroke on its own, looked up once the way a stroke is.
//! Asking a plugin runs nothing: its reading is text the engine is given back.
//!
//! The typed text is one word to undo, whatever it replaced: `*` takes the whole explanation
//! back. A `{:surround:next:...}` armed before the command wraps it whole, and keeps wrapping it
//! each time it is typed again. Following costs nothing while nothing is armed.
//!
//! Each verb has a `:keys` form (`{:outline:next:keys}`) that writes the outline in the layout's
//! own keys, with none of the theory's aliases: a theory whose notation spells `night` as `NĪT`
//! gets `TPHAOEUT` from the `:keys` form. With Plover's notation both read the same.
//!
//! `{:outline:raw}` is a mode, switched on and off by the same stroke: while it is on, every
//! stroke types its own notation as a word of its own instead of translating, so what is struck
//! reads as steno, not text (`{:outline:raw:keys}` writes it in keys). A stroke with no
//! translation of its own (a macro such as undo, however the theory spells it, or a transparent
//! control, these outline commands included) still runs, so `*` takes the last stroke back and
//! the same stroke ends the mode.
//!
//! `{:outline:next:each}` and `{:outline:explain:each}` (with `:keys` too) are the modal forms:
//! the outline of one word is followed as ever, and the stroke that starts the next word starts
//! a new outline instead of translating, word after word, until the same command again,
//! `{:normal}` or Escape. A stroke with no translation of its own runs only if it is one of the
//! mode controls or undo (as in raw mode): `*` takes the last outline back. With
//! `{:surround:each:...}` on, every outline is typed between the marks: `` `WUN -> one` ``.
//!
//! All of them are transparent strokes like the overlay controls: they stay out of the history and
//! keep the spacing and any pending join around them. The notation they type is a translation of
//! its own with no strokes: it is spaced and capitalised like a word, typed literally (braces in
//! an entry are text, not metas), can be undone like one, and never counts as the last outline.
//! Like the other controls they never repeat when held.

use super::action::Action;
use super::formatter::Context;

/// The engine command this meta makes: `outline_control:outline:last`, `...:next` or
/// `...:explain`.
pub const COMMAND: &str = "outline_control";

/// The meta's name.
pub const NAME: &str = "outline";

/// What the meta is asked to type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// The outline of the last translation
    Last,
    /// The notation of the next stroke
    Next,
    /// The notation of the next stroke and the entry it looks up to
    Explain,
    /// A mode, switched on and off: every stroke types its own notation instead of translating
    Raw,
}

/// How an outline is written.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Style {
    /// The theory's own notation when it ships one (see [`super::notation`]), else the layout's
    #[default]
    Notation,
    /// The layout's own keys, whatever the theory's notation is: every key of the stroke in
    /// steering order (`TPHAOEUT`), with no aliases
    Keys,
}

impl Style {
    /// The spelling after the verb: empty for the notation, `:keys` for the layout's keys.
    #[must_use]
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Notation => "",
            Self::Keys => ":keys",
        }
    }
}

impl Verb {
    /// The verb as the meta spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Last => "last",
            Self::Next => "next",
            Self::Explain => "explain",
            Self::Raw => "raw",
        }
    }
}

/// What a translation looks up to, for `{:outline:explain}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// An entry in the dictionaries (or a suffix key folded off one), or a plugin's reading, as
    /// raw text
    Found(String),
    /// A plugin was asked and did not answer in time
    Late,
    /// Nothing reads the stroke
    None,
}

/// The text `{:outline:explain}` types for an outline: `NOTATION -> ENTRY`.
///
/// `notation` is the outline written out and `entries` what its translations look up to,
/// separated by spaces, with braces escaped so an entry is typed as it is written and never runs.
#[must_use]
pub fn explanation(notation: &str, entries: &[Entry]) -> String {
    let shown: Vec<String> = entries
        .iter()
        .map(|entry| match entry {
            Entry::Found(text) => escape(text),
            Entry::Late => "(plugin late)".to_string(),
            Entry::None => "(none)".to_string(),
        })
        .collect();
    format!("{} -> {}", escape(notation), shown.join(" "))
}

/// Where `{:outline:next}` and `{:outline:explain}` stand.
#[derive(Debug, Default)]
pub enum Mode {
    /// Nothing armed: strokes translate as ever
    #[default]
    Off,
    /// Armed: the next stroke starts the outline to follow
    Armed(Verb, Style),
    /// Raw mode: every stroke types its own notation (see `{:outline:raw}`)
    Raw(Style),
    /// Following an outline: a stroke that grows it types it again
    Following(Box<Following>),
}

/// An outline being followed.
#[derive(Debug)]
pub struct Following {
    pub verb: Verb,
    pub style: Style,
    /// The text on the shadow before the outline's first stroke, to say what it resolves to
    pub base: String,
    /// A copy of the translator the strokes are struck on, to see how they group
    pub shadow: super::translate::Translator,
    /// The text typed for the outline so far
    pub typed: String,
    /// What plugins reported about the strokes they read while it was followed (the strokes
    /// read, and how they split into sound groups), so a part read before the last stroke is
    /// still written as its plugin split it
    pub groups: Vec<(Vec<u32>, Vec<Vec<u32>>)>,
}

/// `text` with every brace escaped, so the formatter types it as text (see
/// [`super::formatter::unescape_atom`]).
fn escape(text: &str) -> String {
    text.replace('{', "\\{").replace('}', "\\}")
}

/// Whether an entry's text carries `{:outline:`, which like the other controls must never repeat
/// when the stroke is held.
#[must_use]
pub fn is_in(text: &str) -> bool {
    text.to_ascii_lowercase().contains("{:outline:")
}

/// The verb and style `param` names (`next`, `explain:keys`, `raw`), or `None` for anything else.
#[must_use]
pub fn parse(param: &str) -> Option<(Verb, Style)> {
    parse_each(param).map(|(verb, style, _)| (verb, style))
}

/// [`parse`], and whether the command is the modal form (`each`).
///
/// `{:outline:explain:each}` follows word after word instead of one. The flags `keys` and
/// `each` come in either order; `each` is for `next` and `explain` only.
#[must_use]
pub fn parse_each(param: &str) -> Option<(Verb, Style, bool)> {
    let lower = param.trim().to_ascii_lowercase();
    let mut parts = lower.split(':').map(str::trim);
    let verb = parts.next()?;
    let (mut style, mut each) = (Style::Notation, false);
    for flag in parts {
        match flag {
            "keys" if style == Style::Notation => style = Style::Keys,
            "each" if !each => each = true,
            _ => return None,
        }
    }
    let verb = match verb {
        "last" => Verb::Last,
        "next" => Verb::Next,
        "explain" => Verb::Explain,
        "raw" => Verb::Raw,
        _ => return None,
    };
    if each && !matches!(verb, Verb::Next | Verb::Explain) {
        return None;
    }
    Some((verb, style, each))
}

/// The verb and style of an engine command `outline_control:outline:last`, as
/// `Engine::run_command` sees it after the first colon is split off (`outline:last`,
/// `outline:next:keys`).
#[must_use]
pub fn verb_of(args: &str) -> Option<(Verb, Style, bool)> {
    parse_each(args.split_once(':').map_or("", |(_, rest)| rest))
}

/// The action for `{:outline:param}`: no text and the engine command to run, or nothing at all
/// for a verb that isn't `last`, `next` or `explain`.
#[must_use]
pub fn meta_action(ctx: &Context, param: &str) -> Action {
    let Some((verb, style, each)) = parse_each(param) else {
        return ctx.new_action();
    };
    let mut action = ctx.copy_last_action();
    action.command = Some(format!(
        "{COMMAND}:{NAME}:{}{}{}",
        verb.as_str(),
        style.suffix(),
        if each { ":each" } else { "" }
    ));
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_spellings_parse() {
        let plain = |verb| Some((verb, Style::Notation));
        assert_eq!(parse("last"), plain(Verb::Last));
        assert_eq!(parse(" NEXT "), plain(Verb::Next));
        assert_eq!(parse("explain"), plain(Verb::Explain));
        assert_eq!(parse("raw"), plain(Verb::Raw));
        assert_eq!(parse("next:keys"), Some((Verb::Next, Style::Keys)));
        assert_eq!(parse("Raw:KEYS"), Some((Verb::Raw, Style::Keys)));
        assert_eq!(parse("next:sideways"), None);
        assert_eq!(parse("sideways"), None);
        assert_eq!(parse(""), None);
        assert_eq!(
            verb_of("outline:next"),
            Some((Verb::Next, Style::Notation, false))
        );
        assert_eq!(
            verb_of("outline:explain:keys"),
            Some((Verb::Explain, Style::Keys, false))
        );
        // The modal form, flags in either order, and only for next and explain
        assert_eq!(
            parse_each("explain:keys:each"),
            Some((Verb::Explain, Style::Keys, true))
        );
        assert_eq!(
            parse_each("next:each:keys"),
            Some((Verb::Next, Style::Keys, true))
        );
        assert_eq!(parse_each("raw:each"), None);
        assert_eq!(parse_each("next:each:each"), None);
        assert_eq!(verb_of("outline:other"), None);
    }

    #[test]
    fn entries_are_recognised() {
        assert!(is_in("{:outline:last}") && is_in("{:Outline:next}"));
        assert!(is_in("{:outline:explain}"));
        assert!(!is_in("{:tape:toggle}"));
    }

    #[test]
    fn an_explanation_escapes_the_entry() {
        let entry = Entry::Found("{^ing}".to_string());
        assert_eq!(explanation("+*-G", &[entry]), "+*-G -> \\{^ing\\}");
        let read = Entry::Found("word".to_string());
        assert_eq!(explanation("STKPW", &[read]), "STKPW -> word");
        assert_eq!(explanation("-Z", &[Entry::None]), "-Z -> (none)");
        assert_eq!(explanation("-Z", &[Entry::Late]), "-Z -> (plugin late)");
        let two = [Entry::Found("national".into()), Entry::None];
        assert_eq!(
            explanation("TPHAT/+-Z", &two),
            "TPHAT/+-Z -> national (none)"
        );
    }
}
