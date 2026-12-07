//! `keymux steno read`: what a written stroke stream types.
//!
//! The strokes someone pasted (`KPA THE KAT, TPHOU`) go through the engine's own translator
//! one after another, so dictionaries, plugins, joins, undo and capitals behave as they do when
//! struck. Words are separated by spaces, an outline's strokes may be joined with `/`, and each
//! line is read on its own. Punctuation written against a stroke (`KAT,`) and anything that is
//! not stroke notation stay as written.

use super::notation::Notation;
use super::translate::Translator;
use std::time::Duration;

/// Nobody is waiting on a held key here, so a plugin gets all the time its reading takes.
const DEADLINE: Duration = Duration::from_secs(5);
/// Punctuation that may be written after a stroke, and before it.
const AFTER: &[char] = &[',', '.', '?', '!', ';', ':', '"', '\'', ')', ']', '…'];
const BEFORE: &[char] = &['"', '\'', '(', '['];

/// The strokes typed since the last thing written as it stands.
struct Run<'a> {
    base: &'a Translator,
    typing: Option<Translator>,
    capital: bool,
}

impl Run<'_> {
    fn stroke(&mut self, bits: u32) {
        self.typing
            .get_or_insert_with(|| {
                let mut translator = self.base.clone();
                let mut options = translator.options();
                options.start_attached = true;
                options.start_capitalized = self.capital;
                translator.set_options(options);
                translator.set_plugin_deadline(DEADLINE);
                translator
            })
            .stroke(bits);
    }

    /// Move what the run typed onto `line`: after a space, or `glued` to an opening mark.
    fn end(&mut self, line: &mut String, glued: bool) {
        let Some(translator) = self.typing.take() else {
            return;
        };
        self.capital = false;
        if glued {
            line.push_str(translator.text().trim_start());
        } else {
            append(line, &translator.text());
        }
    }
}

fn append(line: &mut String, text: &str) {
    let spaced = !line.is_empty()
        && !text.is_empty()
        && !line.ends_with(char::is_whitespace)
        && !text.starts_with(char::is_whitespace);
    if spaced {
        line.push(' ');
    }
    line.push_str(text);
}

fn read_line(base: &Translator, notation: &Notation, line: &str) -> String {
    let mut out = String::new();
    let mut run = Run {
        base,
        typing: None,
        capital: false,
    };
    for token in line.split_whitespace() {
        let parse = |text: &str| notation.parse_strokes_trimmed(text);
        let (mut before, mut core, mut after) = ("", token, "");
        let mut strokes = parse(core);
        if strokes.is_none() {
            core = token.trim_start_matches(BEFORE);
            before = &token[..token.len() - core.len()];
            let kept = core.trim_end_matches(AFTER);
            after = &core[kept.len()..];
            core = kept;
            strokes = parse(core);
        }
        let Some(strokes) = strokes else {
            run.end(&mut out, false);
            append(&mut out, token);
            run.capital = token.ends_with(['.', '?', '!']);
            continue;
        };
        let opened = !before.is_empty();
        if opened {
            run.end(&mut out, false);
            append(&mut out, before);
        }
        for bits in strokes {
            run.stroke(bits);
        }
        if opened || !after.is_empty() {
            run.end(&mut out, opened);
        }
        if !after.is_empty() {
            out.push_str(after);
            run.capital = after.contains(['.', '?', '!']);
        }
    }
    run.end(&mut out, false);
    out
}

/// The text `stream` types, line for line, over `base`'s dictionaries and plugins.
#[must_use]
pub fn read(base: &Translator, notation: &Notation, stream: &str) -> String {
    stream
        .lines()
        .map(|line| read_line(base, notation, line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steno::dict::Dictionary;
    use crate::steno::layout::Layout;

    fn typed(stream: &str) -> String {
        let mut dict = Dictionary::default();
        dict.merge_json(
            r#"{"KAT": "cat", "TKOG": "dog", "KAT/HRAOG": "catalog", "-G": "{^ing}",
                "KPA": "{^}{-|}", "TP-PL": "{.}", "*": "=undo"}"#,
            &Layout::plover(),
        )
        .unwrap();
        read(
            &Translator::new(dict),
            &Notation::load(Layout::plover(), &[], std::path::Path::new("")),
            stream,
        )
    }

    #[test]
    fn strokes_type_one_after_another() {
        assert_eq!(typed("KAT TKOG"), "cat dog");
        assert_eq!(typed("KPA KAT -G TP-PL TKOG"), "Catting. Dog");
    }

    #[test]
    fn an_outline_spans_spaces_and_slashes_and_undo_takes_back() {
        assert_eq!(typed("KAT HRAOG"), "catalog");
        assert_eq!(typed("KAT/HRAOG TKOG"), "catalog dog");
        assert_eq!(typed("KAT TKOG * KAT"), "cat cat");
    }

    #[test]
    fn written_punctuation_and_words_stay_and_lines_are_kept() {
        assert_eq!(typed("KAT, TKOG. KAT"), "cat, dog. Cat");
        assert_eq!(typed("lol KAT (TKOG) \"KAT\""), "lol cat (dog) \"cat\"");
        assert_eq!(typed("KAT\n\nTKOG"), "cat\n\ndog");
    }
}
