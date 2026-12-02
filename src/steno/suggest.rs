//! Suggestions: "you wrote that in more strokes than the dictionary needs."
//!
//! After a stroke, the last few plain words that strokes wrote are looked up as one text. When
//! the dictionary has an outline for the whole run that takes fewer strokes than the run did
//! (a phrase entry for `I want`, a one-stroke word you wrote as two), it is suggested, as Plover's
//! suggestions window does. Nothing here knows any theory: it only asks the dictionary which
//! outlines type a text exactly, so it works for whatever dictionary is loaded.

use super::commands::proper_outlines_in;
use super::translate::Translator;

/// The most words (translations) a suggestion looks back over.
pub const MAX_WORDS: usize = 6;

/// A shorter outline for the newest words in `recent`, if the dictionary has one, and how many
/// words it writes.
///
/// `recent` is oldest first, as [`Translator::recent_words`] gives it. The longest run that has
/// a saving wins, so a phrase is preferred to a single word.
#[must_use]
pub fn shorter_outline(
    base: &Translator,
    recent: &[(Vec<u32>, String)],
) -> Option<(Vec<u32>, usize)> {
    let fresh = base.fresh();
    let count = recent.len();
    (1..=count.min(MAX_WORDS)).rev().find_map(|len| {
        let run = &recent[count - len..];
        let used: usize = run.iter().map(|(strokes, _)| strokes.len()).sum();
        // One stroke is already as short as it gets
        if used < 2 {
            return None;
        }
        let text = run
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        proper_outlines_in(&fresh, &text)
            .into_iter()
            .next()
            .filter(|best| best.len() < used)
            .map(|best| (best, len))
    })
}
