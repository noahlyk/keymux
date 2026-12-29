//! Steno capture through the real `KeymapProcessor`: strokes are typed, unmapped
//! keys are swallowed, and the layer's own remaps still work.

use crate::config::{Config, Layer};
use crate::event_processor::{KeymapProcessor, ProcessResult};
use crate::keycode::KeyCode;
use std::path::Path;

const CONFIG: &str = r#"(
    remaps: {
        KC_TAB: MO("chords"),
        KC_CAPS: Key(KC_ESC),
    },
    layers: {
        "chords": (
            kind: Steno((
                dictionaries: ["DICT"],
            )),
            remaps: {
                KC_ESC: Key(KC_ESC),
            },
            disabled_in_game_mode: true,
        ),
    },
    game_mode: (
        remaps: {},
    ),
)"#;

/// Writes a config and dictionary into a unique temp directory and builds a processor.
struct Fixture {
    dir: crate::test_dir::TestDir,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = crate::test_dir::TestDir::new(&format!("keymux-steno-{name}"));
        Self { dir }
    }

    fn processor(&self) -> KeymapProcessor {
        self.processor_from(CONFIG)
    }

    /// A keyboard that starts on the steno layer, like a steno-only board with `default_layer`.
    fn steno_processor(&self) -> KeymapProcessor {
        self.processor_from(&CONFIG.replacen("(\n", "(\n    default_layer: Some(\"chords\"),\n", 1))
    }

    fn processor_from(&self, config_text: &str) -> KeymapProcessor {
        self.processor_with(config_text, r#"{"KAT": "cat", "-PB": "and"}"#)
    }

    fn processor_with(&self, config_text: &str, dictionary: &str) -> KeymapProcessor {
        let dict = self.dir.join("main.json");
        std::fs::write(&dict, dictionary).unwrap();
        let config_path = self.dir.join("config.ron");
        std::fs::write(&config_path, config_text.replace("DICT", &path_str(&dict))).unwrap();
        let config = Config::load(&config_path).unwrap();
        let mut keymap = KeymapProcessor::new(&config, config_path, 0);
        keymap.wait_for_steno_dictionaries();
        keymap
    }
}

/// Right Ctrl toggles the steno layer on and off, like the config this is meant for.
const TOGGLE_CONFIG: &str = r#"(
    remaps: {
        KC_RCTL: TG("steno"),
    },
    layers: {
        "steno": (
            kind: Steno((
                dictionaries: ["DICT"],
            )),
            remaps: {
                KC_RCTL: TG("steno"),
            },
            disabled_in_game_mode: true,
        ),
    },
    game_mode: (
        remaps: {},
    ),
)"#;

#[test]
fn tg_latches_after_release_and_toggles_off() {
    let fixture = Fixture::new("toggle");
    let dict = fixture.dir.join("main.json");
    std::fs::write(&dict, r#"{"KAT": "cat"}"#).unwrap();
    let config_path = fixture.dir.join("toggle.ron");
    std::fs::write(
        &config_path,
        TOGGLE_CONFIG.replace("DICT", &path_str(&dict)),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    let mut p = KeymapProcessor::new(&config, config_path, 0);
    p.wait_for_steno_dictionaries();

    // Press and release: the layer stays on
    p.process_key(KeyCode::KC_RCTL, true);
    p.process_key(KeyCode::KC_RCTL, false);
    assert_eq!(p.current_layer_name(), "steno");

    // Strokes work while latched
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]),
        ProcessResult::TypeString("cat".to_string())
    );

    // Pressing it again on the steno layer exits it (via the layer's own remap)
    p.process_key(KeyCode::KC_RCTL, true);
    p.process_key(KeyCode::KC_RCTL, false);
    assert_eq!(p.current_layer_name(), "base");
}

fn path_str(path: &Path) -> String {
    path.display().to_string()
}

/// Switch to the steno layer. `MO` is momentary here, so the activation key stays held.
#[test]
fn stray_space_during_a_chord_does_not_disturb_the_stroke() {
    let fixture = Fixture::new("stray-space");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    // Space lands in the middle of "cat". It is swallowed, and the stroke still completes
    assert_eq!(p.process_key(KeyCode::KC_S, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_SPC, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_SPC, false), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_C, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_P, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_S, false), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_C, false), ProcessResult::None);
    assert_eq!(
        p.process_key(KeyCode::KC_P, false),
        ProcessResult::TypeString("cat".to_string())
    );
}

#[test]
fn a_key_swallowed_on_press_is_swallowed_on_release_too() {
    let fixture = Fixture::new("swallowed-release");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    // With text on the tape, Space is swallowed on the steno layer. Hold it, then leave the
    // layer before letting go
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    assert_eq!(p.process_key(KeyCode::KC_SPC, true), ProcessResult::None);
    p.process_key(KeyCode::KC_TAB, false);
    assert_eq!(p.current_layer_name(), "base");
    // Its release must not reach the output as a key-up nobody pressed
    assert_eq!(p.process_key(KeyCode::KC_SPC, false), ProcessResult::None);
}

#[test]
fn backspace_is_swallowed_whether_or_not_the_tape_has_text() {
    let fixture = Fixture::new("backspace");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    // "cat" is typed. Backspace doesn't delete on the steno layer
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    assert_eq!(p.process_key(KeyCode::KC_BSPC, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_BSPC, false), ProcessResult::None);
    // Undo still removes all of "cat"
    assert_eq!(p.process_key(KeyCode::KC_T, true), ProcessResult::None);
    assert_eq!(
        p.process_key(KeyCode::KC_T, false),
        ProcessResult::Retype {
            backspaces: 3,
            text: String::new(),
        }
    );
    // The tape is empty now, and Backspace still does nothing
    assert_eq!(p.process_key(KeyCode::KC_BSPC, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_BSPC, false), ProcessResult::None);
}

fn enter_steno(p: &mut KeymapProcessor) {
    p.process_key(KeyCode::KC_TAB, true);
    assert_eq!(p.current_layer_name(), "chords");
}

/// Press and release a set of keys in order, returning the result of the last release.
fn chord(p: &mut KeymapProcessor, keys: &[KeyCode]) -> ProcessResult {
    for key in keys {
        assert_eq!(p.process_key(*key, true), ProcessResult::None);
    }
    let mut last = ProcessResult::None;
    for key in keys {
        last = p.process_key(*key, false);
    }
    last
}

#[test]
fn chord_on_steno_layer_types_dictionary_text() {
    let fixture = Fixture::new("chord");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    // K- A- -T is "cat"
    let result = chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    assert_eq!(result, ProcessResult::TypeString("cat".to_string()));
}

#[test]
fn unmapped_keys_are_swallowed_not_leaked_to_base() {
    let fixture = Fixture::new("swallow");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    // KC_CAPS remaps to Escape on the base layer, but the steno layer must not leak it
    assert_eq!(p.process_key(KeyCode::KC_CAPS, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_CAPS, false), ProcessResult::None);
    // Q is a stroke key, so it types the stroke it makes, with no entry, as its keys
    assert_eq!(p.process_key(KeyCode::KC_Q, true), ProcessResult::None);
    assert_eq!(
        p.process_key(KeyCode::KC_Q, false),
        ProcessResult::TypeString("S-".to_string())
    );
}

#[test]
fn layer_remaps_still_apply_to_non_stroke_keys() {
    let fixture = Fixture::new("remap");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    let press = p.process_key(KeyCode::KC_ESC, true);
    assert_ne!(press, ProcessResult::None);
}

#[test]
fn game_mode_hands_keys_back_to_normal_remapping() {
    let fixture = Fixture::new("game");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    p.set_game_mode(true);
    // KC_D is a stroke key, but this layer is disabled in game mode, so it's an ordinary key
    assert_eq!(
        p.process_key(KeyCode::KC_D, true),
        ProcessResult::EmitKey(KeyCode::KC_D, true)
    );
    assert_eq!(
        p.process_key(KeyCode::KC_D, false),
        ProcessResult::EmitKey(KeyCode::KC_D, false)
    );
}

#[test]
fn stroke_released_after_layer_exit_still_types_with_send() {
    let fixture = Fixture::new("exit");
    let mut p = fixture.processor_from(&CONFIG.replace(
        "dictionaries: [\"DICT\"],",
        "dictionaries: [\"DICT\"], leave_mid_stroke: Send,",
    ));
    enter_steno(&mut p);

    assert_eq!(p.process_key(KeyCode::KC_S, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_C, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_P, true), ProcessResult::None);
    p.deactivate_layer_for_test(&Layer("chords".to_string()));
    assert_eq!(p.process_key(KeyCode::KC_S, false), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_C, false), ProcessResult::None);
    assert_eq!(
        p.process_key(KeyCode::KC_P, false),
        ProcessResult::TypeString("cat".to_string())
    );
}

#[test]
fn reentering_a_steno_layer_carries_on_from_what_was_typed() {
    let fixture = Fixture::new("reenter");
    let mut p = fixture.processor();
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );

    // Leaving and coming back carries on: the cursor is still after "cat"
    p.deactivate_layer_for_test(&Layer("chords".to_string()));
    enter_steno(&mut p);
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString(" cat".to_string())
    );
}

#[test]
fn a_layer_can_start_a_fresh_sentence_each_time_it_is_entered() {
    let fixture = Fixture::new("reenter-fresh");
    let mut p = fixture.processor_from(&CONFIG.replace(
        "dictionaries: [\"DICT\"],",
        "dictionaries: [\"DICT\"], fresh_on_enter: true,",
    ));
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );
    p.deactivate_layer_for_test(&Layer("chords".to_string()));
    enter_steno(&mut p);
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );
}

fn tap(p: &mut KeymapProcessor, key: KeyCode) {
    p.process_key(key, true);
    p.process_key(key, false);
}

#[test]
fn words_typed_by_hand_are_undone_by_steno_a_word_at_a_time() {
    let fixture = Fixture::new("typed-undo");
    let mut p = fixture.processor();
    // "hi yo" on the base layer
    for key in [
        KeyCode::KC_H,
        KeyCode::KC_I,
        KeyCode::KC_SPC,
        KeyCode::KC_Y,
        KeyCode::KC_O,
    ] {
        tap(&mut p, key);
    }
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    // The word after a word typed by hand is spaced from it
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString(" cat".to_string())
    );
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_T]),
        ProcessResult::Retype {
            backspaces: 4,
            text: String::new()
        }
    );
    // Then the word typed by hand goes whole
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_T]),
        ProcessResult::Retype {
            backspaces: 2,
            text: String::new()
        }
    );
}

#[test]
fn a_caret_key_makes_steno_forget_what_was_typed_by_hand() {
    let fixture = Fixture::new("typed-fence");
    let mut p = fixture.processor();
    for key in [KeyCode::KC_H, KeyCode::KC_I, KeyCode::KC_LEFT] {
        tap(&mut p, key);
    }
    enter_steno(&mut p);
    // Where the caret is now is unknown, so nothing is undone by guessing
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]),
        ProcessResult::TypeString("cat".to_string())
    );
}

#[test]
fn two_keyboards_share_what_was_typed_and_either_can_undo_it() {
    let fixture = Fixture::new("shared-history");
    let mut a = fixture.processor();
    let config_path = fixture.dir.join("config.ron");
    let config = Config::load(&config_path).unwrap();
    let mut b = KeymapProcessor::with_history(&config, config_path, 0, a.shared_history());
    b.wait_for_steno_dictionaries();
    enter_steno(&mut a);
    enter_steno(&mut b);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    assert_eq!(
        chord(&mut a, &cat),
        ProcessResult::TypeString("cat".to_string())
    );
    // The other keyboard takes it back
    assert_eq!(
        chord(&mut b, &[KeyCode::KC_T]),
        ProcessResult::Retype {
            backspaces: 3,
            text: String::new()
        }
    );
}

#[test]
fn space_types_a_space_and_the_next_word_does_not_add_another() {
    let fixture = Fixture::new("space-word");
    let mut p = fixture.processor();
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );

    // Space is swallowed while "cat" is on the tape: it types nothing
    assert_eq!(p.process_key(KeyCode::KC_SPC, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_SPC, false), ProcessResult::None);

    // "and" gets its own leading space, since the screen has "cat" before it
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_I, KeyCode::KC_K]),
        ProcessResult::TypeString(" and".to_string())
    );
}

#[test]
fn undo_takes_back_a_word_typed_after_a_space() {
    let fixture = Fixture::new("space-undo");
    let mut p = fixture.processor();
    enter_steno(&mut p);
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    p.process_key(KeyCode::KC_SPC, true);
    p.process_key(KeyCode::KC_SPC, false);
    chord(&mut p, &[KeyCode::KC_I, KeyCode::KC_K]);

    // `*` removes " and", the space that goes with it included, and leaves "cat"
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_T]),
        ProcessResult::Retype {
            backspaces: 4,
            text: String::new(),
        }
    );
}

#[test]
fn undo_with_nothing_on_the_tape_presses_ctrl_backspace() {
    let fixture = Fixture::new("undo-empty-tape");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    // `*` with nothing typed on this layer takes back a word with the keys that do it
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_T]),
        ProcessResult::Ops(vec![crate::steno::translate::OutputOp::Keys(vec![
            (KeyCode::KC_LCTL, true),
            (KeyCode::KC_BSPC, true),
            (KeyCode::KC_BSPC, false),
            (KeyCode::KC_LCTL, false),
        ])])
    );
}

#[test]
fn toggling_back_into_steno_carries_on_from_what_was_typed_between() {
    let fixture = Fixture::new("toggle-reenter");
    let dict = fixture.dir.join("main.json");
    std::fs::write(&dict, r#"{"KAT": "cat"}"#).unwrap();
    let config_path = fixture.dir.join("toggle.ron");
    std::fs::write(
        &config_path,
        TOGGLE_CONFIG.replace("DICT", &path_str(&dict)),
    )
    .unwrap();
    let config = Config::load(&config_path).unwrap();
    let mut p = KeymapProcessor::new(&config, config_path, 0);
    p.wait_for_steno_dictionaries();
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];

    // Right Ctrl on, "cat", Right Ctrl off
    p.process_key(KeyCode::KC_RCTL, true);
    p.process_key(KeyCode::KC_RCTL, false);
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );
    p.process_key(KeyCode::KC_RCTL, true);
    p.process_key(KeyCode::KC_RCTL, false);
    assert_eq!(p.current_layer_name(), "base");

    // A "q" typed on base, then back into steno: "cat" follows it, with a space between
    p.process_key(KeyCode::KC_Q, true);
    p.process_key(KeyCode::KC_Q, false);
    p.process_key(KeyCode::KC_RCTL, true);
    p.process_key(KeyCode::KC_RCTL, false);
    assert_eq!(p.current_layer_name(), "steno");
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString(" cat".to_string())
    );
}

/// Lapwing's Enter outlines through the real key path: `R-R` (J here) types a newline, and
/// `#R-R` presses Shift+Enter.
#[test]
fn enter_outlines_produce_their_output() {
    let fixture = Fixture::new("enter");
    let dict = fixture.dir.join("main.json");
    std::fs::write(
        &dict,
        r##"{"R-R": "{^~|\n^}", "#R-R": "{#Shift_l(Return)}{^}"}"##,
    )
    .unwrap();
    let config_path = fixture.dir.join("enter.ron");
    std::fs::write(&config_path, CONFIG.replace("DICT", &path_str(&dict))).unwrap();
    let config = Config::load(&config_path).unwrap();
    let mut p = KeymapProcessor::new(&config, config_path, 0);
    p.wait_for_steno_dictionaries();
    enter_steno(&mut p);

    // R-R: F is the left R and J the right R
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_F, KeyCode::KC_J]),
        ProcessResult::TypeString("\n".to_string())
    );
    // #R-R: number key 1 (#), F (R-) and J (-R)
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_1, KeyCode::KC_F, KeyCode::KC_J]),
        ProcessResult::Ops(vec![crate::steno::translate::OutputOp::Keys(vec![
            (KeyCode::KC_LSFT, true),
            (KeyCode::KC_ENT, true),
            (KeyCode::KC_ENT, false),
            (KeyCode::KC_LSFT, false),
        ])])
    );
}

#[test]
fn newline_and_tab_have_keys_to_type() {
    assert_eq!(super::char_to_key('\n').0, Some(evdev::Key::KEY_ENTER));
    assert_eq!(super::char_to_key('\t').0, Some(evdev::Key::KEY_TAB));
}

/// Press and release `keys` one after another, each alone, returning every result. A lookup
/// uses these as letters, so none of them may produce output.
fn type_keys(p: &mut KeymapProcessor, keys: &[KeyCode]) -> Vec<ProcessResult> {
    keys.iter()
        .flat_map(|&key| [p.process_key(key, true), p.process_key(key, false)])
        .collect()
}

#[test]
#[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
fn the_lookup_stroke_turns_the_keys_into_qwerty_input_to_a_query_and_nothing_is_typed() {
    use crate::steno::layout::parse_stroke;

    let fixture = Fixture::new("lookup");
    // KAT opens the lookup through the dictionary, as in Plover
    let mut p = fixture.processor_with(
        CONFIG,
        r#"{"KAT": "{:lookup}", "-T": "the", "KAPB": "can", "KAPBD": "candy", "KAPBL": "candle"}"#,
    );
    let hub = private_hub();
    p.set_overlay_hub(hub);
    enter_steno(&mut p);
    assert_eq!(hub.snapshot().lookup, None);

    // The stroke opens the lookup instead of typing "cat", and doesn't go on the tape
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]),
        ProcessResult::None
    );
    let open = hub.snapshot();
    assert_eq!(open.lookup.as_ref().map(|l| l.query.as_str()), Some(""));
    assert_eq!(open.tape.len(), 1, "the lookup stroke is on the tape");
    assert!(
        open.tape[0].transparent,
        "as a transparent line: it is not part of the text"
    );

    // Typing is QWERTY: these keys are stroke keys on the steno layer, but now they are letters
    // (C-A-N-D-Y), and none of it reaches the application
    let typed = type_keys(
        &mut p,
        &[
            KeyCode::KC_C,
            KeyCode::KC_A,
            KeyCode::KC_N,
            KeyCode::KC_D,
            KeyCode::KC_Y,
        ],
    );
    assert!(typed.iter().all(|r| *r == ProcessResult::None), "{typed:?}");
    let found = hub.snapshot().lookup.unwrap();
    assert_eq!(found.query, "candy");
    assert_eq!(found.rows[0].text, "candy");
    assert_eq!(found.rows[0].outline, "KAPBD");
    // The best stroke is lit on the overlay's keyboard
    assert_eq!(found.hint, parse_stroke("KAPBD").unwrap());
    assert_eq!(
        hub.snapshot().tape.len(),
        1,
        "the keys typed into the lookup are not strokes: only the stroke that opened it is on the tape"
    );

    // Backspace edits the query, and now it also suggests longer words
    type_keys(&mut p, &[KeyCode::KC_BSPC, KeyCode::KC_BSPC]);
    let found = hub.snapshot().lookup.unwrap();
    assert_eq!(found.query, "can");
    let words: Vec<_> = found.rows.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(words, ["can", "candy", "candle"]);

    // Shift capitalizes: lookups are case-sensitive
    p.process_key(KeyCode::KC_LSFT, true);
    type_keys(&mut p, &[KeyCode::KC_X]);
    p.process_key(KeyCode::KC_LSFT, false);
    assert_eq!(hub.snapshot().lookup.unwrap().query, "canX");

    // Esc closes it, and is swallowed even though this layer remaps Esc
    assert_eq!(
        type_keys(&mut p, &[KeyCode::KC_ESC]),
        vec![ProcessResult::None; 2]
    );
    assert_eq!(hub.snapshot().lookup, None);

    // Back to normal steno: the same keys are strokes again, so the stroke reopens it
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    assert!(hub.snapshot().lookup.is_some());
}

/// A keyboard with a remapped letter (Q types C), a Shift on Z, a symbol layer held on X where A
/// types 9, and a lookup stroke (KAT).
const LOOKUP_LAYERS_CONFIG: &str = r#"(
    remaps: {
        KC_TAB: MO("chords"),
        KC_Q: Key(KC_C),
        KC_Z: Key(KC_LSFT),
        KC_X: MO("sym"),
        KC_CAPS: Key(KC_ESC),
    },
    layers: {
        "sym": (kind: Remap, remaps: { KC_A: Key(KC_9) }),
        "chords": (
            kind: Steno((
                dictionaries: ["DICT"],
            )),
            remaps: {},
            disabled_in_game_mode: true,
        ),
    },
    game_mode: (
        remaps: {},
    ),
)"#;

#[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
fn open_lookup_with_layers(
    fixture: &Fixture,
) -> (KeymapProcessor, &'static crate::steno::overlay::OverlayHub) {
    let mut p = fixture.processor_with(LOOKUP_LAYERS_CONFIG, r#"{"KAT": "{:lookup}"}"#);
    let hub = private_hub();
    p.set_overlay_hub(hub);
    enter_steno(&mut p);
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    assert!(hub.snapshot().lookup.is_some());
    (p, hub)
}

fn query(hub: &crate::steno::overlay::OverlayHub) -> String {
    hub.snapshot().lookup.unwrap().query
}

#[test]
fn a_lookup_goes_through_the_remaps_mod_taps_and_layers_below_it() {
    let fixture = Fixture::new("lookup-layers");
    let (mut p, hub) = open_lookup_with_layers(&fixture);

    // A remapped letter types what it is remapped to, and nothing reaches the application
    let typed = type_keys(&mut p, &[KeyCode::KC_Q, KeyCode::KC_A]);
    assert!(typed.iter().all(|r| *r == ProcessResult::None), "{typed:?}");
    assert_eq!(query(hub), "ca");

    // Shift on another key capitalizes and gives symbols, like anywhere else
    p.process_key(KeyCode::KC_Z, true);
    type_keys(&mut p, &[KeyCode::KC_T, KeyCode::KC_1]);
    p.process_key(KeyCode::KC_Z, false);
    type_keys(&mut p, &[KeyCode::KC_T]);
    assert_eq!(query(hub), "caT!t");

    // A layer held on a key changes what the keys under it type
    p.process_key(KeyCode::KC_X, true);
    assert!(
        hub.snapshot().lookup.is_some(),
        "holding a layer keeps the lookup on screen"
    );
    let typed = type_keys(&mut p, &[KeyCode::KC_A]);
    assert!(typed.iter().all(|r| *r == ProcessResult::None), "{typed:?}");
    assert_eq!(p.process_key(KeyCode::KC_X, false), ProcessResult::None);
    assert_eq!(query(hub), "caT!t9");
    // ...and it lets go again
    type_keys(&mut p, &[KeyCode::KC_A]);
    assert_eq!(query(hub), "caT!t9a");

    // A key the base layer turns into Esc closes it
    assert_eq!(
        type_keys(&mut p, &[KeyCode::KC_CAPS]),
        vec![ProcessResult::None; 2]
    );
    assert_eq!(hub.snapshot().lookup, None);
}

#[test]
fn keys_held_through_the_end_of_a_lookup_do_not_leak_their_release() {
    let fixture = Fixture::new("lookup-held");
    let (mut p, hub) = open_lookup_with_layers(&fixture);

    p.process_key(KeyCode::KC_Z, true);
    type_keys(&mut p, &[KeyCode::KC_ESC]);
    assert_eq!(hub.snapshot().lookup, None);
    // The Shift came up after the lookup closed, and the application never saw it go down
    assert_eq!(p.process_key(KeyCode::KC_Z, false), ProcessResult::None);

    // Back to steno, and Shift is not stuck on in the next lookup
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    type_keys(&mut p, &[KeyCode::KC_T]);
    assert_eq!(query(hub), "t");
}

#[test]
#[allow(clippy::literal_string_with_formatting_args)] // a command, not a format
fn leaving_steno_in_the_middle_of_a_lookup_closes_it_and_does_not_keep_eating_keys() {
    let fixture = Fixture::new("lookup-leave");
    let mut p = fixture.processor_with(
        CONFIG,
        r#"{"KAT": "{:lookup}", "-T": "the", "KAPB": "can"}"#,
    );
    let hub = private_hub();
    p.set_overlay_hub(hub);
    enter_steno(&mut p);
    chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P]);
    assert!(hub.snapshot().lookup.is_some());

    // Let go of the layer key: the overlay hides, and with it the lookup
    p.process_key(KeyCode::KC_TAB, false);
    assert_eq!(hub.snapshot().layer, None);
    assert_eq!(hub.snapshot().lookup, None);

    // Back on the base layer a letter is just a letter again
    assert_ne!(
        p.process_key(KeyCode::KC_A, true),
        ProcessResult::None,
        "base layer keys must not be swallowed by a stale lookup"
    );
    p.process_key(KeyCode::KC_A, false);

    // Coming back to steno starts clean: the old lookup is gone
    enter_steno(&mut p);
    assert_eq!(hub.snapshot().lookup, None);
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_S, KeyCode::KC_C]),
        // After the "a" typed on the base layer
        ProcessResult::TypeString(" KA-".to_string()),
        "a stroke, not lookup letters"
    );
}

#[test]
fn a_two_stroke_word_still_combines_after_a_stroke_that_matched_nothing() {
    // From a real tape: a stroke that is in no dictionary, then a two-stroke word (here
    // PER/TPEBGT, "perfect") typed on an empty line, used to come out as "per effect" until
    // you left and rejoined steno. On this layout PER is E N J and TPEBGT is W E N K L P.
    let fixture = Fixture::new("unmatched-then-two-stroke");
    let mut p = fixture.processor_with(
        CONFIG,
        r#"{"PER": "per", "TPEBGT": "effect", "PER/TPEBGT": "perfect"}"#,
    );
    enter_steno(&mut p);

    // A stroke with no entry (just K-): it types its keys
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_S]),
        ProcessResult::TypeString("K-".to_string())
    );
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_E, KeyCode::KC_N, KeyCode::KC_J]),
        ProcessResult::TypeString(" per".to_string())
    );
    let tpebgt = [
        KeyCode::KC_W,
        KeyCode::KC_E,
        KeyCode::KC_N,
        KeyCode::KC_K,
        KeyCode::KC_L,
        KeyCode::KC_P,
    ];
    // The second stroke finishes the word: "fect" goes after "per", not " effect"
    assert_eq!(
        chord(&mut p, &tpebgt),
        ProcessResult::TypeString("fect".to_string())
    );
}

/// A hub of its own, so these tests don't see strokes from other tests through the global one.
fn private_hub() -> &'static crate::steno::overlay::OverlayHub {
    Box::leak(Box::default())
}

/// Press and release one key on a keyboard.
fn touch(p: &mut KeymapProcessor, key: KeyCode) {
    p.process_key(key, true);
    p.process_key(key, false);
}

#[test]
fn the_overlay_follows_whichever_keyboard_was_touched_last() {
    let fixture = Fixture::new("two-keyboards");
    let hub = private_hub();
    // One keyboard is steno all the time, the other is a plain keyboard on the base layer
    let mut steno_board = fixture.steno_processor();
    let mut plain_board = fixture.processor();
    steno_board.set_overlay_hub(hub);
    plain_board.set_overlay_hub(hub);

    // The steno keyboard shows it from the start; the plain one, starting later, doesn't hide it
    assert_eq!(hub.snapshot().layer.as_deref(), Some("chords"));

    // Touching the plain keyboard makes it the current one, and it isn't in steno
    touch(&mut plain_board, KeyCode::KC_A);
    assert_eq!(hub.snapshot().layer, None);

    // Touching the steno keyboard brings it back, and a stroke lands on the tape
    touch(&mut steno_board, KeyCode::KC_S);
    assert_eq!(hub.snapshot().layer.as_deref(), Some("chords"));
    assert_eq!(hub.snapshot().tape.len(), 1);

    // And back and forth, every time
    touch(&mut plain_board, KeyCode::KC_B);
    assert_eq!(hub.snapshot().layer, None);
    touch(&mut steno_board, KeyCode::KC_S);
    assert_eq!(hub.snapshot().layer.as_deref(), Some("chords"));

    // A plain keyboard that switches into steno itself shows it, and leaving hides it again
    plain_board.process_key(KeyCode::KC_TAB, true);
    assert_eq!(hub.snapshot().layer.as_deref(), Some("chords"));
    plain_board.process_key(KeyCode::KC_TAB, false);
    assert_eq!(hub.snapshot().layer, None);
}

#[test]
fn the_overlay_follows_the_layer_the_held_keys_and_each_finished_stroke() {
    use crate::steno::layout::parse_stroke;

    let fixture = Fixture::new("overlay");
    let mut p = fixture.processor();
    let hub = private_hub();
    p.set_overlay_hub(hub);
    assert_eq!(hub.snapshot().layer, None);

    // Switching into steno shows the overlay on that very press
    enter_steno(&mut p);
    assert_eq!(hub.snapshot().layer.as_deref(), Some("chords"));

    // K- A- -T, pressed one key at a time: each key lights up as it goes down
    let (k, a, t) = (KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P);
    p.process_key(k, true);
    assert_eq!(hub.snapshot().held, parse_stroke("K").unwrap());
    p.process_key(a, true);
    p.process_key(t, true);
    let lit = hub.snapshot();
    assert_eq!(lit.chord, parse_stroke("KAT").unwrap());
    assert_eq!(lit.held, lit.chord);

    // Letting go of K keeps it in the stroke (dimmer) but no longer held
    p.process_key(k, false);
    let released = hub.snapshot();
    assert_eq!(released.chord, parse_stroke("KAT").unwrap());
    assert_eq!(released.held, parse_stroke("AT").unwrap());
    assert!(released.tape.is_empty(), "the stroke isn't finished yet");

    // The last release finishes it: on the tape, keys cleared
    p.process_key(a, false);
    p.process_key(t, false);
    let done = hub.snapshot();
    assert_eq!((done.chord, done.held), (0, 0));
    assert_eq!(done.tape.len(), 1);
    assert_eq!(done.tape[0].stroke, parse_stroke("KAT").unwrap());
    assert_eq!(done.tape[0].text, "\"cat\"");
    assert!(!done.tape[0].unmatched);

    // A stroke the dictionary doesn't have is marked, not silently dropped
    chord(&mut p, &[KeyCode::KC_Q]);
    let last = hub.snapshot().tape.back().cloned().unwrap();
    assert!(last.unmatched);

    // Leaving steno hides the overlay
    p.process_key(KeyCode::KC_TAB, false);
    assert_eq!(hub.snapshot().layer, None);
}

#[test]
fn a_key_that_reaches_the_screen_makes_the_next_word_start_fresh() {
    // Delete is not a stroke key: it reaches the application and edits the text at the cursor
    // behind the translator's back. After it, the translator no longer knows what is before
    // the cursor, so the next word is not given a leading space as if it followed "cat".
    let fixture = Fixture::new("edit-key-resets");
    let mut p = fixture.processor();
    enter_steno(&mut p);

    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );
    // Without anything in between, the second word follows the first
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString(" cat".to_string())
    );

    p.process_key(KeyCode::KC_DEL, true);
    p.process_key(KeyCode::KC_DEL, false);
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("cat".to_string())
    );
}

fn key_events(writes: &[Vec<evdev::InputEvent>]) -> Vec<(u16, i32)> {
    writes
        .iter()
        .flatten()
        .filter(|e| e.event_type() == evdev::EventType::KEY)
        .map(|e| (e.code(), e.value()))
        .collect()
}

fn taps(backspaces: usize, text: &str) -> Vec<super::output::Tap> {
    super::retype_taps(backspaces, text)
}

#[test]
fn a_word_goes_out_at_once_with_nothing_to_wait_for() {
    let now = std::time::Instant::now();
    // 12 keystrokes is the most that fits, and still goes out together
    for (backspaces, text) in [(0, "about"), (3, "increase"), (0, "abcdefghijkl")] {
        let parts = super::Pacer::default().schedule_taps(now, &taps(backspaces, text));
        assert_eq!(parts.len(), 1, "{text}");
        assert_eq!(parts[0].0, now, "{text}");
    }
}

/// A word in capitals (`{<}`, a stroke's own notation from `{:outline:next}`) holds shift once
/// for the run, so it costs one keystroke more than the word in small letters, not twice as
/// much: it goes out at once where the small word does.
#[test]
fn a_word_in_capitals_goes_out_at_once_like_one_in_small_letters() {
    let now = std::time::Instant::now();
    for text in [" STREAM", " STRAOEFPL", " PHRO*PBT", "ABCDEFGHIJK"] {
        let taps = taps(0, text);
        let parts = super::Pacer::default().schedule_taps(now, &taps);
        assert_eq!(parts, vec![(now, 0..taps.len())], "{text}");
        assert!(
            super::tap_events(&taps).len() <= super::SAFE_EVENTS,
            "{text}"
        );
    }
    // One press and one release of shift for the whole run
    let shifts = key_events(&[super::tap_events(&taps(0, " STREAM"))])
        .into_iter()
        .filter(|&(code, _)| code == evdev::Key::KEY_LEFTSHIFT.code())
        .count();
    assert_eq!(shifts, 2);
}

#[test]
fn shift_comes_up_before_a_key_that_is_not_shifted() {
    let shift = evdev::Key::KEY_LEFTSHIFT.code();
    let key = |key: evdev::Key| [(key.code(), 1), (key.code(), 0)];
    let mut expected = vec![(shift, 1)];
    expected.extend(key(evdev::Key::KEY_K));
    expected.extend(key(evdev::Key::KEY_8));
    expected.push((shift, 0));
    expected.extend(key(evdev::Key::KEY_SLASH));
    expected.extend(key(evdev::Key::KEY_MINUS));
    expected.push((shift, 1));
    expected.extend(key(evdev::Key::KEY_S));
    expected.push((shift, 0));
    assert_eq!(
        key_events(&[super::tap_events(&taps(0, "K*/-S"))]),
        expected
    );
}

#[test]
fn a_long_word_waits_only_as_long_as_it_must() {
    let now = std::time::Instant::now();
    let word = "supercalifragilisticexpialidocious";
    let parts = super::Pacer::default().schedule_taps(now, &taps(0, word));
    // 12 letters now, 12 once those have been read, then the last 10
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0].0, now);
    assert_eq!(parts[2].0 - now, super::UNREAD_WINDOW * 2);
    assert_eq!(
        parts.iter().map(|(_, r)| r.len()).sum::<usize>(),
        word.len()
    );
}

#[test]
fn nothing_in_flight_ever_goes_over_the_budget() {
    let now = std::time::Instant::now();
    let mut pacer = super::Pacer::default();
    // Words arriving 1 ms apart, long and short, some with shifted letters and backspaces
    let mut all = Vec::new();
    for (i, text) in [
        "Hello World",
        "supercalifragilisticexpialidocious",
        "ab",
        "XYZXYZXYZ",
        "STKPWHRAO*EUFRPBLGTSDZ/KAT",
    ]
    .iter()
    .cycle()
    .take(50)
    .enumerate()
    {
        let taps = taps(i % 7, text);
        let at = now + std::time::Duration::from_millis(i as u64);
        for (time, range) in pacer.schedule_taps(at, &taps) {
            // What is really sent, shift and all
            all.push((time, super::tap_events(&taps[range]).len()));
        }
    }
    for &(time, _) in &all {
        let in_window: usize = all
            .iter()
            .filter(|&&(t, _)| t <= time && time < t + super::UNREAD_WINDOW)
            .map(|&(_, events)| events)
            .sum();
        assert!(
            in_window <= super::SAFE_EVENTS,
            "{in_window} events in one window"
        );
    }
}

#[test]
fn a_second_word_straight_after_waits_for_the_first_to_be_read() {
    let now = std::time::Instant::now();
    let mut pacer = super::Pacer::default();
    pacer.schedule_taps(now, &taps(0, "abcdefghijkl"));
    let later = now + std::time::Duration::from_millis(1);
    let parts = pacer.schedule_taps(later, &taps(0, "next"));
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].0, now + super::UNREAD_WINDOW);
}

#[test]
fn after_a_quiet_moment_a_full_burst_goes_out_at_once_again() {
    let now = std::time::Instant::now();
    let mut pacer = super::Pacer::default();
    pacer.schedule_taps(now, &taps(0, "abcdefghijkl"));
    let later = now + super::UNREAD_WINDOW;
    let parts = pacer.schedule_taps(later, &taps(0, "abcdefghijkl"));
    assert_eq!(parts, vec![(later, 0..12)]);
}

/// The key presses and releases without shift's own.
fn unshifted(events: Vec<(u16, i32)>) -> Vec<(u16, i32)> {
    let shift = evdev::Key::KEY_LEFTSHIFT.code();
    events
        .into_iter()
        .filter(|&(code, _)| code != shift)
        .collect()
}

#[test]
fn pacing_never_changes_the_keys_or_their_order() {
    let taps = taps(30, "Hello, WORLD AND MORE CAPITALS");
    let parts = super::Pacer::default().schedule_taps(std::time::Instant::now(), &taps);
    assert!(parts.len() > 1);
    let paced: Vec<Vec<evdev::InputEvent>> = parts
        .iter()
        .map(|(_, range)| super::tap_events(&taps[range.clone()]))
        .collect();
    assert_eq!(
        unshifted(key_events(&paced)),
        unshifted(key_events(&[super::tap_events(&taps)]))
    );
}

#[test]
fn shift_is_never_held_across_two_parts() {
    let taps = taps(5, "ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    let parts = super::Pacer::default().schedule_taps(std::time::Instant::now(), &taps);
    assert!(parts.len() > 1);
    let shift = evdev::Key::KEY_LEFTSHIFT.code();
    for (_, range) in parts {
        let events = key_events(&[super::tap_events(&taps[range.clone()])]);
        // Every letter of the part is typed with shift down, and the part ends with it up
        let mut held = false;
        for &(code, value) in &events {
            if code == shift {
                held = value == 1;
            } else if code != evdev::Key::KEY_BACKSPACE.code() {
                assert!(held, "{range:?}");
            }
        }
        assert!(!held, "{range:?}");
        assert!(events.len() * 2 <= super::SAFE_EVENTS, "{range:?}");
    }
}

/// A steno layer that lists no dictionaries, so it reads the `steno` folder in the config
/// directory.
fn config_without_dictionaries() -> String {
    CONFIG.replace("dictionaries: [\"DICT\"],", "")
}

#[test]
fn a_steno_layer_makes_a_steno_folder_to_drop_dictionaries_in() {
    let fixture = Fixture::new("steno-folder");
    assert!(!fixture.dir.join("steno").exists());
    let _p = fixture.processor_from(&config_without_dictionaries());
    assert!(fixture.dir.join("steno").is_dir());
}

#[test]
fn with_no_dictionary_strokes_type_as_they_are_and_one_dropped_in_takes_over_while_running() {
    let fixture = Fixture::new("drop-in");
    // A folder that already exists gets no starter entries, which would translate KAT
    std::fs::create_dir_all(fixture.dir.join("steno")).unwrap();
    let mut p = fixture.processor_from(&config_without_dictionaries());
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];

    // Nothing installed: the stroke types its keys
    assert_eq!(
        chord(&mut p, &cat),
        ProcessResult::TypeString("KA-T".to_string())
    );

    // A dictionary dropped into the folder is used without restarting anything or leaving
    // the layer
    std::fs::write(fixture.dir.join("steno/mine.json"), r#"{"KAT": "cat"}"#).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        p.check_steno_timeouts();
        if chord(&mut p, &cat) == ProcessResult::TypeString(" cat".to_string()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the dictionary was never picked up"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(p.current_layer_name(), "chords", "still in steno");

    // Edited live: the same stroke now types something else
    std::fs::write(fixture.dir.join("steno/mine.json"), r#"{"KAT": "kitten"}"#).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        p.check_steno_timeouts();
        if chord(&mut p, &cat) == ProcessResult::TypeString(" kitten".to_string()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the edit was never picked up"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(p.current_layer_name(), "chords", "still in steno");
}

#[test]
fn the_overlay_greys_what_an_undo_took_back_but_not_past_typing_by_hand() {
    let fixture = Fixture::new("overlay-gone");
    let mut p = fixture.processor_with(CONFIG, r#"{"KAT": "cat", "-T": "the"}"#);
    let hub = private_hub();
    p.set_overlay_hub(hub);
    enter_steno(&mut p);
    let (k, a, t, star) = (KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P, KeyCode::KC_T);
    chord(&mut p, &[t]);
    chord(&mut p, &[k, a, t]);
    // `*` takes back " cat": that line's text is all gone, "the" is untouched
    chord(&mut p, &[star]);
    let tape = hub.snapshot().tape;
    let gone: Vec<Vec<[u32; 2]>> = tape.iter().map(|entry| entry.gone.clone()).collect();
    assert_eq!(tape[2].text, "-4 \"\"");
    assert_eq!(gone, [vec![], vec![[0, 4]], vec![]]);

    // Typed by hand on the plain layer: the overlay's tape can't follow that, so the next undo
    // (the "x", here) greys nothing of "the"
    p.process_key(KeyCode::KC_TAB, false);
    touch(&mut p, KeyCode::KC_X);
    enter_steno(&mut p);
    chord(&mut p, &[star]);
    let tape = hub.snapshot().tape;
    assert!(tape[0].gone.is_empty(), "{tape:?}");
}

/// The steno layer is held with Tab, and F1 leaves it for the base layer.
const LEAVE_CONFIG: &str = r#"(
    remaps: {
        KC_TAB: MO("chords"),
    },
    layers: {
        "chords": (
            kind: Steno((
                dictionaries: ["DICT"],
                SETTING
            )),
            remaps: {
                KC_F1: TO("base"),
            },
            disabled_in_game_mode: true,
        ),
    },
    game_mode: (
        remaps: {},
    ),
)"#;

const CAT: [KeyCode; 3] = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];

fn leave_processor(fixture: &Fixture, setting: &str, dictionary: &str) -> KeymapProcessor {
    let mut p = fixture.processor_with(&LEAVE_CONFIG.replace("SETTING", setting), dictionary);
    enter_steno(&mut p);
    p
}

fn press_all(p: &mut KeymapProcessor, keys: &[KeyCode]) {
    for key in keys {
        assert_eq!(p.process_key(*key, true), ProcessResult::None);
    }
}

fn release_all(p: &mut KeymapProcessor, keys: &[KeyCode]) -> Vec<ProcessResult> {
    keys.iter().map(|key| p.process_key(*key, false)).collect()
}

const DICT: &str = r#"{"KAT": "cat", "-PB": "and"}"#;

#[test]
fn leaving_steno_mid_stroke_discards_the_chord_by_default() {
    let fixture = Fixture::new("leave-discard");
    let mut p = leave_processor(&fixture, "", DICT);
    press_all(&mut p, &CAT);
    p.process_key(KeyCode::KC_F1, true);
    assert_eq!(p.current_layer_name(), "base");
    p.process_key(KeyCode::KC_F1, false);
    assert_eq!(
        release_all(&mut p, &CAT),
        vec![ProcessResult::None; 3],
        "nothing typed, and the releases do nothing in base"
    );
    // A key pressed after the switch works in the base layer
    assert_eq!(
        p.process_key(KeyCode::KC_A, true),
        ProcessResult::EmitKey(KeyCode::KC_A, true)
    );
    assert_eq!(
        p.process_key(KeyCode::KC_A, false),
        ProcessResult::EmitKey(KeyCode::KC_A, false)
    );
    // Nothing was left half-held: a key pressed again afterwards is an ordinary key
    assert_eq!(
        p.process_key(KeyCode::KC_S, true),
        ProcessResult::EmitKey(KeyCode::KC_S, true)
    );
}

#[test]
fn leaving_steno_mid_stroke_sends_the_stroke_with_send() {
    let fixture = Fixture::new("leave-send");
    let mut p = leave_processor(&fixture, "leave_mid_stroke: Send,", DICT);
    press_all(&mut p, &CAT);
    p.process_key(KeyCode::KC_F1, true);
    p.process_key(KeyCode::KC_F1, false);
    let results = release_all(&mut p, &CAT);
    assert_eq!(results[2], ProcessResult::TypeString("cat".to_string()));
}

#[test]
fn a_stroke_finished_before_the_switch_is_unaffected() {
    let fixture = Fixture::new("leave-done");
    let mut p = leave_processor(&fixture, "", DICT);
    assert_eq!(
        chord(&mut p, &CAT),
        ProcessResult::TypeString("cat".to_string())
    );
    p.process_key(KeyCode::KC_F1, true);
    p.process_key(KeyCode::KC_F1, false);
    assert_eq!(p.current_layer_name(), "base");
    // The next stroke on a fresh visit to steno still continues from "cat"
    enter_steno(&mut p);
    assert_eq!(
        chord(&mut p, &CAT),
        ProcessResult::TypeString(" cat".to_string())
    );
}

#[test]
#[allow(clippy::literal_string_with_formatting_args)] // a dictionary meta, not a format string
fn a_stroke_sent_on_its_first_key_up_stays_sent_and_the_held_keys_type_nothing_more() {
    let fixture = Fixture::new("leave-firstup");
    let mut p = leave_processor(&fixture, "", r#"{"KAT": "{:firstup}cat"}"#);
    press_all(&mut p, &CAT);
    // S comes up first: the stroke goes now, C and P stay down
    assert_eq!(
        p.process_key(KeyCode::KC_S, false),
        ProcessResult::TypeString("cat".to_string())
    );
    p.process_key(KeyCode::KC_F1, true);
    p.process_key(KeyCode::KC_F1, false);
    assert_eq!(release_all(&mut p, &CAT[1..]), vec![ProcessResult::None; 2]);
}

#[test]
fn releasing_a_momentary_steno_layer_mid_stroke_discards_the_chord() {
    let fixture = Fixture::new("leave-momentary");
    let mut p = leave_processor(&fixture, "", DICT);
    press_all(&mut p, &CAT);
    p.process_key(KeyCode::KC_TAB, false);
    assert_eq!(p.current_layer_name(), "base");
    assert_eq!(release_all(&mut p, &CAT), vec![ProcessResult::None; 3]);
}

#[test]
fn releasing_a_momentary_steno_layer_mid_stroke_sends_with_send() {
    let fixture = Fixture::new("leave-momentary-send");
    let mut p = leave_processor(&fixture, "leave_mid_stroke: Send,", DICT);
    press_all(&mut p, &CAT);
    p.process_key(KeyCode::KC_TAB, false);
    let results = release_all(&mut p, &CAT);
    assert_eq!(results[2], ProcessResult::TypeString("cat".to_string()));
}

#[test]
fn game_mode_taking_over_mid_stroke_discards_the_chord() {
    let fixture = Fixture::new("leave-game");
    let mut p = leave_processor(&fixture, "", DICT);
    press_all(&mut p, &CAT);
    p.set_game_mode(true);
    assert_eq!(release_all(&mut p, &CAT), vec![ProcessResult::None; 3]);
}

#[test]
fn a_discarded_chord_leaves_no_double_tap_or_repeat_behind() {
    let fixture = Fixture::new("leave-repeat");
    let mut p = leave_processor(&fixture, "", DICT);
    assert_eq!(
        chord(&mut p, &CAT),
        ProcessResult::TypeString("cat".to_string())
    );
    // Pressed again soon after: a double tap in the making, then the layer is left
    press_all(&mut p, &CAT);
    p.process_key(KeyCode::KC_F1, true);
    p.process_key(KeyCode::KC_F1, false);
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert_eq!(p.check_steno_timeouts(), ProcessResult::None);
    assert_eq!(p.next_deadline(), None);
}

/// The test config without the layer's own Escape remap, so Escape is the layer's own key.
fn config_without_escape_remap() -> String {
    CONFIG.replace(
        "            remaps: {\n                KC_ESC: Key(KC_ESC),\n            },\n",
        "",
    )
}

#[test]
fn escape_on_a_steno_layer_lets_go_of_what_is_armed_and_types_nothing() {
    let fixture = Fixture::new("escape-normal");
    // A prefix joins the next word on; `and` is `-PB`
    let mut p = fixture.processor_with(
        &config_without_escape_remap(),
        r#"{"KAT": "{cat^}", "-PB": "and"}"#,
    );
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    let and = [KeyCode::KC_I, KeyCode::KC_K];
    assert_eq!(chord(&mut p, &cat), ProcessResult::TypeString("cat".into()));
    // Escape types nothing and does not leak to the application
    assert_eq!(p.process_key(KeyCode::KC_ESC, true), ProcessResult::None);
    assert_eq!(p.process_key(KeyCode::KC_ESC, false), ProcessResult::None);
    // The join is let go: `and` stands as a word of its own, not `catand`
    assert_eq!(
        chord(&mut p, &and),
        ProcessResult::TypeString(" and".into())
    );
}

#[test]
fn a_layer_that_remaps_escape_keeps_its_own_escape() {
    let fixture = Fixture::new("escape-remapped");
    let mut p = fixture.processor_with(CONFIG, r#"{"KAT": "{cat^}", "-PB": "and"}"#);
    enter_steno(&mut p);
    let cat = [KeyCode::KC_S, KeyCode::KC_C, KeyCode::KC_P];
    assert_eq!(chord(&mut p, &cat), ProcessResult::TypeString("cat".into()));
    // The remap sends Escape on, and the join is still armed
    assert_ne!(p.process_key(KeyCode::KC_ESC, true), ProcessResult::None);
    p.process_key(KeyCode::KC_ESC, false);
    assert_eq!(
        chord(&mut p, &[KeyCode::KC_I, KeyCode::KC_K]),
        ProcessResult::TypeString("and".into())
    );
}

/// What the application shows after `result`.
fn show(screen: &mut String, result: ProcessResult) {
    match result {
        ProcessResult::None => {}
        ProcessResult::TypeString(text) => screen.push_str(&text),
        ProcessResult::Retype { backspaces, text } => {
            for _ in 0..backspaces {
                screen.pop();
            }
            screen.push_str(&text);
        }
        other => panic!("{other:?}"),
    }
}

/// The same strokes and Escapes, to the letter, as the lykboard's
/// `the_esc_key_in_steno_is_keymuxs_escape` (`firmware/brain-core/tests/keyboard.rs`): the
/// board's Esc key types what keymux's Escape does.
#[test]
#[allow(clippy::literal_string_with_formatting_args)]
fn escape_on_a_steno_layer_is_the_boards_escape() {
    use KeyCode::*;
    let fixture = Fixture::new("escape-board");
    let mut p = fixture.processor_with(
        &config_without_escape_remap(),
        r#"{"KAT": "{cat^}", "-PB": "and", "-S": "{-|}", "-T": "{:transparent}{:outline:raw}",
        "-Z": "{:transparent}{:surround:each:`}", "*": "=undo"}"#,
    );
    enter_steno(&mut p);
    let mut screen = String::new();
    let and = [KC_I, KC_K];
    let strike = |p: &mut KeymapProcessor, screen: &mut String, keys: &[KeyCode]| {
        show(screen, chord(p, keys));
    };
    let escape = |p: &mut KeymapProcessor| {
        assert_eq!(p.process_key(KC_ESC, true), ProcessResult::None);
        assert_eq!(p.process_key(KC_ESC, false), ProcessResult::None);
    };
    strike(&mut p, &mut screen, &and);
    strike(&mut p, &mut screen, &[KC_SCLN]);
    escape(&mut p);
    strike(&mut p, &mut screen, &and);
    assert_eq!(screen, "and and");
    strike(&mut p, &mut screen, &[KC_S, KC_C, KC_P]);
    escape(&mut p);
    strike(&mut p, &mut screen, &and);
    assert_eq!(screen, "and and cat and");
    strike(&mut p, &mut screen, &[KC_P]);
    strike(&mut p, &mut screen, &and);
    escape(&mut p);
    strike(&mut p, &mut screen, &and);
    assert_eq!(screen, "and and cat and -PB and");
    strike(&mut p, &mut screen, &[KC_QUOT]);
    strike(&mut p, &mut screen, &and);
    escape(&mut p);
    strike(&mut p, &mut screen, &and);
    assert_eq!(screen, "and and cat and -PB and `and` and");
    for key in and {
        assert_eq!(p.process_key(key, true), ProcessResult::None);
    }
    escape(&mut p);
    for key in and {
        show(&mut screen, p.process_key(key, false));
    }
    assert_eq!(screen, "and and cat and -PB and `and` and");
    strike(&mut p, &mut screen, &[KC_T]);
    assert_eq!(screen, "and and cat and -PB and `and`");
}
