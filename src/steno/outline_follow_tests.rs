//! `{:outline:next}` and `{:outline:explain}` following a whole translation, through a real
//! engine over a steno folder: multi-stroke entries, a plugin's joined run, a mod that continues
//! the outline, a pending `{:surround:next:...}`, undo and the double strike.

use super::unload_tests::Rig;
use super::*;
use crate::steno::journal;
use std::fs;

#[allow(clippy::literal_string_with_formatting_args)] // dictionary entries, not formats
const DICT: &str = r##"{
    "PHRO*PBT": "{:outline:next}", "PHRO*EPBT": "{:outline:explain}",
    "PHRO*PBTS": "{:outline:next:keys}", "PHRO*EPBTS": "{:outline:explain:keys}",
    "PHRO*RPBS": "{:outline:last:keys}", "PHRO*RPB": "{:outline:last}",
    "PHRO*RBGS": "{:outline:raw}", "PHRO*RBGZ": "{:outline:raw:keys}", "*": "=undo",
    "TPHAT": "national", "KPA": "{-|}", "TKAOEU": "die", "KPA/TKAOEU": "today",
    "#TR-RL": "{:surround:next:`}", "+-Z": "{^ize}"
}"##;

/// Reads the one joined run `TPHAT/+STKPWAEUGS`, and nothing else.
const READER: &str = r#"
#[no_mangle]
pub extern "C" fn alloc(len: i32) -> i32 {
    let mut v: Vec<u8> = vec![0u8; len as usize];
    let ptr = v.as_mut_ptr();
    std::mem::forget(v);
    ptr as i32
}

#[no_mangle]
pub extern "C" fn fallback(ptr: i32, len: i32) -> i64 {
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    if input != b"TPHAT/+STKPWAEUGS" {
        return -1;
    }
    let mut out: Vec<u8> = b"internationalization".to_vec();
    let out_len = out.len();
    let out_ptr = out.as_mut_ptr();
    std::mem::forget(out);
    (i64::from(out_ptr as i32) << 32) | i64::from(out_len as i32)
}
"#;

/// An engine over the rig's folder plus [`DICT`], `+` an extra key; `joins` makes it the
/// layer's join key, and `files` are more files for the folder.
fn engine(rig: &Rig, joins: bool, files: &[(&str, &str)]) -> StenoEngine {
    fs::write(rig.dict_dir.join("00-outline.json"), DICT).unwrap();
    for (name, text) in files {
        fs::write(rig.dict_dir.join(name), text).unwrap();
    }
    let mut config = rig.config();
    config.extra_keys = vec!['+'];
    if joins {
        config.join_keys = vec!['+'];
    }
    // No reading is late by accident on a busy machine
    config.plugin_deadline_ms = 10_000;
    let history = journal::new_shared(crate::steno::formatter::Formatter::default());
    let mut engine =
        StenoEngine::from_config(&config, true, &rig.config_dir, None, &history, "t").unwrap();
    engine.wait_until_loaded();
    engine
}

/// Strike each stroke (`*` is undo), and say what is on screen.
fn typed(engine: &mut StenoEngine, strokes: &str) -> String {
    for text in strokes.split_whitespace() {
        let stroke = engine
            .layout
            .parse_stroke(text)
            .unwrap_or_else(|| panic!("{text} is not a stroke"));
        engine.translate(stroke, false);
    }
    engine.translator.text()
}

fn joined_engine(name: &str) -> (Rig, StenoEngine) {
    let rig = Rig::new(name);
    let engine = engine(&rig, true, &[("03-reader.rs", READER)]);
    (rig, engine)
}

#[test]
fn explain_follows_a_joined_run_and_retypes_it_whole() {
    let (_rig, mut e) = joined_engine("outline-explain-run");
    assert_eq!(typed(&mut e, "PHRO*EPBT TPHAT"), "TPHAT -> national");
    assert_eq!(
        typed(&mut e, "+STKPWAEUGS"),
        "TPHAT/+STKPWAEUGS -> internationalization"
    );
    // A stroke that starts a translation of its own ends it, and translates as ever
    assert_eq!(
        typed(&mut e, "KAT"),
        "TPHAT/+STKPWAEUGS -> internationalization cat"
    );
}

#[test]
fn next_follows_a_joined_run() {
    let (_rig, mut e) = joined_engine("outline-next-run");
    assert_eq!(typed(&mut e, "PHRO*PBT TPHAT"), "TPHAT");
    assert_eq!(typed(&mut e, "+STKPWAEUGS"), "TPHAT/+STKPWAEUGS");
    assert_eq!(typed(&mut e, "TKOG"), "TPHAT/+STKPWAEUGS dog");
}

#[test]
fn explain_follows_a_multi_stroke_entry() {
    let (_rig, mut e) = joined_engine("outline-explain-entry");
    assert_eq!(typed(&mut e, "PHRO*EPBT KPA"), "KPA -> {-|}");
    assert_eq!(typed(&mut e, "TKAOEU"), "KPA/TKAOEU -> today");
    let (_rig, mut e) = joined_engine("outline-next-entry");
    assert_eq!(typed(&mut e, "PHRO*PBT KPA TKAOEU KAT"), "KPA/TKAOEU cat");
}

#[test]
fn a_pending_surround_wraps_the_explanation_each_time_it_is_typed() {
    let (_rig, mut e) = joined_engine("outline-surround");
    assert_eq!(
        typed(&mut e, "#TR-RL PHRO*EPBT TPHAT"),
        "`TPHAT -> national`"
    );
    assert_eq!(
        typed(&mut e, "+STKPWAEUGS"),
        "`TPHAT/+STKPWAEUGS -> internationalization`"
    );
    // Used up: the next word is not wrapped
    assert_eq!(
        typed(&mut e, "KAT"),
        "`TPHAT/+STKPWAEUGS -> internationalization` cat"
    );
}

#[test]
fn undo_takes_back_the_whole_explanation() {
    let (_rig, mut e) = joined_engine("outline-undo");
    assert_eq!(
        typed(&mut e, "KAT PHRO*EPBT TPHAT +STKPWAEUGS *"),
        "cat",
        "the explanation goes as one, the shorter one is not put back"
    );
    assert_eq!(typed(&mut e, "*"), "");
    // Undo in the middle of an entry too, and following has ended
    assert_eq!(typed(&mut e, "PHRO*PBT KPA *"), "");
    assert_eq!(typed(&mut e, "TKAOEU"), "die");
}

#[test]
fn the_arming_stroke_struck_twice_types_itself_once() {
    let (_rig, mut e) = joined_engine("outline-double");
    assert_eq!(typed(&mut e, "PHRO*PBT PHRO*PBT"), "PHRO*PBT");
    assert_eq!(typed(&mut e, "KAT"), "PHRO*PBT cat");
    let (_rig, mut e) = joined_engine("outline-double-explain");
    assert_eq!(
        typed(&mut e, "PHRO*EPBT PHRO*EPBT KAT"),
        "PHRO*EPBT -> {:outline:explain} cat"
    );
    // Struck again while following: following ends and it arms again
    let (_rig, mut e) = joined_engine("outline-rearm");
    assert_eq!(
        typed(&mut e, "PHRO*EPBT TPHAT PHRO*EPBT KAT"),
        "TPHAT -> national KAT -> cat"
    );
}

#[test]
fn a_mod_continues_the_outline_past_the_engines_grouping() {
    // `+` is no join key here: the engine starts a new translation with `+-Z`
    let rig = Rig::new("outline-no-mod");
    let mut e = engine(&rig, false, &[]);
    assert_eq!(typed(&mut e, "PHRO*EPBT TPHAT +-Z"), "TPHAT -> nationalize");
    // The documented mod makes every `+` stroke continue it
    let rig = Rig::new("outline-mod");
    let source = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/plugins/outline-join.rs"),
    )
    .unwrap();
    let mut e = engine(&rig, false, &[("04-outline-join.rs", &source)]);
    assert_eq!(
        typed(&mut e, "PHRO*EPBT TPHAT +-Z"),
        "TPHAT/+-Z -> national {^ize}"
    );
    assert_eq!(typed(&mut e, "KAT"), "TPHAT/+-Z -> national {^ize} cat");
    // And it changes nothing outside following
    assert_eq!(
        typed(&mut e, "TPHAT +-Z"),
        "TPHAT/+-Z -> national {^ize} cat nationalize"
    );
}

/// A stand-in for a theory's notation file: `TPH` is `N`, `-PL` is `M`, number strokes in letters.
const NOTATION: &str = r#"{"number": "letters", "left": {"TPH": "N"}, "right": {"PL": "M"}}"#;

#[test]
fn the_outline_commands_write_the_theorys_notation_when_its_folder_has_one() {
    let rig = Rig::new("outline-notation");
    let mut e = engine(
        &rig,
        false,
        &[(crate::steno::notation::FILE_NAME, NOTATION)],
    );
    assert_eq!(typed(&mut e, "PHRO*PBT TPHAT"), "NAT");
    assert_eq!(
        typed(&mut e, "PHRO*EPBT KPA TKAOEU"),
        "NAT KPA/TKAOEU -> today"
    );
    let rig = Rig::new("outline-notation-explain");
    let mut e = engine(
        &rig,
        false,
        &[(crate::steno::notation::FILE_NAME, NOTATION)],
    );
    assert_eq!(
        typed(&mut e, "PHRO*EPBT #TR-RL"),
        "#TR-RL -> {:surround:next:`}"
    );
    // The tape writes strokes the same way
    let path = rig.dict_dir.join("tape.txt");
    e.tape = Some(tape::Tape::with_layout(path.clone(), e.layout.clone()));
    e.notation_to_tape();
    e.translate(e.layout.parse_stroke("TPHAT").unwrap(), false);
    e.tape.as_ref().unwrap().flush();
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.split_whitespace().nth(1), Some("NAT"), "{text}");
}

#[test]
fn without_a_notation_file_the_outline_commands_write_plovers_notation() {
    let rig = Rig::new("outline-plover");
    let mut e = engine(&rig, false, &[]);
    assert_eq!(typed(&mut e, "PHRO*PBT TPHAT"), "TPHAT");
    assert_eq!(typed(&mut e, "PHRO*PBT #TR-RL"), "TPHAT 2R-R8");
}

/// A strict stand-in for lyk's notation: `TPH` is `N`, `-GS` is `ŠN`, `-PL` is `M`, and only
/// the outlines in `agree` have a known split (any other stroke is written a key each).
const STRICT: &str = r#"{"number": "letters", "left": {"TPH": "N"},
    "right": {"GS": "ŠN", "PL": "M"}, "agree": ["TPH-GS", "TPHAT", "+-PL"]}"#;

/// An engine over [`DICT`] and [`STRICT`] (plus `files`), with a tape file and its own overlay.
fn strict_engine(rig: &Rig, files: &[(&str, &str)]) -> StenoEngine {
    let words = r#"{"TPH-GS": "nation", "+-PL": "{^ism}"}"#;
    let mut all = vec![
        (crate::steno::notation::FILE_NAME, STRICT),
        ("01-words.json", words),
    ];
    all.extend_from_slice(files);
    let mut e = engine(rig, false, &all);
    e.hub = Box::leak(Box::default());
    e.tape = Some(tape::Tape::with_layout(
        rig.dict_dir.join("tape.txt"),
        e.layout.clone(),
    ));
    e.notation_to_tape();
    e
}

/// Each stroke line of the tape file, as it writes the stroke.
fn tape_file_strokes(rig: &Rig, e: &StenoEngine) -> Vec<String> {
    e.tape.as_ref().unwrap().flush();
    fs::read_to_string(rig.dict_dir.join("tape.txt"))
        .unwrap()
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_string))
        .collect()
}

/// Each line of the overlay's tape, as it draws the stroke.
fn overlay_strokes(e: &StenoEngine) -> Vec<String> {
    e.hub
        .snapshot()
        .tape
        .iter()
        .map(|entry| {
            e.notation
                .render_stroke_pieces_split(entry.stroke, entry.split.as_deref())
                .into_iter()
                .map(|piece| piece.text)
                .collect()
        })
        .collect()
}

#[test]
fn a_stroke_outline_next_took_is_on_the_tape_as_the_notation_it_typed() {
    let rig = Rig::new("outline-tape-next");
    let mut e = strict_engine(&rig, &[]);
    assert_eq!(typed(&mut e, "PHRO*PBT TPH-GS"), "N-ŠN");
    // The arming stroke is on the tape too, raw: it has no known split
    assert_eq!(tape_file_strokes(&rig, &e), ["PHRO*PBT", "N-ŠN"]);
    assert_eq!(overlay_strokes(&e), ["PHRO*PBT", "N-ŠN"]);
    // Translated as ever afterwards, and written the same way
    assert_eq!(typed(&mut e, "TPH-GS"), "N-ŠN nation");
    assert_eq!(tape_file_strokes(&rig, &e), ["PHRO*PBT", "N-ŠN", "N-ŠN"]);
    assert_eq!(overlay_strokes(&e), ["PHRO*PBT", "N-ŠN", "N-ŠN"]);
}

#[test]
fn explain_of_a_run_a_mod_joins_writes_each_stroke_as_its_tape_line() {
    let rig = Rig::new("outline-tape-explain-run");
    let source = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/plugins/outline-join.rs"),
    )
    .unwrap();
    let mut e = strict_engine(&rig, &[("04-outline-join.rs", &source)]);
    // `TPHAT/+-PL` is not known whole: each translation is written as its own outline is
    assert_eq!(
        typed(&mut e, "PHRO*EPBT TPHAT +-PL"),
        "NAT/+-M -> national {^ism}"
    );
    assert_eq!(tape_file_strokes(&rig, &e), ["PHRO*EPBT", "NAT", "+-M"]);
    assert_eq!(overlay_strokes(&e), ["PHRO*EPBT", "NAT", "+-M"]);
}

#[test]
fn a_stroke_with_no_known_split_stays_raw_when_an_outline_command_takes_it() {
    let rig = Rig::new("outline-tape-raw");
    let mut e = strict_engine(&rig, &[]);
    assert_eq!(typed(&mut e, "PHRO*PBT TPH-PL"), "TPH-PL");
    assert_eq!(tape_file_strokes(&rig, &e), ["PHRO*PBT", "TPH-PL"]);
    assert_eq!(overlay_strokes(&e), ["PHRO*PBT", "TPH-PL"]);
    // `{:outline:last}` writes the last translation as its tape line reads
    let rig = Rig::new("outline-tape-last");
    let mut e = strict_engine(&rig, &[("02-last.json", r#"{"HRAFT": "{:outline:last}"}"#)]);
    assert_eq!(typed(&mut e, "TPH-GS HRAFT"), "nation N-ŠN");
    assert_eq!(tape_file_strokes(&rig, &e), ["N-ŠN", "HRAFT"]);
}

fn notation_engine(name: &str) -> (Rig, StenoEngine) {
    let rig = Rig::new(name);
    let engine = engine(
        &rig,
        false,
        &[(crate::steno::notation::FILE_NAME, NOTATION)],
    );
    (rig, engine)
}

#[test]
fn the_keys_forms_write_every_key_where_the_notation_has_aliases() {
    let (_rig, mut e) = notation_engine("outline-keys");
    assert_eq!(typed(&mut e, "PHRO*PBT TPHAT"), "NAT");
    assert_eq!(typed(&mut e, "PHRO*PBTS TPHAT"), "NAT TPHAT");
    let (_rig, mut e) = notation_engine("outline-keys-explain");
    assert_eq!(
        typed(&mut e, "PHRO*EPBTS KPA TKAOEU"),
        "KPA/TKAOEU -> today"
    );
    let (_rig, mut e) = notation_engine("outline-keys-last");
    assert_eq!(typed(&mut e, "TPHAT PHRO*RPB"), "national NAT");
    assert_eq!(typed(&mut e, "PHRO*RPBS"), "national NAT TPHAT");
}

#[test]
fn raw_mode_types_each_stroke_as_notation_until_the_same_stroke_ends_it() {
    let (_rig, mut e) = notation_engine("outline-raw");
    assert_eq!(typed(&mut e, "PHRO*RBGS"), "");
    assert_eq!(typed(&mut e, "TPHAT KAT"), "NAT KAT");
    // Undo still works, taking the last stroke's text back
    assert_eq!(typed(&mut e, "*"), "NAT");
    assert_eq!(typed(&mut e, "PHRO*RBGS"), "NAT");
    assert_eq!(typed(&mut e, "TPHAT"), "NAT national");
}

#[test]
fn raw_keys_mode_writes_keys_and_either_toggle_switches_style() {
    let (_rig, mut e) = notation_engine("outline-raw-keys");
    assert_eq!(typed(&mut e, "PHRO*RBGZ TPHAT"), "TPHAT");
    // The other style switches over instead of ending the mode
    assert_eq!(typed(&mut e, "PHRO*RBGS TPHAT"), "TPHAT NAT");
    assert_eq!(typed(&mut e, "PHRO*RBGS TPHAT"), "TPHAT NAT national");
}

#[test]
fn raw_mode_runs_a_theorys_own_undo_and_the_view_controls() {
    let rig = Rig::new("outline-raw-undo");
    let mut e = engine(
        &rig,
        false,
        &[(
            "02-undo.json",
            r#"{"R*EUD": "{:undo_or:Control_L(BackSpace)}", "-T": "{:transparent}{:overlay:toggle}"}"#,
        )],
    );
    assert_eq!(typed(&mut e, "PHRO*RBGS TPHAT KAT"), "TPHAT KAT");
    assert_eq!(typed(&mut e, "R*EUD"), "TPHAT");
    // A view control only changes what is seen: it runs in raw mode too
    assert_eq!(typed(&mut e, "-T"), "TPHAT");
    assert_eq!(typed(&mut e, "PHRO*RBGS KAT"), "TPHAT cat");
}

/// The tape file's lines after the strokes in `strokes`, each on its own line.
fn tape_after(rig: &Rig, e: &mut StenoEngine, strokes: &str) -> Vec<String> {
    let path = rig.dict_dir.join("tape.txt");
    e.tape = Some(tape::Tape::with_layout(path.clone(), e.layout.clone()));
    e.notation_to_tape();
    typed(e, strokes);
    e.tape.as_ref().unwrap().flush();
    fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn raw_mode_puts_what_each_stroke_resolves_to_on_the_tape() {
    let (rig, mut e) = notation_engine("outline-raw-tape");
    let lines = tape_after(&rig, &mut e, "PHRO*RBGS TPHAT KPA TKAOEU");
    let text = lines.join("\n");
    assert!(text.contains("=> national"), "{text}");
    // A multi-stroke entry resolves on its last stroke, the first having made no word yet
    assert!(text.contains("=> today"), "{text}");
    // The typed notation is still what the line says it typed
    assert!(text.contains("NAT"), "{text}");
}

#[test]
fn undo_in_raw_mode_takes_back_what_the_shadow_resolved_too() {
    let (rig, mut e) = notation_engine("outline-raw-undo-tape");
    let lines = tape_after(&rig, &mut e, "PHRO*RBGS TPHAT * TPHAT");
    let text = lines.join("\n");
    assert_eq!(text.matches("=> national").count(), 2, "{text}");
    assert!(!text.contains("national national"), "{text}");
}

#[test]
fn next_mode_puts_the_resolved_word_on_the_tape_and_explain_does_not_repeat_it() {
    let (rig, mut e) = notation_engine("outline-next-tape");
    let text = tape_after(&rig, &mut e, "PHRO*PBT TPHAT").join("\n");
    assert!(text.contains("=> national"), "{text}");
    let (rig, mut e) = notation_engine("outline-explain-tape");
    let text = tape_after(&rig, &mut e, "PHRO*EPBT TPHAT").join("\n");
    assert!(
        !text.contains("=>  ") && text.matches("=> ").count() == 0,
        "{text}"
    );
}

#[test]
fn normal_lets_go_of_raw_mode_and_what_is_armed() {
    let (_rig, mut e) = notation_engine("outline-normal");
    assert_eq!(typed(&mut e, "PHRO*RBGS TPHAT"), "NAT");
    e.normal();
    assert_eq!(typed(&mut e, "TPHAT"), "NAT national");
    // An armed outline is let go too
    e.translate(e.layout.parse_stroke("PHRO*PBT").unwrap(), false);
    e.normal();
    assert_eq!(typed(&mut e, "KAT"), "NAT national cat");
    // A wrap armed before is let go
    assert_eq!(typed(&mut e, "#TR-RL"), "NAT national cat");
    e.normal();
    assert_eq!(typed(&mut e, "KAT"), "NAT national cat cat");
}

#[test]
#[allow(clippy::literal_string_with_formatting_args)] // dictionary entries, not formats
fn a_normal_stroke_does_the_same_from_inside_raw_mode() {
    let rig = Rig::new("outline-normal-stroke");
    let mut e = engine(
        &rig,
        false,
        &[("02-n.json", r#"{"PHRO*": "{:transparent}{:normal}"}"#)],
    );
    assert_eq!(typed(&mut e, "PHRO*RBGS TPHAT"), "TPHAT");
    assert_eq!(typed(&mut e, "PHRO*"), "TPHAT");
    assert_eq!(typed(&mut e, "TPHAT"), "TPHAT national");
}

#[test]
fn raw_mode_survives_leaving_and_entering_the_layer_and_what_is_armed_does_not() {
    let (_rig, mut e) = notation_engine("outline-raw-sticky");
    typed(&mut e, "PHRO*RBGS");
    e.enter();
    assert_eq!(typed(&mut e, "TPHAT"), "NAT");
    let (_rig, mut e) = notation_engine("outline-armed-drops");
    typed(&mut e, "PHRO*PBT");
    e.enter();
    assert_eq!(typed(&mut e, "TPHAT"), "national");
}

#[test]
fn the_tape_writes_the_stroke_in_keys_or_the_notation_as_the_mode_says() {
    let (rig, mut e) = notation_engine("outline-tape-style");
    let lines = tape_after(&rig, &mut e, "PHRO*RBGS TPHAT");
    let last = lines.last().unwrap();
    assert_eq!(
        last.split_whitespace().nth(1),
        Some("NAT"),
        "aliases: {last}"
    );
    let (rig, mut e) = notation_engine("outline-tape-style-keys");
    let lines = tape_after(&rig, &mut e, "PHRO*RBGZ TPHAT");
    let last = lines.last().unwrap();
    assert_eq!(
        last.split_whitespace().nth(1),
        Some("TPHAT"),
        "keys: {last}"
    );
    assert!(last.contains("=> national"), "{last}");
}

/// Controls for the mode tests: pass one stroke through, the grave wrap mode, `{:normal}`.
#[allow(clippy::literal_string_with_formatting_args)] // dictionary entries, not formats
const CONTROLS: &str = r#"{
    "PHRO*Z": "{:transparent}{:normal:next}",
    "TKR*": "{:transparent}{:surround:each:`}",
    "PHRO*": "{:transparent}{:normal}"
}"#;

fn controls_engine(name: &str) -> (Rig, StenoEngine) {
    let rig = Rig::new(name);
    let engine = engine(&rig, false, &[("02-controls.json", CONTROLS)]);
    (rig, engine)
}

#[test]
fn raw_mode_types_other_outline_commands_as_their_outline() {
    let (_rig, mut e) = controls_engine("raw-types-commands");
    assert_eq!(
        typed(&mut e, "PHRO*RBGS PHRO*PBT PHRO*EPBT #TR-RL"),
        "PHRO*PBT PHRO*EPBT 2R-R8"
    );
    // Raw mode is still on: nothing was armed
    assert_eq!(typed(&mut e, "TPHAT"), "PHRO*PBT PHRO*EPBT 2R-R8 TPHAT");
}

#[test]
fn normal_next_lets_one_stroke_act_and_the_mode_carries_on() {
    let (_rig, mut e) = controls_engine("raw-pass-next");
    assert_eq!(
        typed(&mut e, "PHRO*RBGS TPHAT PHRO*Z TPHAT"),
        "TPHAT national"
    );
    assert_eq!(typed(&mut e, "TPHAT"), "TPHAT national TPHAT");
}

#[test]
fn the_wrap_mode_wraps_every_word_until_normal() {
    let (_rig, mut e) = controls_engine("wrap-each");
    assert_eq!(typed(&mut e, "KAT TKR* TPHAT KAT"), "cat `national` `cat`");
    assert_eq!(typed(&mut e, "PHRO* KAT"), "cat `national` `cat` cat");
}

#[test]
fn the_wrap_mode_wraps_each_outline_in_raw_mode_and_only_normal_ends_it() {
    let (_rig, mut e) = controls_engine("wrap-each-raw");
    assert_eq!(typed(&mut e, "PHRO*RBGS TKR* TPHAT KAT"), "`TPHAT` `KAT`");
    assert_eq!(typed(&mut e, "TKR* TPHAT"), "`TPHAT` `KAT` `TPHAT`");
    assert_eq!(
        typed(&mut e, "PHRO* TPHAT"),
        "`TPHAT` `KAT` `TPHAT` national"
    );
}

/// The modal outline strokes, one of them with the backtick wrap as lyk writes it.
#[allow(clippy::literal_string_with_formatting_args)] // dictionary entries, not formats
const MODAL: &str = r##"{
    "#PHRO*EPBT": "{:transparent}{:outline:explain:each}{:surround:each:`}",
    "#PHRO*PBT": "{:transparent}{:outline:next:each}",
    "PHRO*PBTD": "{:transparent}{:surround:once:`}{:outline:next}",
    "PHRO*RPBD": "{:transparent}{:surround:once:`}{:outline:last}",
    "PHRO*": "{:transparent}{:normal}"
}"##;

fn modal_engine(name: &str) -> (Rig, StenoEngine) {
    let rig = Rig::new(name);
    let engine = engine(&rig, false, &[("02-modal.json", MODAL)]);
    (rig, engine)
}

#[test]
fn modal_explain_writes_word_after_word_each_in_backticks() {
    let (_rig, mut e) = modal_engine("modal-explain");
    assert_eq!(
        typed(&mut e, "#PHRO*EPBT TPHAT KAT"),
        "`TPHAT -> national` `KAT -> cat`"
    );
    // A multi-stroke word is one outline, typed again in place as it grows
    assert_eq!(
        typed(&mut e, "KPA TKAOEU"),
        "`TPHAT -> national` `KAT -> cat` `KPA/TKAOEU -> today`"
    );
    // Undo takes the last outline back, and the mode carries on
    assert_eq!(typed(&mut e, "*"), "`TPHAT -> national` `KAT -> cat`");
    assert_eq!(
        typed(&mut e, "TPHAT"),
        "`TPHAT -> national` `KAT -> cat` `TPHAT -> national`"
    );
    // Striking it again changes nothing: normal ends it, and the wrap with it
    assert_eq!(
        typed(&mut e, "#PHRO*EPBT KAT"),
        "`TPHAT -> national` `KAT -> cat` `TPHAT -> national` `KAT -> cat`"
    );
    assert_eq!(
        typed(&mut e, "PHRO* KAT"),
        "`TPHAT -> national` `KAT -> cat` `TPHAT -> national` `KAT -> cat` cat"
    );
}

#[test]
fn modal_next_writes_outlines_until_normal() {
    let (_rig, mut e) = modal_engine("modal-next");
    assert_eq!(
        typed(&mut e, "#PHRO*PBT TPHAT KPA TKAOEU"),
        "TPHAT KPA/TKAOEU"
    );
    assert_eq!(typed(&mut e, "PHRO* KAT"), "TPHAT KPA/TKAOEU cat");
}

#[test]
fn the_modal_form_survives_leaving_and_entering_the_layer() {
    let (_rig, mut e) = modal_engine("modal-enter");
    typed(&mut e, "#PHRO*PBT TPHAT");
    e.enter();
    assert_eq!(typed(&mut e, "KAT"), "TPHAT KAT");
}

#[test]
#[allow(clippy::literal_string_with_formatting_args)] // dictionary entries, not formats
fn the_lookup_opens_in_every_modal_mode() {
    let rig = Rig::new("modal-lookup");
    let lookup = r##"{
        "#PHRO*EPBT": "{:transparent}{:outline:explain:each}{:surround:each:`}",
        "PHRUP": "{:transparent}{:lookup:open}",
        "PHRUPD": "{:transparent}{:lookup:close}",
        "PHRO*": "{:transparent}{:normal}"
    }"##;
    let mut e = engine(&rig, false, &[("02-lookup.json", lookup)]);
    for (mode, written) in [
        ("PHRO*RBGS", "TPHAT"),
        ("#PHRO*EPBT", "`TPHAT -> national`"),
    ] {
        assert_eq!(
            typed(&mut e, &format!("{mode} TPHAT PHRUP")),
            written,
            "{mode}"
        );
        assert!(e.lookup.is_some(), "the lookup is open in {mode}");
        typed(&mut e, "PHRUPD");
        assert!(e.lookup.is_none());
        // Still in the mode, and normal ends it
        typed(&mut e, "PHRO* *");
        assert_eq!(typed(&mut e, "TPHAT"), "national", "{mode}");
        typed(&mut e, "*");
    }
}

#[test]
fn a_one_shot_outline_in_backticks_wraps_that_outline_only() {
    let (_rig, mut e) = modal_engine("once-ticks");
    assert_eq!(typed(&mut e, "PHRO*PBTD KPA TKAOEU"), "`KPA/TKAOEU`");
    assert_eq!(typed(&mut e, "KAT"), "`KPA/TKAOEU` cat");
    assert_eq!(typed(&mut e, "PHRO*RPBD"), "`KPA/TKAOEU` cat `KAT`");
}

#[test]
fn a_modal_stroke_without_backticks_drops_the_backticks_of_the_one_before() {
    let (_rig, mut e) = modal_engine("modal-switch");
    assert_eq!(typed(&mut e, "#PHRO*EPBT TPHAT"), "`TPHAT -> national`");
    assert_eq!(typed(&mut e, "#PHRO*PBT KAT"), "`TPHAT -> national` KAT");
}
