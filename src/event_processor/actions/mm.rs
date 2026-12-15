//! MM (mod-morph): one key, two actions, chosen by whether a listed modifier is down.
//!
//! The release lets go of whichever the press picked, even if the modifier changed in between.

use crate::config::KeyAction;
use crate::event_processor::actions::{EmitResult, HandleContext, HeldAction};
use crate::keycode::KeyCode;

fn modifier_down(mods: &[KeyAction], ctx: &HandleContext<'_>) -> bool {
    mods.iter()
        .filter_map(KeyAction::as_keycode)
        .any(|m| ctx.keys_down.contains(&m) || ctx.osm_processor.is_down(m))
}

pub fn emit_mm(
    action: &KeyAction,
    keycode: KeyCode,
    ctx: &mut HandleContext<'_>,
) -> (EmitResult, Option<HeldAction>) {
    let KeyAction::MM(default, morphed, mods) = action else {
        return (EmitResult::None, None);
    };
    let chosen = if modifier_down(mods, ctx) {
        morphed
    } else {
        default
    };
    let (result, held) = chosen.emit(keycode, ctx);
    let held = held.map(|held| HeldAction::MorphManaged(Box::new(((**chosen).clone(), held))));
    (result, held)
}

pub fn release_mm(
    chosen: (KeyAction, HeldAction),
    keycode: KeyCode,
    ctx: &mut HandleContext<'_>,
) -> EmitResult {
    let (action, held) = chosen;
    action.unemit(held, keycode, ctx)
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::event_processor::{KeymapProcessor, ProcessResult};
    use crate::keycode::KeyCode;
    use std::path::PathBuf;

    fn processor() -> KeymapProcessor {
        let config: Config = ron::from_str(
            r"(
                remaps: {
                    KC_BSLS: MM(Key(KC_A), Key(KC_B), [Key(KC_LSFT), Key(KC_RSFT)]),
                    KC_F1: MM(Key(KC_A), MT(Key(KC_C), Key(KC_LCTL)), [Key(KC_LSFT)]),
                },
            )",
        )
        .unwrap();
        KeymapProcessor::new(&config, PathBuf::from("config.ron"), 0)
    }

    #[test]
    fn no_modifier_sends_the_default() {
        let mut p = processor();
        assert_eq!(
            p.process_key(KeyCode::KC_BSLS, true),
            ProcessResult::EmitKey(KeyCode::KC_A, true)
        );
        assert_eq!(
            p.process_key(KeyCode::KC_BSLS, false),
            ProcessResult::EmitKey(KeyCode::KC_A, false)
        );
    }

    #[test]
    fn a_held_modifier_sends_the_morphed_action_and_keeps_the_modifier() {
        let mut p = processor();
        p.process_key(KeyCode::KC_RSFT, true);
        assert_eq!(
            p.process_key(KeyCode::KC_BSLS, true),
            ProcessResult::EmitKey(KeyCode::KC_B, true)
        );
        // The modifier let go first: the key still releases what it pressed
        p.process_key(KeyCode::KC_RSFT, false);
        assert_eq!(
            p.process_key(KeyCode::KC_BSLS, false),
            ProcessResult::EmitKey(KeyCode::KC_B, false)
        );
    }

    #[test]
    fn a_mod_tap_nests_inside() {
        let mut p = processor();
        p.process_key(KeyCode::KC_LSFT, true);
        assert_eq!(
            p.process_key(KeyCode::KC_F1, true),
            ProcessResult::None,
            "the mod-tap waits to decide"
        );
        assert_eq!(
            p.process_key(KeyCode::KC_F1, false),
            ProcessResult::MultipleEvents(vec![(KeyCode::KC_C, true), (KeyCode::KC_C, false)])
        );
    }
}
