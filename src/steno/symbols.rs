//! Punctuation, symbols and key commands found by name or by the character itself.
//!
//! "What was the stroke for an em dash?" can't be asked by typing `—` when the stroke is what
//! you need to type it, and pasting is not always there. So the lookups also read a query as the
//! name of a symbol (`em dash`, `ellipsis`, `at sign`, `left bracket`, `tilde`, typed partly
//! too: `em d`, `ellip`) or of a key (`escape`, `ctrl c`, `shift left`, `f5`), and find every
//! entry that produces it, whatever the theory: the names are keymux's own table here, matched
//! against what each entry actually types (`{^}—{^}`, `{&°}`, `{^~|"}`, a raw `–`: an entry
//! is a hit when, typed on its own, it gives exactly the symbol) or the key combination it
//! presses (`{#Control_L(c)}`). A query that is the character itself (`—`, `@`) finds the
//! entries that type it whether or not the table names it.
//!
//! Both the overlay's live lookup ([`super::lookup`]) and the command line's ([`super::answer`])
//! place these rows, best first; neither lets them push an ordinary word out of first place.

use super::lookup::command_text;
use super::translate::Translator;

/// A symbol keymux knows the names of: every way it is written, and its names (lower case,
/// single spaces), the most common first.
struct Symbol {
    texts: &'static [&'static str],
    names: &'static [&'static str],
}

const fn sym(texts: &'static [&'static str], names: &'static [&'static str]) -> Symbol {
    Symbol { texts, names }
}

/// The symbols, roughly most asked for first: among equally good name matches this is the order
/// they are listed in (so `dash` lists the em dash, then the en dash, then the hyphen).
const SYMBOLS: &[Symbol] = &[
    sym(&["—"], &["em dash", "emdash", "mdash", "long dash", "dash"]),
    sym(&["–"], &["en dash", "endash", "ndash", "dash"]),
    sym(&["-"], &["hyphen", "minus", "dash", "hyphen minus"]),
    sym(&["…", "..."], &["ellipsis", "dots", "three dots"]),
    sym(&["."], &["period", "full stop", "dot", "point"]),
    sym(&[","], &["comma"]),
    sym(&[":"], &["colon"]),
    sym(&[";"], &["semicolon", "semi colon"]),
    sym(&["!"], &["exclamation mark", "exclamation point", "bang"]),
    sym(&["?"], &["question mark"]),
    sym(&["'"], &["apostrophe", "single quote", "quote"]),
    sym(&["\""], &["double quote", "quotation mark", "quote"]),
    sym(&["`"], &["backtick", "backquote", "grave accent", "grave"]),
    sym(&["‘"], &["left single quote", "open single quote"]),
    sym(&["’"], &["right single quote", "close single quote"]),
    sym(
        &["“"],
        &["left double quote", "open double quote", "open quote"],
    ),
    sym(
        &["”"],
        &["right double quote", "close double quote", "close quote"],
    ),
    sym(&["«"], &["left guillemet", "guillemet"]),
    sym(&["»"], &["right guillemet", "guillemet"]),
    sym(
        &["("],
        &[
            "left paren",
            "left parenthesis",
            "open paren",
            "open parenthesis",
            "opening parenthesis",
            "paren",
            "parenthesis",
            "round bracket",
        ],
    ),
    sym(
        &[")"],
        &[
            "right paren",
            "right parenthesis",
            "close paren",
            "close parenthesis",
            "closing parenthesis",
            "paren",
            "parenthesis",
            "round bracket",
        ],
    ),
    sym(
        &["["],
        &[
            "left bracket",
            "left square bracket",
            "open bracket",
            "opening bracket",
            "bracket",
            "square bracket",
        ],
    ),
    sym(
        &["]"],
        &[
            "right bracket",
            "right square bracket",
            "close bracket",
            "closing bracket",
            "bracket",
            "square bracket",
        ],
    ),
    sym(
        &["{"],
        &[
            "left brace",
            "left curly brace",
            "open brace",
            "opening brace",
            "brace",
            "curly brace",
            "curly bracket",
        ],
    ),
    sym(
        &["}"],
        &[
            "right brace",
            "right curly brace",
            "close brace",
            "closing brace",
            "brace",
            "curly brace",
            "curly bracket",
        ],
    ),
    sym(
        &["<"],
        &["less than", "left angle bracket", "angle bracket"],
    ),
    sym(
        &[">"],
        &["greater than", "right angle bracket", "angle bracket"],
    ),
    sym(&["@"], &["at sign", "at", "commercial at"]),
    sym(
        &["#"],
        &["hash", "number sign", "pound sign", "hashtag", "octothorpe"],
    ),
    sym(&["$"], &["dollar sign", "dollar"]),
    sym(&["%"], &["percent sign", "percent"]),
    sym(&["^"], &["caret", "circumflex", "hat"]),
    sym(&["&"], &["ampersand", "and sign"]),
    sym(&["*"], &["asterisk", "star"]),
    sym(&["+"], &["plus sign", "plus"]),
    sym(&["="], &["equals sign", "equal sign", "equals"]),
    sym(&["/"], &["slash", "forward slash", "solidus"]),
    sym(&["\\"], &["backslash", "back slash"]),
    sym(&["|"], &["pipe", "vertical bar", "bar"]),
    sym(&["~"], &["tilde"]),
    sym(&["_"], &["underscore", "low line"]),
    sym(&["°"], &["degree", "degree sign", "degrees"]),
    sym(&["²"], &["squared", "superscript two"]),
    sym(&["³"], &["cubed", "superscript three"]),
    sym(&["™"], &["trademark", "trade mark"]),
    sym(&["©"], &["copyright", "copyright sign"]),
    sym(&["®"], &["registered", "registered trademark"]),
    sym(&["§"], &["section sign", "section"]),
    sym(&["¶"], &["pilcrow", "paragraph sign"]),
    sym(&["•"], &["bullet"]),
    sym(&["·"], &["middle dot", "interpunct"]),
    sym(&["×"], &["times", "multiplication sign", "multiply"]),
    sym(&["÷"], &["division sign", "divide"]),
    sym(&["±"], &["plus minus", "plus or minus"]),
    sym(&["≠"], &["not equal", "not equals"]),
    sym(&["≤"], &["less than or equal", "less or equal"]),
    sym(&["≥"], &["greater than or equal", "greater or equal"]),
    sym(&["≈"], &["approximately", "almost equal"]),
    sym(&["→"], &["right arrow", "arrow"]),
    sym(&["←"], &["left arrow", "arrow"]),
    sym(&["€"], &["euro sign", "euro"]),
    sym(&["£"], &["pound sterling", "pound"]),
    sym(&["¥"], &["yen sign", "yen"]),
    sym(&["¢"], &["cent sign", "cent"]),
    sym(&["½"], &["one half", "half"]),
    sym(&["µ"], &["micro sign", "micro"]),
    sym(&["¡"], &["inverted exclamation mark"]),
    sym(&["¿"], &["inverted question mark"]),
    sym(&[" "], &["space"]),
    sym(&["\n"], &["new line", "newline", "line break"]),
    sym(&["\n\n"], &["new paragraph", "paragraph"]),
];

/// Formatting commands keymux knows the names of: the entry exactly as written (markers that
/// only say how it repeats or joins left out), and its names.
const METAS: &[(&str, &[&str])] = &[
    ("{-|}", &["capitalize next", "capital next", "cap next"]),
    (
        "{*-|}",
        &["capitalize last", "capitalize previous", "cap last"],
    ),
    ("{<}", &["uppercase next", "all caps next", "caps next"]),
    ("{*<}", &["uppercase last", "all caps last", "caps last"]),
    ("{>}", &["lowercase next"]),
    ("{*>}", &["lowercase last"]),
    ("{*?}", &["add space", "insert space", "retro space"]),
    ("{*!}", &["delete space", "remove space"]),
    ("{^}", &["attach", "glue", "no space"]),
    ("{}", &["cancel formatting", "null"]),
];

/// Friendly names of the keys in a `{#...}` key command, by their X keysym names (compared
/// without case). Any other key is named by its keysym, lower case, `_` as a space (`F5` is
/// `f5`, `Print` is `print`).
const KEYS: &[(&str, &[&str])] = &[
    ("Control_L", &["ctrl", "control"]),
    ("Control_R", &["ctrl", "control"]),
    ("Shift_L", &["shift"]),
    ("Shift_R", &["shift"]),
    ("Alt_L", &["alt"]),
    ("Alt_R", &["alt"]),
    ("Super_L", &["super", "win", "meta"]),
    ("Super_R", &["super", "win", "meta"]),
    // The short names `{#control(c)}` is also written with
    ("control", &["ctrl", "control"]),
    ("ctrl", &["ctrl", "control"]),
    ("super", &["super", "win", "meta"]),
    ("Return", &["enter", "return"]),
    ("KP_Enter", &["enter", "return"]),
    ("Escape", &["escape", "esc"]),
    ("BackSpace", &["backspace", "back space"]),
    ("Delete", &["delete", "del"]),
    ("Tab", &["tab"]),
    ("Caps_Lock", &["caps lock", "capslock"]),
    ("Left", &["left", "left arrow"]),
    ("Right", &["right", "right arrow"]),
    ("Up", &["up", "up arrow"]),
    ("Down", &["down", "down arrow"]),
    ("Page_Up", &["page up", "pgup"]),
    ("Page_Down", &["page down", "pgdn"]),
    ("Prior", &["page up", "pgup"]),
    ("Next", &["page down", "pgdn"]),
    ("Print", &["print screen", "print"]),
    ("space", &["space"]),
];

/// Most names a key combination is matched by (each key's names, in every combination).
const MAX_COMBO_NAMES: usize = 32;

/// How well a query names something: lower is better.
type Tier = u8;

/// The query as names are compared with it: lower case, `+`, `_` and `-` as spaces, single
/// spaces (`Ctrl+C` is `ctrl c`, `em-dash` is `em dash`).
fn normalize(query: &str) -> String {
    query
        .to_lowercase()
        .replace(['+', '_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// How well `query` (normalized) matches `name`: 0 the name itself, 1 the start of it (from 3
/// characters), 2 the start of some of its words in order (`dash` in `em dash`, `left br` in
/// `left bracket`, from 3 characters). A two-letter query only finds a name it is all of, so
/// `le` is not every `left ...`.
fn name_tier(query: &str, name: &str) -> Option<Tier> {
    if query == name {
        return Some(0);
    }
    if query.chars().count() < 3 {
        return None;
    }
    if name.starts_with(query) {
        return Some(1);
    }
    let mut words = name.split(' ');
    query
        .split(' ')
        .all(|part| words.any(|word| word.starts_with(part)))
        .then_some(2)
}

fn best_tier<'a>(query: &str, names: impl IntoIterator<Item = &'a str>) -> Option<Tier> {
    names
        .into_iter()
        .filter_map(|name| name_tier(query, name))
        .min()
}

/// `text` with the characters a dictionary entry wraps its meaning in left out (braces, attach
/// and carry marks, the glue mark): what is left of a symbol entry is the symbol.
fn bare(text: &str) -> String {
    text.replace("~|", "")
        .chars()
        .filter(|c| !matches!(c, '{' | '}' | '^' | '&'))
        .collect()
}

/// The key combination an entry presses and nothing else (`{#Escape}`, `{#Return}{^}`), with
/// its `{:firstup}` and `{:transparent}` markers left out. `None` for any other entry.
fn key_combo(shown: &str) -> Option<&str> {
    let rest = shown.strip_prefix("{^}").unwrap_or(shown);
    let rest = rest.strip_suffix("{^}").unwrap_or(rest);
    let combo = rest.strip_prefix("{#")?.strip_suffix('}')?;
    (!combo.contains(['{', '}']) && !combo.trim().is_empty()).then_some(combo)
}

/// Every name a key combination goes by: one name of each key, in the order they are written
/// (`{#Control_L(Shift_L(Left))}` is `ctrl shift left`, `control shift left arrow`, ...).
fn combo_names(combo: &str) -> Vec<String> {
    let mut names = vec![String::new()];
    for key in combo
        .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .filter(|key| !key.is_empty())
    {
        let own: Vec<String> = KEYS
            .iter()
            .find(|(sym, _)| sym.eq_ignore_ascii_case(key))
            .map_or_else(
                || vec![key.to_lowercase().replace('_', " ")],
                |(_, names)| names.iter().map(ToString::to_string).collect(),
            );
        names = names
            .iter()
            .flat_map(|head| {
                own.iter().map(move |name| {
                    if head.is_empty() {
                        name.clone()
                    } else {
                        format!("{head} {name}")
                    }
                })
            })
            .take(MAX_COMBO_NAMES)
            .collect();
    }
    names
}

/// What a symbol row shows: the symbol, or, for one made of whitespace that would show as
/// nothing, the entry as written (`{^~|\n^}`, its line break as `\n`).
fn shown_symbol(output: &str, entry: &str) -> String {
    if output.trim().is_empty() {
        entry.replace('\n', "\\n").replace('\t', "\\t")
    } else {
        output.to_string()
    }
}

/// One symbol or key command the query found: what to show and an outline that types it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The symbol (`—`), or the command as written (`{#Escape}`)
    pub text: String,
    pub strokes: Vec<u32>,
}

/// What the query wants, before the dictionary is read.
struct Wanted {
    /// Texts an entry may type, each with how well the query named it and its place in the
    /// table
    texts: Vec<(String, Tier, usize)>,
    /// Formatting commands, the same
    metas: Vec<(&'static str, Tier, usize)>,
    /// The normalized query, when key commands are matched by name
    keys: Option<String>,
}

fn wanted(query: &str) -> Wanted {
    if !query.chars().any(char::is_alphanumeric) {
        // The character itself: what types it, named or not, and the other ways it is written
        // (`...` for `…`)
        let mut texts = vec![(query.to_string(), 0, 0)];
        for (order, symbol) in SYMBOLS.iter().enumerate() {
            if symbol.texts.contains(&query) {
                for &text in symbol.texts {
                    if text != query {
                        texts.push((text.to_string(), 0, order));
                    }
                }
            }
        }
        return Wanted {
            texts,
            metas: Vec::new(),
            keys: None,
        };
    }
    let query = normalize(query);
    let mut texts = Vec::new();
    for (order, symbol) in SYMBOLS.iter().enumerate() {
        if let Some(tier) = best_tier(&query, symbol.names.iter().copied()) {
            for &text in symbol.texts {
                texts.push((text.to_string(), tier, order));
            }
        }
    }
    let metas = METAS
        .iter()
        .enumerate()
        .filter_map(|(order, (meta, names))| {
            best_tier(&query, names.iter().copied())
                .map(|tier| (*meta, tier, SYMBOLS.len() + order))
        })
        .collect();
    Wanted {
        texts,
        metas,
        keys: Some(query),
    }
}

/// The symbols and key commands `query` names or is, each with its outlines, best first.
///
/// The best-named first (the name itself, then its start, then the start of its words), then in the
/// table's order, each one's outlines fewest strokes first, then fewest keys. At most `limit`
/// rows. `base` is a translator with nothing typed; entries are proved by typing them on a copy
/// of it. `None` once `cancelled` says so.
#[must_use]
pub fn find(
    base: &Translator,
    query: &str,
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Option<Vec<Hit>> {
    let query = query.trim_matches(' ');
    // One letter names nothing worth a scan
    let named = query.chars().any(char::is_alphanumeric);
    if query.is_empty() || limit == 0 || (named && query.chars().count() < 2) {
        return Some(Vec::new());
    }
    let wanted = wanted(query);
    if wanted.texts.is_empty() && wanted.metas.is_empty() && wanted.keys.is_none() {
        return Some(Vec::new());
    }
    // (tier, order, shown, strokes)
    let mut found: Vec<(Tier, usize, String, Vec<u32>)> = Vec::new();
    let candidate = |text: &str| {
        (text.contains("{#") && wanted.keys.is_some())
            || (text.starts_with('{') && !wanted.metas.is_empty())
            || wanted
                .texts
                .iter()
                .any(|(symbol, _, _)| text.contains(symbol.as_str()))
    };
    for (strokes, text) in base.dictionary().iter_where(&candidate) {
        if cancelled() {
            return None;
        }
        let shown = command_text(text);
        if let (Some(query), Some(combo)) = (&wanted.keys, key_combo(&shown)) {
            let names = combo_names(combo);
            if let Some(tier) = best_tier(query, names.iter().map(String::as_str)) {
                found.push((tier, usize::MAX, shown, strokes.to_vec()));
            }
            continue;
        }
        if let Some(&(_, tier, order)) = wanted.metas.iter().find(|(meta, _, _)| *meta == shown) {
            found.push((tier, order, shown, strokes.to_vec()));
            continue;
        }
        if wanted.texts.is_empty() || bare(&shown).chars().any(char::is_alphanumeric) {
            continue;
        }
        // Typed on its own, it gives exactly the symbol
        let mut probe = base.clone();
        for &bits in strokes {
            probe.stroke(bits);
        }
        if probe.was_unmatched() {
            continue;
        }
        let typed = probe.text();
        let output = if typed.trim().is_empty() {
            typed.trim_matches(' ')
        } else {
            typed.trim()
        };
        if let Some((symbol, tier, order)) =
            wanted.texts.iter().find(|(symbol, _, _)| symbol == output)
        {
            found.push((
                *tier,
                *order,
                shown_symbol(symbol, &shown),
                strokes.to_vec(),
            ));
        }
    }
    // Each symbol's outlines together, the symbols ranked by their best-named outline
    let mut groups: Vec<(Tier, usize, String, Vec<Vec<u32>>)> = Vec::new();
    for (tier, order, shown, strokes) in found {
        match groups.iter_mut().find(|group| group.2 == shown) {
            Some(group) => {
                if (tier, order) < (group.0, group.1) {
                    (group.0, group.1) = (tier, order);
                }
                if !group.3.contains(&strokes) {
                    group.3.push(strokes);
                }
            }
            None => groups.push((tier, order, shown, vec![strokes])),
        }
    }
    let cost = |strokes: &Vec<u32>| {
        (
            strokes.len(),
            strokes.iter().map(|s| s.count_ones()).sum::<u32>(),
            strokes.clone(),
        )
    };
    for group in &mut groups {
        group.3.sort_by_key(cost);
    }
    // Key commands (order `usize::MAX`) in order of their best outline among equals
    groups.sort_by_key(|(tier, order, _, outlines)| (*tier, *order, outlines.first().map(cost)));
    Some(
        groups
            .into_iter()
            .flat_map(|(_, _, text, outlines)| {
                outlines.into_iter().map(move |strokes| Hit {
                    text: text.clone(),
                    strokes,
                })
            })
            .take(limit)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steno::dict::Dictionary;
    use crate::steno::layout::Layout;

    // The entries are dictionary metas, not format strings.
    #[allow(clippy::literal_string_with_formatting_args)]
    const DICT: &str = r#"{
        "-T": "the",
        "TKA*RB": "dash",
        "PH-RB": "{^}—{^}",
        "TPH-RB": "{^}–{^}",
        "H-PB": "{^-^}",
        "SKWR*RBGS": "{^...}",
        "TK*G": "{&°}",
        "AT": "{^@^}",
        "PR-PBL": "{~|(^}",
        "P*PB": "{^}({^}",
        "PR*PB": "{^)}",
        "TP-PL": "{.}",
        "T*LD": "{^~^}",
        "R-R": "{^~|\n^}",
        "EFBG": "{#Escape}",
        "R*EUT": "{:firstup:except=R*}{#Return}{^}",
        "KHR-BG": "{#Control_L(c)}",
        "KHR*RB": "{#Control_L(Shift_L(Left))}",
        "STKPWHR*FBLGTS": "{^}{#control(escape)}{^}",
        "KPA*": "{-|}",
        "TKAPB": "don't",
        "KWROE": "{^}^{^}"
    }"#;

    fn base() -> Translator {
        let mut dict = Dictionary::default();
        dict.merge_json(DICT, &Layout::plover()).unwrap();
        Translator::new(dict)
    }

    fn found(query: &str) -> Vec<(String, String)> {
        find(&base(), query, 20, &|| false)
            .unwrap()
            .into_iter()
            .map(|hit| (hit.text, Layout::plover().render_strokes(&hit.strokes)))
            .collect()
    }

    fn texts(query: &str) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for (text, _) in found(query) {
            if !seen.contains(&text) {
                seen.push(text);
            }
        }
        seen
    }

    #[test]
    fn a_symbol_is_found_by_its_name() {
        assert_eq!(found("em dash"), [("—".into(), "PH-RB".into())]);
        assert_eq!(found("en dash"), [("–".into(), "TPH-RB".into())]);
        assert_eq!(found("ellipsis"), [("...".into(), "SKWR*RBGS".into())]);
        assert_eq!(found("at sign"), [("@".into(), "AT".into())]);
        assert_eq!(found("degree"), [("°".into(), "TK*G".into())]);
        assert_eq!(found("tilde"), [("~".into(), "T*LD".into())]);
        assert_eq!(found("caret"), [("^".into(), "KWROE".into())]);
        assert_eq!(texts("period"), ["."]);
    }

    #[test]
    fn half_a_name_finds_it_and_the_name_itself_ranks_first() {
        assert_eq!(texts("em d"), ["—"]);
        assert_eq!(texts("ellip"), ["..."]);
        assert_eq!(texts("emdash"), ["—"]);
        assert_eq!(texts("Em-Dash"), ["—"]);
        // Every dash, the em dash first, then the en dash, then the hyphen
        assert_eq!(texts("dash"), ["—", "–", "-"]);
        // Two letters are too few to start a name
        assert_eq!(found("le"), Vec::<(String, String)>::new());
        assert_eq!(found("da"), Vec::<(String, String)>::new());
    }

    #[test]
    fn every_entry_that_types_a_symbol_is_listed_fewest_keys_first() {
        // Glued, attached on one side, or carrying the next word's case: all type `(`
        let rows = found("left paren");
        let outlines: Vec<&str> = rows.iter().map(|(_, o)| o.as_str()).collect();
        assert_eq!(outlines, ["P*PB", "PR-PBL"]);
        assert!(rows.iter().all(|(text, _)| text == "("));
    }

    #[test]
    fn the_character_itself_finds_what_types_it() {
        assert_eq!(found("—"), [("—".into(), "PH-RB".into())]);
        assert_eq!(found("@"), [("@".into(), "AT".into())]);
        // `…` is also written `...`
        assert_eq!(found("…"), [("...".into(), "SKWR*RBGS".into())]);
        // A word with the character in it is no symbol
        assert_eq!(found("'"), Vec::<(String, String)>::new());
    }

    #[test]
    fn whitespace_is_shown_as_its_entry() {
        assert_eq!(found("new line"), [("{^~|\\n^}".into(), "R-R".into())]);
    }

    #[test]
    fn a_key_command_is_found_by_its_keys_names() {
        assert_eq!(texts("escape"), ["{#Escape}", "{^}{#control(escape)}{^}"]);
        assert_eq!(texts("esc"), ["{#Escape}", "{^}{#control(escape)}{^}"]);
        // Its markers are not shown
        assert_eq!(found("enter"), [("{#Return}{^}".into(), "R*EUT".into())]);
        assert_eq!(texts("ctrl+c"), ["{#Control_L(c)}"]);
        assert_eq!(texts("control c"), ["{#Control_L(c)}"]);
        assert_eq!(texts("ctrl shift left"), ["{#Control_L(Shift_L(Left))}"]);
        assert_eq!(texts("ctrl esc"), ["{^}{#control(escape)}{^}"]);
        // `ctrl` alone starts both, the shorter one first
        assert_eq!(
            texts("ctrl"),
            [
                "{#Control_L(c)}",
                "{#Control_L(Shift_L(Left))}",
                "{^}{#control(escape)}{^}"
            ]
        );
    }

    #[test]
    fn a_formatting_command_is_found_by_its_name() {
        assert_eq!(found("capitalize next"), [("{-|}".into(), "KPA*".into())]);
    }

    #[test]
    fn names_are_compared_word_by_word() {
        assert_eq!(name_tier("em dash", "em dash"), Some(0));
        assert_eq!(name_tier("em d", "em dash"), Some(1));
        assert_eq!(name_tier("dash", "em dash"), Some(2));
        assert_eq!(name_tier("left br", "left square bracket"), Some(2));
        assert_eq!(name_tier("bracket left", "left bracket"), None);
        assert_eq!(name_tier("at", "at sign"), None);
        assert_eq!(name_tier("at", "at"), Some(0));
    }
}
