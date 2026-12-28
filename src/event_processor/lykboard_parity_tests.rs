//! keymux's layer engine on the event sequences the lykboard's key engine replays (`firmware/keyengine/tests/
//! keymux_parity.rs` in the lykboard repository, from a copy of the golden file this writes). Both must give the
//! same key events step by step: the board's layers are keymux's, not a re-reading of them.
//!
//! The keys are named by keymux keycode. `KC_RALT` is the board's Fn key (`MO("fn")`), `KC_GRV` its top-left key:
//! on the Fn layer it is the game mode key, written `KC_F24` here; a press of `KC_F24` toggles the game mode once
//! (keymux: `set_game_mode`, the base layer switch; the board: typing and gaming, one keyboard with the game mode
//! off or on). Regenerate with `UPDATE_GOLDEN=1 cargo test --lib lykboard_parity` and copy the file to the board.

use super::{KeymapProcessor, ProcessResult};
use crate::config::Config;
use crate::keycode::KeyCode;
use std::fmt::Write as _;
use std::path::PathBuf;

const CONFIG: &str = r#"(
    remaps: {
        KC_RALT: MO("fn"),
        KC_LALT: MO("nav"),
        KC_F9: TG("nohrm"),
        KC_F10: TO("nohrm"),
        KC_GRV: Key(KC_ESC),
        KC_A: Key(KC_A),
        KC_H: Key(KC_H),
        KC_W: Key(KC_W),
    },
    layers: {
        "fn": (kind: Remap, priority: 2, remaps: {
            KC_GRV: Key(KC_F24),
            KC_H: Key(KC_LEFT),
            KC_A: Key(KC_LGUI),
        }),
        "nav": (kind: Remap, priority: 1, remaps: {
            KC_H: Key(KC_HOME),
            KC_A: Key(KC_LCTL),
        }),
        "nohrm": (kind: Remap, priority: 1, remaps: {
            KC_A: Key(KC_Q),
        }),
    },
    game_mode: (remaps: {
        KC_W: Key(KC_UP),
        KC_A: Key(KC_Z),
    }),
)"#;

/// (name, steps): `+KEY` press, `-KEY` release.
pub const SCENARIOS: &[(&str, &[&str])] = &[
    (
        "fn_game_key_release_top_left_first",
        &[
            "+KC_RALT", "+KC_GRV", "-KC_GRV", "+KC_H", "-KC_H", "-KC_RALT", "+KC_A", "-KC_A",
            "+KC_W", "-KC_W",
        ],
    ),
    (
        "fn_game_key_release_fn_first",
        &[
            "+KC_RALT", "+KC_GRV", "-KC_RALT", "-KC_GRV", "+KC_H", "-KC_H", "+KC_W", "-KC_W",
        ],
    ),
    (
        "fn_held_through_two_game_toggles",
        &[
            "+KC_RALT", "+KC_GRV", "-KC_GRV", "+KC_A", "-KC_A", "+KC_GRV", "-KC_GRV", "+KC_H",
            "-KC_H", "-KC_RALT", "+KC_A", "-KC_A",
        ],
    ),
    (
        "a_key_held_through_the_game_toggle_keeps_its_action",
        &[
            "+KC_W", "+KC_A", "+KC_RALT", "+KC_GRV", "-KC_GRV", "-KC_RALT", "-KC_W", "+KC_W",
            "-KC_A", "-KC_W",
        ],
    ),
    (
        "fn_above_nav_by_priority",
        &[
            "+KC_LALT", "+KC_RALT", "+KC_H", "-KC_H", "-KC_RALT", "+KC_H", "-KC_H", "+KC_RALT",
            "-KC_LALT", "+KC_A", "-KC_A", "-KC_RALT", "+KC_A", "-KC_A",
        ],
    ),
    (
        "a_toggled_layer_stays_through_the_game_toggle",
        &[
            "+KC_F9", "-KC_F9", "+KC_A", "-KC_A", "+KC_RALT", "+KC_GRV", "-KC_GRV", "-KC_RALT",
            "+KC_A", "-KC_A", "+KC_F9", "-KC_F9", "+KC_A", "-KC_A", "+KC_RALT", "+KC_GRV",
            "-KC_GRV", "-KC_RALT", "+KC_A", "-KC_A",
        ],
    ),
    (
        "to_leaves_every_layer_a_held_fn_too",
        &[
            "+KC_RALT", "+KC_F10", "-KC_F10", "+KC_H", "-KC_H", "+KC_A", "-KC_A", "-KC_RALT",
            "+KC_A", "-KC_A",
        ],
    ),
    (
        "a_layer_key_let_go_before_its_key_keeps_the_key_s_action",
        &["+KC_RALT", "+KC_H", "-KC_RALT", "-KC_H", "+KC_H", "-KC_H"],
    ),
];

fn key(name: &str) -> KeyCode {
    ron::from_str(name).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn events(result: ProcessResult) -> Vec<(KeyCode, bool)> {
    match result {
        ProcessResult::None => vec![],
        ProcessResult::EmitKey(k, down) => vec![(k, down)],
        ProcessResult::MultipleEvents(v) => v,
        other => panic!("{other:?}"),
    }
}

/// The golden text: per scenario, one line per step with what keymux sent for it.
pub fn trace() -> String {
    let config: Config = ron::from_str(CONFIG).unwrap();
    let mut out = String::new();
    for (name, steps) in SCENARIOS {
        let mut p = KeymapProcessor::new(&config, PathBuf::from("config.ron"), 0);
        let mut game = false;
        writeln!(out, "scenario {name}").unwrap();
        for step in *steps {
            let (down, name) = (step.starts_with('+'), &step[1..]);
            let mut said = Vec::new();
            for (k, d) in events(p.process_key(key(name), down)) {
                if k == KeyCode::KC_F24 {
                    if d {
                        game = !game;
                        p.set_game_mode(game);
                        said.push(format!("game {}", if game { "on" } else { "off" }));
                    }
                } else {
                    said.push(format!("{}{k:?}", if d { '+' } else { '-' }));
                }
            }
            writeln!(out, "{step} => {}", said.join(" ")).unwrap();
        }
    }
    out
}

const GOLDEN: &str = "src/lykboard/golden/layer_parity.txt";

#[test]
fn lykboard_parity_keymux_gives_the_golden_trace() {
    let got = trace();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).expect("the golden file (UPDATE_GOLDEN=1 writes it)");
    assert_eq!(
        got, want,
        "keymux's layers changed: regenerate {GOLDEN} and copy it to the board's tests"
    );
}

#[test]
fn lykboard_parity_one_game_key_press_is_one_game_mode_change() {
    let t = trace();
    let block = t
        .split("scenario ")
        .find(|b| b.starts_with("fn_game_key_release_top_left_first"))
        .unwrap();
    assert_eq!(block.matches("game ").count(), 1, "{block}");
    assert!(
        block.contains("+KC_H => +KC_LEFT"),
        "Fn held through the switch: {block}"
    );
}
