//! The `lykboard: ( ... )` block of `config.ron`: the board's settings.
//!
//! The block is in the board's own settings-file format (`format_version: 1`,
//! `lykboard-calib config dump`'s output), kept with the rest of the owner's keymux config.
//!
//! keymux never parses the block into its own types: it is the board's dialect (keys are board
//! positions, `R3C4`), checked and applied by the board's tool. keymux cuts it out of the config
//! text before reading the rest ([`split_config`]), checks its outline, and before applying it
//! makes the text the board gets ([`LykboardBlock::board_text`]):
//!
//! 1. `keymux: ( ... )`, keymux's own options for the sync ([`SyncOptions`]), is taken out.
//! 2. `calibration` is taken out: only the board's calibration writes it.
//! 3. **Shared fields**: in every slot of `slots`, a timing field or `mt_config` field the
//!    block does not write is filled in from keymux's own settings (`tapping_term_ms`,
//!    `double_tap_window_ms`, `oneshot_timeout_ms`, and `mt_config`'s fields the board has).
//!    **What the block writes wins**; what it leaves out follows keymux, so those are written
//!    once, in keymux's own settings. Remaps are not filled in: the board's keys are positions
//!    and keymux's are key codes, so the block's `remaps` say what each position does
//!    (`keymux validate` warns where the typing slot's base layer types a plain key keymux has
//!    a home-row mod on).

use super::ronscan::{self, Entry};
use crate::config::{Config, KeyAction};
use crate::keycode::KeyCode;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// keymux's own options for the sync, the block's `keymux: ( ... )` field. Never sent to the
/// board.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SyncOptions {
    /// Keep the board's settings in step with this block (default true)
    pub settings: bool,
    /// Keep the board's steno dictionary in step with keymux's steno folder (default true)
    pub dictionary: bool,
    /// Fill the shared fields a slot leaves out from keymux's settings (default true)
    pub fill_from_keymux: bool,
    /// The folder holding the board's host tools, `lykboard-calib` and `steno-dict-pack`, when
    /// they are not installed (`~/` is the user's home). Default: the usual places.
    pub tools: Option<String>,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            settings: true,
            dictionary: true,
            fill_from_keymux: true,
            tools: None,
        }
    }
}

/// The block as the config writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LykboardBlock {
    /// The value of the `lykboard` field: `( ... )`
    pub text: String,
    /// Its first line in `config.ron`
    pub line: usize,
    pub options: SyncOptions,
}

/// The slots the board has.
pub const SLOTS: [&str; 4] = ["gaming", "typing", "steno", "raw"];
/// The block's top-level fields.
const FIELDS: [&str; 5] = ["format_version", "slots", "leds", "calibration", "keymux"];

/// The config text without its `lykboard` field, and the block. A text without one is returned
/// as it is.
pub fn split_config(text: &str) -> Result<(String, Option<LykboardBlock>), String> {
    let Ok(open) = ronscan::root(text) else {
        // Not keymux's problem here: the config reader says what is wrong with it
        return Ok((text.to_string(), None));
    };
    let Ok(fields) = ronscan::entries(text, open) else {
        return Ok((text.to_string(), None));
    };
    let Some(entry) = ronscan::find(text, &fields, "lykboard") else {
        return Ok((text.to_string(), None));
    };
    let line = ronscan::line_of(text, entry.value.start);
    let block = LykboardBlock::parse(entry.value.of(text), line)?;
    Ok((ronscan::without(text, entry), Some(block)))
}

/// Where in the block, as a config line number.
fn at_line(block_line: usize, block: &str, offset: usize) -> usize {
    block_line + ronscan::line_of(block, offset) - 1
}

fn fields_of(text: &str, entry: &Entry, line: usize, what: &str) -> Result<Vec<Entry>, String> {
    if !matches!(text.as_bytes().get(entry.value.start), Some(b'(' | b'{')) {
        return Err(format!(
            "line {}: lykboard {what} must be a `( ... )` or `{{ ... }}`",
            at_line(line, text, entry.value.start)
        ));
    }
    ronscan::entries(text, entry.value.start)
        .map_err(|e| format!("lykboard {what}: {e} of the block"))
}

impl LykboardBlock {
    /// Check the block's outline and read its `keymux` options. `line` is its first line in
    /// the config.
    pub fn parse(text: &str, line: usize) -> Result<Self, String> {
        let here = |offset: usize| at_line(line, text, offset);
        if !text.starts_with('(') {
            return Err(format!("line {line}: lykboard must be a `( ... )` block"));
        }
        let fields =
            ronscan::entries(text, 0).map_err(|e| format!("lykboard: {e} of the block"))?;
        for field in &fields {
            let name = field.key.of(text);
            if !FIELDS.contains(&name) {
                return Err(format!(
                    "line {}: lykboard has no field `{name}` (it has {})",
                    here(field.key.start),
                    FIELDS.join(", ")
                ));
            }
        }
        match ronscan::find(text, &fields, "format_version") {
            Some(v) if v.value.of(text) == "1" => {}
            Some(v) => {
                return Err(format!(
                    "line {}: lykboard format_version {} is not one keymux knows (1)",
                    here(v.value.start),
                    v.value.of(text)
                ))
            }
            None => return Err(format!("line {line}: lykboard needs `format_version: 1`")),
        }
        if let Some(slots) = ronscan::find(text, &fields, "slots") {
            for slot in fields_of(text, slots, line, "slots")? {
                let name = slot.key.of(text).trim_matches('"');
                if !SLOTS.contains(&name) {
                    return Err(format!(
                        "line {}: lykboard slot \"{name}\" is not one of the board's ({})",
                        here(slot.key.start),
                        SLOTS.join(", ")
                    ));
                }
                fields_of(text, &slot, line, &format!("slot \"{name}\""))?;
            }
        }
        let options = match ronscan::find(text, &fields, "keymux") {
            Some(entry) => ron::Options::default()
                .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME)
                .from_str(entry.value.of(text))
                .map_err(|e| {
                    format!(
                        "line {}: lykboard keymux options: {e}",
                        here(entry.value.start)
                    )
                })?,
            None => SyncOptions::default(),
        };
        Ok(Self {
            text: text.to_string(),
            line,
            options,
        })
    }

    /// The text the board's tool applies: the block without `keymux` and `calibration`, the
    /// shared fields each slot leaves out filled in from `config` (unless
    /// `fill_from_keymux: false`).
    pub fn board_text(&self, config: &Config) -> Result<String, String> {
        let mut text = self.text.clone();
        for name in ["keymux", "calibration"] {
            let fields = ronscan::entries(&text, 0)?;
            if let Some(entry) = ronscan::find(&text, &fields, name) {
                text = ronscan::without(&text, entry);
            }
        }
        if !self.options.fill_from_keymux {
            return Ok(text);
        }
        let shared = shared_fields(config);
        let mut inserts: Vec<(usize, String)> = Vec::new();
        let fields = ronscan::entries(&text, 0)?;
        if let Some(slots) = ronscan::find(&text, &fields, "slots") {
            for slot in ronscan::entries(&text, slots.value.start)? {
                let slot_fields = ronscan::entries(&text, slot.value.start)?;
                let indent = indent_inside(&text, slot.value.start, &slot_fields);
                let mut missing = String::new();
                for (name, value) in &shared.top {
                    if ronscan::find(&text, &slot_fields, name).is_none() {
                        missing.push_str(&format!("\n{indent}{name}: {value}, // from keymux"));
                    }
                }
                match ronscan::find(&text, &slot_fields, "mt_config") {
                    Some(mt) if text.as_bytes()[mt.value.start] == b'(' => {
                        let mt_fields = ronscan::entries(&text, mt.value.start)?;
                        let mt_indent = indent_inside(&text, mt.value.start, &mt_fields);
                        let mut mt_missing = String::new();
                        for (names, value) in &shared.mt {
                            if !names
                                .iter()
                                .any(|n| ronscan::find(&text, &mt_fields, n).is_some())
                            {
                                mt_missing.push_str(&format!(
                                    "\n{mt_indent}{}: {value}, // from keymux",
                                    names[0]
                                ));
                            }
                        }
                        if !mt_missing.is_empty() {
                            inserts.push((mt.value.start + 1, mt_missing));
                        }
                    }
                    Some(_) => {}
                    None => {
                        missing.push_str(&format!("\n{indent}mt_config: ( // from keymux"));
                        for (names, value) in &shared.mt {
                            missing.push_str(&format!("\n{indent}    {}: {value},", names[0]));
                        }
                        missing.push_str(&format!("\n{indent}),"));
                    }
                }
                if !missing.is_empty() {
                    inserts.push((slot.value.start + 1, missing));
                }
            }
        }
        inserts.sort_by_key(|insert| std::cmp::Reverse(insert.0));
        for (at, insert) in inserts {
            text.insert_str(at, &insert);
        }
        Ok(text)
    }

    /// Warnings `keymux validate` gives: the typing slot's base layer types a plain key where
    /// keymux's own remaps put a home-row mod on it.
    #[must_use]
    pub fn warnings(&self, config: &Config) -> Vec<String> {
        let text = &self.text;
        let mut out = Vec::new();
        let Ok(fields) = ronscan::entries(text, 0) else {
            return out;
        };
        let Some(slots) = ronscan::find(text, &fields, "slots") else {
            return out;
        };
        let Ok(slots) = ronscan::entries(text, slots.value.start) else {
            return out;
        };
        let Some(typing) = slots.iter().find(|s| s.key.of(text) == "\"typing\"") else {
            return out;
        };
        let Ok(typing_fields) = ronscan::entries(text, typing.value.start) else {
            return out;
        };
        let Some(remaps) = ronscan::find(text, &typing_fields, "remaps") else {
            return out;
        };
        let Ok(remaps) = ronscan::entries(text, remaps.value.start) else {
            return out;
        };
        let mut mods: Vec<(KeyCode, String)> = config
            .remaps
            .iter()
            .filter_map(|(key, action)| match action {
                KeyAction::MT(tap, hold) if **tap == KeyAction::Key(*key) => {
                    Some((*key, format!("MT({key:?}, {hold:?})")))
                }
                _ => None,
            })
            .collect();
        mods.sort_by_key(|(key, _)| format!("{key:?}"));
        for (key, action) in mods {
            let name = format!("{key:?}");
            for position in remaps.iter().filter(|r| r.value.of(text) == name) {
                out.push(format!(
                    "line {}: lykboard typing slot: {} types plain {name}, but keymux's remaps make \
                     {name} a home-row mod ({action}); write it in the block for the board to do the same",
                    at_line(self.line, text, position.key.start),
                    position.key.of(text),
                ));
            }
        }
        out
    }
}

/// The indentation of the first entry inside the group at `open`, or the group's own line's
/// plus four.
fn indent_inside(text: &str, open: usize, entries: &[Entry]) -> String {
    let line_indent = |offset: usize| {
        let start = text[..offset].rfind('\n').map_or(0, |n| n + 1);
        text[start..offset]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect::<String>()
    };
    if let Some(first) = entries.first() {
        let start = text[..first.key.start].rfind('\n').map_or(0, |n| n + 1);
        if text[start..first.key.start].trim().is_empty() {
            return text[start..first.key.start].to_string();
        }
    }
    format!("{}    ", line_indent(open))
}

/// keymux's values of the fields a slot shares with it.
struct Shared {
    top: Vec<(&'static str, String)>,
    /// Each mt_config field by the names the board reads (the first is written)
    mt: Vec<(&'static [&'static str], String)>,
}

fn shared_fields(config: &Config) -> Shared {
    let mt = &config.mt_config;
    Shared {
        top: vec![
            ("tapping_term_ms", config.tapping_term_ms.to_string()),
            (
                "double_tap_window_ms",
                config.double_tap_window_ms.unwrap_or(250).to_string(),
            ),
            (
                "oneshot_timeout_ms",
                config.oneshot_timeout_ms.unwrap_or(5000).to_string(),
            ),
        ],
        mt: vec![
            (&["permissive_hold"], mt.permissive_hold.to_string()),
            (
                &["enable_roll_detection", "same_hand_roll_detection"],
                mt.same_hand_roll_detection.to_string(),
            ),
            (
                &["enable_chord_detection", "opposite_hand_chord_detection"],
                mt.opposite_hand_chord_detection.to_string(),
            ),
            (
                &["enable_multi_mod_detection", "multi_mod_detection"],
                mt.multi_mod_detection.to_string(),
            ),
            (&["multi_mod_threshold"], mt.multi_mod_threshold.to_string()),
            (
                &["enable_cross_hand_unwrap", "cross_hand_unwrap"],
                mt.cross_hand_unwrap.to_string(),
            ),
            (
                &["enable_double_tap_hold", "double_tap_then_hold"],
                mt.double_tap_then_hold.to_string(),
            ),
            (
                &["double_tap_window_ms"],
                mt.double_tap_window_ms.to_string(),
            ),
            (
                &["enable_adaptive_timing", "adaptive_timing"],
                mt.adaptive_timing.to_string(),
            ),
            (
                &["enable_predictive_scoring", "predictive_scoring"],
                mt.predictive_scoring.to_string(),
            ),
            (
                &["roll_threshold_ms", "roll_detection_window_ms"],
                mt.roll_detection_window_ms.to_string(),
            ),
            (
                &["chord_threshold_ms", "chord_detection_window_ms"],
                mt.chord_detection_window_ms.to_string(),
            ),
            (
                &["target_margin_ms", "adaptive_target_margin_ms"],
                mt.adaptive_target_margin_ms.to_string(),
            ),
            (
                &["hold_do_nothing_emits_tap"],
                mt.hold_do_nothing_emits_tap.to_string(),
            ),
        ],
    }
}

/// The hash keymux keeps of what it applied: sha256 of the board text, hex.
#[must_use]
pub fn hash(board_text: &str) -> String {
    let digest = Sha256::digest(board_text.as_bytes());
    digest.iter().fold(String::with_capacity(64), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A block made from the board's own `lykboard-calib config dump`.
///
/// It is ready to paste into `config.ron` as `lykboard: <this>,`: the dump's calibration is taken out, and every shared
/// field whose value is keymux's own is taken out of the slots so it follows keymux from then
/// on (a value that differs stays, and so wins). The dump's comments stay.
pub fn from_dump(dump: &str, config: &Config) -> Result<String, String> {
    let open = ronscan::root(dump)?;
    let mut text = dump[open..].trim_end().to_string();
    let fields = ronscan::entries(&text, 0)?;
    if let Some(entry) = ronscan::find(&text, &fields, "calibration") {
        text = ronscan::without(&text, entry);
    }
    let shared = shared_fields(config);
    loop {
        let mut cut: Option<Entry> = None;
        let fields = ronscan::entries(&text, 0)?;
        if let Some(slots) = ronscan::find(&text, &fields, "slots") {
            'slots: for slot in ronscan::entries(&text, slots.value.start)? {
                let slot_fields = ronscan::entries(&text, slot.value.start)?;
                for (name, value) in &shared.top {
                    if let Some(entry) = ronscan::find(&text, &slot_fields, name) {
                        if entry.value.of(&text) == value {
                            cut = Some(entry.clone());
                            break 'slots;
                        }
                    }
                }
                if let Some(mt) = ronscan::find(&text, &slot_fields, "mt_config") {
                    let mt_fields = ronscan::entries(&text, mt.value.start)?;
                    for (names, value) in &shared.mt {
                        for name in *names {
                            if let Some(entry) = ronscan::find(&text, &mt_fields, name) {
                                if entry.value.of(&text) == value {
                                    cut = Some(entry.clone());
                                    break 'slots;
                                }
                            }
                        }
                    }
                }
            }
        }
        match cut {
            Some(entry) => text = ronscan::without_explained(&text, &entry),
            None => break,
        }
    }
    // An `mt_config` left with nothing in it follows keymux whole
    loop {
        let mut cut: Option<Entry> = None;
        let fields = ronscan::entries(&text, 0)?;
        if let Some(slots) = ronscan::find(&text, &fields, "slots") {
            for slot in ronscan::entries(&text, slots.value.start)? {
                let slot_fields = ronscan::entries(&text, slot.value.start)?;
                if let Some(mt) = ronscan::find(&text, &slot_fields, "mt_config") {
                    if ronscan::entries(&text, mt.value.start)?.is_empty() {
                        cut = Some(mt.clone());
                        break;
                    }
                }
            }
        }
        match cut {
            Some(entry) => text = ronscan::without_explained(&text, &entry),
            None => return Ok(text),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A block in the shape `lykboard-calib config dump` writes, cut down.
    pub const BLOCK: &str = r#"(
        format_version: 1,
        keymux: ( tools: "~/bin" ),
        slots: {
            "typing": (
                // How long to hold before a tap becomes a hold
                tapping_term_ms: 150,
                tap_scans: 8,
                mt_config: (
                    permissive_hold: false,
                    same_hand_roll_detection: true,
                ),
                remaps: { R3C2: KC_A, R3C3: MT(KC_S, KC_LALT), R1C1: Profile("typing") },
                layers: { "fn": ( priority: 2, remaps: { R1C2: KC_MUTE } ) },
            ),
            "steno": (
                stroke: ( enabled: false, plover: Off, reach: { R4C2: 80 } ),
            ),
        },
        leds: ( enabled: true, colors: { "gaming": "ff1800" } ),
        calibration: { R1C1: (rest: 1990, bottom: 3100), R1C2: Disabled },
    )"#;

    pub fn config(extra: &str) -> Config {
        Config::from_text(&format!(
            "(tapping_term_ms: 130, mt_config: (permissive_hold: true, roll_threshold_ms: 120), \
             remaps: {{ KC_A: MT(KC_A, KC_LGUI), KC_S: MT(KC_S, KC_LALT) }}, {extra})"
        ))
        .unwrap()
    }

    #[test]
    fn the_block_is_cut_out_of_the_config_and_its_options_read() {
        let text = format!(
            "(\n    tapping_term_ms: 130,\n    lykboard: {BLOCK},\n    hot_config_reload: true,\n)"
        );
        let (rest, block) = split_config(&text).unwrap();
        let block = block.unwrap();
        assert_eq!(block.line, 3);
        assert_eq!(block.options.tools.as_deref(), Some("~/bin"));
        assert!(block.options.settings && block.options.dictionary);
        assert_eq!(
            rest,
            "(\n    tapping_term_ms: 130,\n    hot_config_reload: true,\n)"
        );
        // A config without the block is left as it is
        let (same, none) = split_config("(a: 1)").unwrap();
        assert_eq!((same.as_str(), none), ("(a: 1)", None));
    }

    #[test]
    fn a_config_with_the_block_loads() {
        let config =
            Config::from_text(&format!("(tapping_term_ms: 140, lykboard: {BLOCK})")).unwrap();
        assert_eq!(config.tapping_term_ms, 140);
        assert!(config.lykboard.is_some());
    }

    #[test]
    fn a_wrong_block_says_what_and_where() {
        let err = |block: &str| split_config(&format!("(\n  lykboard: {block},\n)")).unwrap_err();
        assert!(err("(slots: {})").contains("format_version"));
        assert!(err("(format_version: 2)").contains("format_version 2"));
        let e = err("(format_version: 1,\n slotz: {})");
        assert!(e.starts_with("line 3") && e.contains("slotz"), "{e}");
        assert!(err("(format_version: 1, slots: { \"work\": () })").contains("\"work\""));
        assert!(err("(format_version: 1, keymux: (setting: true))").contains("keymux options"));
        assert!(err("[1]").contains("( ... )"));
    }

    #[test]
    fn shared_fields_a_slot_leaves_out_come_from_keymux_and_written_ones_win() {
        let block = LykboardBlock::parse(BLOCK, 1).unwrap();
        let text = block.board_text(&config("")).unwrap();
        assert!(!text.contains("keymux:") && !text.contains("calibration"));
        // Written in the block: stays
        assert!(text.contains("tapping_term_ms: 150,\n"));
        assert!(text.contains("permissive_hold: false,"));
        assert!(text.contains("same_hand_roll_detection: true,"));
        // The other spelling of a field the slot writes is not added
        let typing = &text[..text.find("\"steno\"").unwrap()];
        assert!(!typing.contains("enable_roll_detection"));
        // Left out: keymux's
        assert!(text.contains("roll_threshold_ms: 120, // from keymux"));
        assert!(text.contains("oneshot_timeout_ms: 5000, // from keymux"));
        // The steno slot had no mt_config: a whole one
        let steno = &text[text.find("\"steno\"").unwrap()..];
        assert!(steno.contains("tapping_term_ms: 130, // from keymux"));
        assert!(steno.contains("mt_config: ( // from keymux"));
        // The result is still the board's format, and its outline checks out
        LykboardBlock::parse(&text, 1).unwrap();
        // Indented as the slot's own fields
        assert!(text.contains("\n                oneshot_timeout_ms: 5000"));
    }

    #[test]
    fn without_filling_only_keymuxs_parts_are_taken_out() {
        let block = LykboardBlock::parse(
            &BLOCK.replace("tools: \"~/bin\"", "fill_from_keymux: false"),
            1,
        )
        .unwrap();
        let text = block.board_text(&config("")).unwrap();
        assert!(!text.contains("from keymux"));
        assert!(!text.contains("calibration"));
    }

    #[test]
    fn the_hash_follows_the_text_the_board_gets() {
        let block = LykboardBlock::parse(BLOCK, 1).unwrap();
        let a = hash(&block.board_text(&config("")).unwrap());
        let b = hash(
            &block
                .board_text(&config("oneshot_timeout_ms: Some(4000)"))
                .unwrap(),
        );
        assert_ne!(a, b);
        assert_eq!(a.len(), 64);
        assert_eq!(a, hash(&block.board_text(&config("")).unwrap()));
    }

    #[test]
    fn a_plain_key_where_keymux_has_a_home_row_mod_is_warned_about() {
        let block = LykboardBlock::parse(BLOCK, 10).unwrap();
        let warnings = block.warnings(&config(""));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("R3C2 types plain KC_A"),
            "{}",
            warnings[0]
        );
        assert!(warnings[0].starts_with("line 22"), "{}", warnings[0]);
    }

    #[test]
    fn a_dump_becomes_a_block_with_keymuxs_values_left_to_keymux() {
        let dump = "// lykboard settings\n\n(\n    format_version: 1,\n    slots: {\n        \"typing\": (\n            tapping_term_ms: 130,\n            oneshot_timeout_ms: 3000,\n            mt_config: (\n                permissive_hold: true,\n                enable_roll_detection: false,\n            ),\n        ),\n    },\n    calibration: { R1C1: Disabled },\n)\n";
        let block = from_dump(dump, &config("")).unwrap();
        assert!(block.starts_with('('));
        assert!(!block.contains("calibration"));
        // keymux's own values: gone, they follow keymux now
        assert!(!block.contains("tapping_term_ms"));
        assert!(!block.contains("permissive_hold"));
        assert!(!block.contains("tapping_term_ms"));
        // Different from keymux's: kept, and win
        assert!(block.contains("oneshot_timeout_ms: 3000"));
        assert!(block.contains("enable_roll_detection: false"));
        LykboardBlock::parse(&block, 1).unwrap();
    }

    #[test]
    fn validate_checks_the_block_and_a_block_change_is_no_keyboard_change() {
        let with = Config::from_text(&format!("(lykboard: {BLOCK})")).unwrap();
        let report = with.validate(None);
        let check = report.checks.iter().find(|c| c.name == "lykboard").unwrap();
        assert!(check.errors.is_empty(), "{:?}", check.errors);
        assert!(
            check.summary.contains("settings sync on"),
            "{}",
            check.summary
        );
        let other =
            Config::from_text(&format!("(lykboard: {})", BLOCK.replace("150", "160"))).unwrap();
        assert!(with.behaves_like(&other));
        assert_ne!(with.lykboard, other.lykboard);
        let none = Config::from_text("()").unwrap().validate(None);
        let check = none.checks.iter().find(|c| c.name == "lykboard").unwrap();
        assert!(check.summary.contains("left as they are"));
    }
}
