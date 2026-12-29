//! Why a stroke the board's brain translated typed something else than keymux would have: a
//! category per disagreement, counted for `keymux board`. Only counts are kept, never the text
//! or the strokes.

use serde::{Deserialize, Serialize};

/// Most characters either side may have after the shared start for [`Divergence::Orthography`].
const SUFFIX: usize = 4;
/// Fewest characters the two share for [`Divergence::Orthography`].
const STEM: usize = 3;

/// One cause of a disagreement, in the order `keymux board` lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Divergence {
    /// The two histories differ: a shadow with nothing typed agrees with the board, or
    /// something happened on the PC's side since the board's last stroke
    History,
    /// Only the letter case differs
    Case,
    /// Only the spaces differ
    Spacing,
    /// The same text after another number of backspaces
    Backspaces,
    /// The board typed the stroke itself (no entry, or no reading in time), keymux translated it
    BoardRaw,
    /// The reverse: the board has an entry keymux lacks
    KeymuxRaw,
    /// The same start of a word, joined to a suffix differently (a guess)
    Orthography,
    Other,
}

impl Divergence {
    /// The name `keymux board` shows.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Case => "case",
            Self::Spacing => "spacing",
            Self::Backspaces => "backspaces",
            Self::BoardRaw => "board_raw",
            Self::KeymuxRaw => "keymux_raw",
            Self::Orthography => "orthography",
            Self::Other => "other",
        }
    }
}

/// What a stroke typed on one side.
#[derive(Clone, Copy, Debug)]
pub struct Typed<'a> {
    pub backspaces: usize,
    pub text: &'a str,
    /// The text is the stroke's own keys: nothing read it
    pub raw: bool,
}

/// Why `ours` and `board`, which differ, do. `history`: the difference goes with what was typed
/// before the stroke.
#[must_use]
pub fn classify(ours: Typed, board: Typed, history: bool) -> Divergence {
    if history {
        return Divergence::History;
    }
    if board.raw && !ours.raw {
        return Divergence::BoardRaw;
    }
    if ours.raw && !board.raw {
        return Divergence::KeymuxRaw;
    }
    if ours.text == board.text {
        return Divergence::Backspaces;
    }
    if ours.backspaces == board.backspaces && ours.text.to_lowercase() == board.text.to_lowercase()
    {
        return Divergence::Case;
    }
    let letters = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
    if letters(ours.text) == letters(board.text) {
        return Divergence::Spacing;
    }
    if joined_differently(ours.text.trim(), board.text.trim()) {
        return Divergence::Orthography;
    }
    Divergence::Other
}

fn joined_differently(a: &str, b: &str) -> bool {
    let shared = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let rest = |s: &str| s.chars().count() - shared;
    shared >= STEM && rest(a) <= SUFFIX && rest(b) <= SUFFIX
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(backspaces: usize, text: &str) -> Typed<'_> {
        Typed {
            backspaces,
            text,
            raw: false,
        }
    }

    fn raw(text: &str) -> Typed<'_> {
        Typed {
            raw: true,
            ..typed(0, text)
        }
    }

    #[test]
    fn each_kind_of_difference_has_its_category() {
        let why = |a, b| classify(a, b, false);
        assert_eq!(why(typed(0, " cat"), typed(0, " Cat")), Divergence::Case);
        assert_eq!(why(typed(0, " cat"), typed(0, "cat")), Divergence::Spacing);
        assert_eq!(why(typed(3, "s"), typed(2, "s")), Divergence::Backspaces);
        assert_eq!(why(typed(0, " cat"), raw("KAT ")), Divergence::BoardRaw);
        assert_eq!(why(raw("KAT"), typed(0, " cat")), Divergence::KeymuxRaw);
        assert_eq!(
            why(typed(0, " hoping"), typed(0, " hopping")),
            Divergence::Orthography
        );
        assert_eq!(why(typed(0, " cat"), typed(0, " dog")), Divergence::Other);
        assert_eq!(why(typed(0, " at"), typed(0, " as")), Divergence::Other);
        assert_eq!(why(raw("KAT"), raw("TKOG")), Divergence::Other);
    }

    #[test]
    fn a_difference_that_goes_with_the_history_is_history() {
        assert_eq!(
            classify(typed(0, " cat"), raw("KAT"), true),
            Divergence::History
        );
    }
}
