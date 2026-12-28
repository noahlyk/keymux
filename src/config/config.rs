use crate::keycode::KeyCode;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Enable or Disable action for a keyboard entry
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum EnableDisable {
    #[default]
    Enable,
    Disable,
}

/// A single entry in the enabled_keyboards list
/// Can be a bare string (defaults to Enable) or "pattern": Enable/Disable for explicit action
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum EnabledKeyboardEntry {
    /// Explicit enable/disable with syntax: "1234": Enable or "1234": Disable
    Explicit(String, EnableDisable),
    /// Bare string - defaults to Enable
    Bare(String),
}

impl<'de> serde::Deserialize<'de> for EnabledKeyboardEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{self, Visitor};
        use std::fmt;

        struct EntryVisitor;

        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = EnabledKeyboardEntry;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a string, tuple (pattern, action), or map {pattern: action}")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(EnabledKeyboardEntry::Bare(value.to_string()))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let pattern: String = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;

                let action_str: String = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;

                let action = match action_str.as_str() {
                    "enable" | "Enable" | "ENABLE" => EnableDisable::Enable,
                    "disable" | "Disable" | "DISABLE" => EnableDisable::Disable,
                    _ => return Err(de::Error::custom(format!("Unknown action: {}", action_str))),
                };

                Ok(EnabledKeyboardEntry::Explicit(pattern, action))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let pattern: String = map
                    .next_key()?
                    .ok_or_else(|| de::Error::custom("Empty map"))?;

                let action_str: String = map.next_value()?;

                let action = match action_str.as_str() {
                    "enable" | "Enable" | "ENABLE" => EnableDisable::Enable,
                    "disable" | "Disable" | "DISABLE" => EnableDisable::Disable,
                    _ => return Err(de::Error::custom(format!("Unknown action: {}", action_str))),
                };

                Ok(EnabledKeyboardEntry::Explicit(pattern, action))
            }
        }

        deserializer.deserialize_any(EntryVisitor)
    }
}

impl EnabledKeyboardEntry {
    /// Get the pattern (string) part of this entry
    pub fn pattern(&self) -> &str {
        match self {
            Self::Explicit(pattern, _) => pattern,
            Self::Bare(pattern) => pattern,
        }
    }

    /// Get the enable/disable action
    pub const fn action(&self) -> EnableDisable {
        match self {
            Self::Explicit(_, action) => *action,
            Self::Bare(_) => EnableDisable::Enable,
        }
    }
}

impl From<String> for EnabledKeyboardEntry {
    fn from(s: String) -> Self {
        Self::Bare(s)
    }
}

impl From<&str> for EnabledKeyboardEntry {
    fn from(s: &str) -> Self {
        Self::Bare(s.to_string())
    }
}

/// Layer identifier - fully generic string-based layers
/// "base" and "game_mode" are reserved layer names
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Layer(pub String);

impl Layer {
    /// Base layer (always exists)
    pub fn base() -> Self {
        Self("base".to_string())
    }

    /// Check if this is the base layer
    pub fn is_base(&self) -> bool {
        self.0 == "base"
    }

    /// Create a new layer from string
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }
}

// Custom deserializer to allow both TO("nav") and TO(Layer("nav"))
impl<'de> serde::Deserialize<'de> for Layer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct LayerVisitor;

        impl<'de> serde::de::Visitor<'de> for LayerVisitor {
            type Value = Layer;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a layer name string or Layer struct")
            }

            fn visit_str<E>(self, value: &str) -> Result<Layer, E>
            where
                E: serde::de::Error,
            {
                Ok(Layer(value.to_string()))
            }

            fn visit_newtype_struct<D>(self, deserializer: D) -> Result<Layer, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                String::deserialize(deserializer).map(Layer)
            }
        }

        deserializer.deserialize_any(LayerVisitor)
    }
}

/// Key action - what happens when a key is pressed
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyAction {
    /// Direct key mapping
    Key(KeyCode),
    /// QMK-style Mod-Tap: advanced tap/hold with configurable behavior
    /// MT(tap_action, hold_action) - Tap for tap_action, hold for hold_action
    /// Supports: permissive hold, roll detection, chord detection, adaptive timing
    /// Now fully recursive - can nest any actions!
    /// Example: MT(Key(KC_TAB), TO("nav")) - tap for Tab, hold for nav layer
    MT(Box<Self>, Box<Self>),
    /// Exclusive switch, like QMK's TO: turns every other layer off, then turns this one on
    /// and keeps it on. TO("base") leaves every layer and returns to base.
    /// Example: F9: TO("nohrm") leaves steno for nohrm
    TO(Layer),
    /// Momentary layer, like QMK's MO: on while the key is held, off when it is released.
    /// Example: KC_LALT: MO("nav")
    MO(Layer),
    /// Toggle layer (press to activate, press again to deactivate)
    TG(Layer),
    /// Run several actions together, as if each were pressed at once, and release them together.
    /// Example: MULTI([KC_LSFT, KC_A]) holds shift while A is pressed
    MULTI(Vec<Self>),
    /// SOCD (Simultaneous Opposite Cardinal Direction) - fully generic
    /// When this key is pressed, unpress all opposing keys
    /// Format: SOCD(this_action, [opposing_actions...])
    /// Example: SOCD(Key(KC_W), [Key(KC_S)]) or with the preprocessor: SOCD(KC_W, [KC_S])
    SOCD(Box<Self>, Vec<Box<Self>>),
    /// OneShot Modifier - tap once, modifier stays active for next keypress only
    /// Perfect for typing capital letters without holding shift
    /// Format: OSM(modifier_action)
    /// Example: OSM(Key(KC_LSFT)) - tap for one-shot shift
    OSM(Box<Self>),
    /// Double-Tap action (QMK-style tap dance)
    /// Single tap: performs first action, Double tap: performs second action
    /// Format: DT(single_tap_action, double_tap_action)
    /// Example: DT(Key(KC_LALT), TO("nav")) - single tap for alt, double tap for nav layer
    DT(Box<Self>, Box<Self>),
    /// Mod-morph (QMK's mod-morph): one key, two actions, chosen by whether a modifier is down
    /// when the key is pressed. The modifier stays held, so shift + `Key(KC_BSLS)` types `|`.
    /// Either action can be anything, so an MT or another MM nests fine.
    /// Format: MM(default_action, morphed_action, [modifiers])
    /// Example: KC_BSLS: MM(TO("steno"), Key(KC_BSLS), [KC_LSFT, KC_RSFT])
    MM(Box<Self>, Box<Self>, Vec<Self>),
    /// Like MM, but the modifier is let go while the morphed action is down and pressed again
    /// after, if still held: it only picks the action and is not sent with it.
    /// Example: KC_BSLS: MMX(TO("steno"), KC_BSLS, [KC_LCTL, KC_RCTL]) - ctrl gives a plain `\`
    MMX(Box<Self>, Box<Self>, Vec<Self>),
    /// Run arbitrary shell command
    /// Example: CMD("/usr/bin/notify-send 'Hello'")
    CMD(String),
    /// Transparent - fall through to lower layer
    /// Like QMK's underscore key - ignores this position on current layer
    /// and looks it up on the next layer down (or base)
    Transparent,
}

impl KeyAction {
    /// Add the name of every layer this action switches to, including inside nested actions
    pub fn layer_refs(&self, out: &mut Vec<String>) {
        match self {
            Self::TO(layer) | Self::TG(layer) | Self::MO(layer) => {
                out.push(layer.0.clone());
            }
            Self::MT(a, b) | Self::DT(a, b) | Self::MM(a, b, _) | Self::MMX(a, b, _) => {
                a.layer_refs(out);
                b.layer_refs(out);
            }
            Self::SOCD(a, others) => {
                a.layer_refs(out);
                for other in others {
                    other.layer_refs(out);
                }
            }
            Self::OSM(a) => a.layer_refs(out),
            Self::MULTI(children) => {
                for child in children {
                    child.layer_refs(out);
                }
            }
            Self::Key(_) | Self::CMD(_) | Self::Transparent => {}
        }
    }

    /// Check if this action is Transparent
    pub const fn is_transparent(&self) -> bool {
        matches!(self, Self::Transparent)
    }
}

/// Layer configuration
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawLayerConfig")]
pub struct LayerConfig {
    /// What the layer does. Defaults to ordinary remapping.
    #[serde(default)]
    pub kind: LayerKind,
    /// Key remaps. On a steno layer these apply to non-stroke keys only (e.g. an
    /// exit key); unmapped non-stroke keys are swallowed while the layer is active.
    #[serde(default)]
    pub remaps: HashMap<KeyCode, KeyAction>,
    /// Stop capturing strokes while game mode is active. Only affects steno layers.
    #[serde(default)]
    pub disabled_in_game_mode: bool,
    /// Where the layer sits when more than one is on. The layer with the higher priority is
    /// above the lower one, whichever was turned on first; layers with the same priority stack
    /// in the order they were turned on, the newest on top. The base layer is 0 and a layer
    /// that doesn't say is 1, so by default every layer is above base and the newest wins.
    pub priority: u32,
    /// Which of the fields above the config left out. A per-keyboard layer that shares a name
    /// with a global one takes the global value for each of these instead of the default.
    #[serde(skip)]
    pub omitted: LayerOmitted,
}

/// The settings a layer's config did not write. See [`LayerConfig::omitted`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerOmitted {
    pub kind: bool,
    pub disabled_in_game_mode: bool,
    pub priority: bool,
}

/// A struct field's name as written, for the deserializers that note which fields were given.
struct FieldName(String);

impl<'de> Deserialize<'de> for FieldName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Name;
        impl serde::de::Visitor<'_> for Name {
            type Value = FieldName;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a field name")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FieldName(v.to_string()))
            }
        }
        deserializer.deserialize_identifier(Name)
    }
}

/// A layer as written, before the left-out fields get their defaults.
#[derive(Default)]
struct RawLayerConfig {
    kind: Option<LayerKind>,
    remaps: HashMap<KeyCode, KeyAction>,
    disabled_in_game_mode: Option<bool>,
    priority: Option<u32>,
}

impl From<RawLayerConfig> for LayerConfig {
    fn from(raw: RawLayerConfig) -> Self {
        Self {
            omitted: LayerOmitted {
                kind: raw.kind.is_none(),
                disabled_in_game_mode: raw.disabled_in_game_mode.is_none(),
                priority: raw.priority.is_none(),
            },
            kind: raw.kind.unwrap_or_default(),
            remaps: raw.remaps,
            disabled_in_game_mode: raw.disabled_in_game_mode.unwrap_or(false),
            priority: raw.priority.unwrap_or(DEFAULT_LAYER_PRIORITY),
        }
    }
}

impl<'de> Deserialize<'de> for RawLayerConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = RawLayerConfig;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a layer config")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut raw = RawLayerConfig::default();
                while let Some(key) = map.next_key::<FieldName>()? {
                    match key.0.as_str() {
                        "kind" => {
                            raw.kind = Some(map.next_value()?);
                        }
                        "remaps" => raw.remaps = map.next_value()?,
                        "disabled_in_game_mode" => {
                            raw.disabled_in_game_mode = Some(map.next_value()?);
                        }
                        "priority" => {
                            raw.priority = Some(map.next_value()?);
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(raw)
            }
        }
        deserializer.deserialize_struct(
            "LayerConfig",
            &["kind", "remaps", "disabled_in_game_mode", "priority"],
            Fields,
        )
    }
}

/// The priority of a layer that doesn't set one: above the base layer (0).
pub const DEFAULT_LAYER_PRIORITY: u32 = 1;

/// What a layer does with the keys pressed while it's active.
#[allow(clippy::large_enum_variant)] // one config value per layer, built once at load; boxing would ripple through every match
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerKind {
    /// Remap keys; anything unmapped falls through to the layers below.
    #[default]
    Remap,
    /// Capture stroke keys as a steno chord and type dictionary text.
    Steno(StenoConfig),
}

/// Settings for a steno layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StenoConfig {
    /// Built-in layout preset to start from.
    #[serde(default = "default_steno_layout")]
    pub layout: String,
    /// Keys beyond keymux's own standard 23 this theory adds, such as a join key, by the
    /// character each is written as in stroke notation, e.g. `['+']`. Used as the key in
    /// `layout_overrides`, and anywhere else a steno key is named. Empty means none: a stroke
    /// is then only ever built from the standard 23, exactly as keymux's own `Layout::plover`
    /// has it.
    #[serde(default)]
    pub extra_keys: Vec<char>,
    /// Which of the `extra_keys` is a join key, e.g. `['+']`: a stroke with any of them down is
    /// a continuation stroke, looked up only glued onto the strokes before it (`THAS/+EUFG`),
    /// never as a fresh word start. Each must be listed in `extra_keys`. Empty (the default)
    /// declares none; a dictionary plugin's own `joins` export, if it has one, is unioned with
    /// this.
    #[serde(default)]
    pub join_keys: Vec<char>,
    /// Per-key changes to the preset, e.g. `{ "S-": Key(KC_Q) }`: a stroke key's (or an extra
    /// key's) own physical key. An entry written `"SLOT|KC"` instead gives the stroke key one
    /// more physical key besides its own, the same form the preset writes its own (`"S-|Q"`, `"*|G"`):
    /// `{ "+": Key(KC_T), "+|G": Key(KC_G) }` presses `+` from T and from G. The part after `|`
    /// is only a label. A layer's aliases are bound before the preset's, so one beats the
    /// preset's alias on the same key (`"+|G"` takes G from the preset's `"*|G"`); a physical
    /// key two of them (or one and a stroke key's own key) claim is an error, except the same
    /// stroke key twice, which is only redundant. A preset's alias on a key a stroke key
    /// was moved onto just gives way.
    #[serde(default)]
    pub layout_overrides: HashMap<String, KeyAction>,
    /// Steno JSON dictionaries, highest priority first. Each is a file, or a folder whose
    /// `.json` files (at any depth) are all used. `~/` expands to the session user's home;
    /// relative paths resolve against the config directory. Leave it out to use the whole
    /// `steno` folder in the config directory.
    #[serde(default)]
    pub dictionaries: Vec<String>,
    /// How long a stroke waits, in milliseconds, on a plugin's reading of a word that missed
    /// every dictionary. A reading that takes longer never holds up typing: the stroke is typed
    /// without it, and once the reading lands it replaces what the stroke typed, if that is
    /// still the last thing typed. See `docs/plugins/README.md`.
    #[serde(default = "default_plugin_deadline_ms")]
    pub plugin_deadline_ms: u32,
    /// No longer used. Translation is immediate and corrects earlier text when a
    /// longer entry matches. Setting it is a validation warning.
    #[serde(default)]
    pub translation_timeout_ms: Option<u32>,
    /// Put the space after each word instead of before it, as Plover's "After Output" does.
    /// Lapwing is written for spaces after.
    #[serde(default)]
    pub spaces_after: bool,
    /// The first word of a session attaches to the text already there, so it has no space in
    /// front of it. Plover's `start_attached`, which is on here: steno is usually turned on
    /// in the middle of writing.
    #[serde(default = "default_true")]
    pub start_attached: bool,
    /// The first word of a session is capitalized. Plover's `start_capitalized`.
    #[serde(default)]
    pub start_capitalized: bool,
    /// Tap a stroke, then press it again and hold: it repeats. How long after the first tap the
    /// second press must come, in milliseconds.
    #[serde(default = "default_double_tap_window_ms")]
    pub double_tap_window_ms: u32,
    /// How long the second press is held before the repeat starts, in milliseconds.
    #[serde(default = "default_repeat_delay_ms")]
    pub repeat_delay_ms: u32,
    /// Time between repeats, in milliseconds.
    #[serde(default = "default_repeat_rate_ms")]
    pub repeat_rate_ms: u32,
    /// Turn off tap-then-hold repeating.
    #[serde(default)]
    pub disable_repeat: bool,
    /// Turn off sending a stroke on its first key up, for dictionary entries that carry
    /// `{:firstup}`. Those then send on the last key up like any other.
    #[serde(default)]
    pub disable_first_up: bool,
    /// Turn off the stroke classes: entries carrying `{:transparent}` (and `{:lookup}`,
    /// which is transparent without it) become ordinary strokes in the history, and barriers
    /// (cursor keys, `{:barrier}`) no longer end the outline context or stop undo.
    #[serde(default)]
    pub disable_transparent: bool,
    /// Make `*` stop at a barrier (a cursor key or other entry that moved the cursor or edited
    /// earlier text) instead of reaching back past it to the word before, as Plover does: what
    /// is before a barrier is no longer next to the cursor, so taking it back deletes the wrong
    /// text. On by default; set it to false for Plover's behaviour.
    #[serde(default = "default_true")]
    pub undo_stops_at_barrier: bool,
    /// Entering this layer starts a fresh sentence: the first word has no space in front and
    /// nothing before it can be undone. Off by default, so steno carries on from whatever was
    /// typed, here or by hand.
    #[serde(default)]
    pub fresh_on_enter: bool,
    /// Don't follow plain typing outside steno. Without it, words typed by hand are in the
    /// history: steno carries on from them and `*` takes them back.
    #[serde(default)]
    pub disable_typing_history: bool,
    /// The keyboard layout the system uses, so typed keys become the right characters in the
    /// history: `us` (the default), `dvorak` or `colemak`.
    #[serde(default = "default_typing_layout")]
    pub typing_layout: String,
    /// What leaving this layer (`TO("base")`, a released momentary layer, game mode) does to a
    /// stroke whose keys are still down. See [`LeaveMidStroke`].
    #[serde(default)]
    pub leave_mid_stroke: LeaveMidStroke,
}

/// What happens to a stroke in progress when its steno layer is left.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeaveMidStroke {
    /// The chord is abandoned: nothing is typed, and letting go of its keys does nothing.
    #[default]
    Discard,
    /// The chord is sent when its keys come up, as if the layer was still on.
    Send,
}

fn default_typing_layout() -> String {
    "us".to_string()
}

const fn default_double_tap_window_ms() -> u32 {
    300
}

const fn default_repeat_delay_ms() -> u32 {
    300
}

const fn default_repeat_rate_ms() -> u32 {
    40
}

fn default_steno_layout() -> String {
    "qwerty".to_string()
}

const fn default_plugin_deadline_ms() -> u32 {
    30
}

/// Game mode configuration
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GameMode {
    #[serde(default)]
    pub remaps: HashMap<KeyCode, KeyAction>,
}

/// Per-keyboard override configuration
///
/// This has the EXACT same structure as the main Config, but all fields are optional
/// This allows you to copy the global config and paste it here - it will just override the specified fields
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PerKeyboardConfig {
    pub tapping_term_ms: Option<u32>,
    pub mt_config: Option<MtOverride>,
    pub double_tap_window_ms: Option<u64>,
    pub oneshot_timeout_ms: Option<u64>,
    pub remaps: Option<HashMap<KeyCode, KeyAction>>,
    pub layers: Option<HashMap<Layer, LayerConfig>>,
    pub game_mode: Option<GameMode>,
    /// A layer that is already on when the keyboard starts, e.g. `"steno"` for a keyboard
    /// that should always be a steno machine
    pub default_layer: Option<Layer>,
}

/// The MT settings a per-keyboard override sets: only the ones it writes. The rest stay as the
/// global config has them (or, without inheritance, at their defaults).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MtOverride {
    pub permissive_hold: Option<bool>,
    pub same_hand_roll_detection: Option<bool>,
    pub opposite_hand_chord_detection: Option<bool>,
    pub multi_mod_detection: Option<bool>,
    pub multi_mod_threshold: Option<usize>,
    pub adaptive_timing: Option<bool>,
    pub predictive_scoring: Option<bool>,
    pub roll_detection_window_ms: Option<u32>,
    pub chord_detection_window_ms: Option<u32>,
    pub double_tap_then_hold: Option<bool>,
    pub double_tap_window_ms: Option<u32>,
    pub cross_hand_unwrap: Option<bool>,
    pub adaptive_target_margin_ms: Option<u32>,
    pub pause_learning_in_game_mode: Option<bool>,
    pub ema_alpha: Option<f32>,
    pub auto_save_interval_secs: Option<u32>,
    pub hold_do_nothing_emits_tap: Option<bool>,
}

impl MtOverride {
    /// `base` with the settings this override writes.
    #[must_use]
    pub const fn onto(&self, mut base: MtConfig) -> MtConfig {
        let mt = &mut base;
        if let Some(v) = self.permissive_hold {
            mt.permissive_hold = v;
        }
        if let Some(v) = self.same_hand_roll_detection {
            mt.same_hand_roll_detection = v;
        }
        if let Some(v) = self.opposite_hand_chord_detection {
            mt.opposite_hand_chord_detection = v;
        }
        if let Some(v) = self.multi_mod_detection {
            mt.multi_mod_detection = v;
        }
        if let Some(v) = self.multi_mod_threshold {
            mt.multi_mod_threshold = v;
        }
        if let Some(v) = self.adaptive_timing {
            mt.adaptive_timing = v;
        }
        if let Some(v) = self.predictive_scoring {
            mt.predictive_scoring = v;
        }
        if let Some(v) = self.roll_detection_window_ms {
            mt.roll_detection_window_ms = v;
        }
        if let Some(v) = self.chord_detection_window_ms {
            mt.chord_detection_window_ms = v;
        }
        if let Some(v) = self.double_tap_then_hold {
            mt.double_tap_then_hold = v;
        }
        if let Some(v) = self.double_tap_window_ms {
            mt.double_tap_window_ms = v;
        }
        if let Some(v) = self.cross_hand_unwrap {
            mt.cross_hand_unwrap = v;
        }
        if let Some(v) = self.adaptive_target_margin_ms {
            mt.adaptive_target_margin_ms = v;
        }
        if let Some(v) = self.pause_learning_in_game_mode {
            mt.pause_learning_in_game_mode = v;
        }
        if let Some(v) = self.ema_alpha {
            mt.ema_alpha = v;
        }
        if let Some(v) = self.auto_save_interval_secs {
            mt.auto_save_interval_secs = v;
        }
        if let Some(v) = self.hold_do_nothing_emits_tap {
            mt.hold_do_nothing_emits_tap = v;
        }
        base
    }
}

impl Serialize for MtOverride {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // The settings it writes, spelled as the config does
        self.onto(MtConfig::default()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MtOverride {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = MtOverride;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("mt_config settings")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut o = MtOverride::default();
                while let Some(key) = map.next_key::<FieldName>()? {
                    match key.0.as_str() {
                        "permissive_hold" => {
                            o.permissive_hold = Some(map.next_value()?);
                        }
                        "same_hand_roll_detection" | "enable_roll_detection" => {
                            o.same_hand_roll_detection = Some(map.next_value()?);
                        }
                        "opposite_hand_chord_detection" | "enable_chord_detection" => {
                            o.opposite_hand_chord_detection = Some(map.next_value()?);
                        }
                        "multi_mod_detection" | "enable_multi_mod_detection" => {
                            o.multi_mod_detection = Some(map.next_value()?);
                        }
                        "multi_mod_threshold" => {
                            o.multi_mod_threshold = Some(map.next_value()?);
                        }
                        "adaptive_timing" | "enable_adaptive_timing" => {
                            o.adaptive_timing = Some(map.next_value()?);
                        }
                        "predictive_scoring" | "enable_predictive_scoring" => {
                            o.predictive_scoring = Some(map.next_value()?);
                        }
                        "roll_detection_window_ms" | "roll_threshold_ms" => {
                            o.roll_detection_window_ms = Some(map.next_value()?);
                        }
                        "chord_detection_window_ms" | "chord_threshold_ms" => {
                            o.chord_detection_window_ms = Some(map.next_value()?);
                        }
                        "double_tap_then_hold" | "enable_double_tap_hold" => {
                            o.double_tap_then_hold = Some(map.next_value()?);
                        }
                        "double_tap_window_ms" => {
                            o.double_tap_window_ms = Some(map.next_value()?);
                        }
                        "cross_hand_unwrap" | "enable_cross_hand_unwrap" => {
                            o.cross_hand_unwrap = Some(map.next_value()?);
                        }
                        "adaptive_target_margin_ms" | "target_margin_ms" => {
                            o.adaptive_target_margin_ms = Some(map.next_value()?);
                        }
                        "pause_learning_in_game_mode" => {
                            o.pause_learning_in_game_mode = Some(map.next_value()?);
                        }
                        "ema_alpha" => {
                            o.ema_alpha = Some(map.next_value()?);
                        }
                        "auto_save_interval_secs" => {
                            o.auto_save_interval_secs = Some(map.next_value()?);
                        }
                        "hold_do_nothing_emits_tap" => {
                            o.hold_do_nothing_emits_tap = Some(map.next_value()?);
                        }
                        _ => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(o)
            }
        }
        deserializer.deserialize_struct(
            "MtConfig",
            &[
                "permissive_hold",
                "same_hand_roll_detection",
                "opposite_hand_chord_detection",
                "multi_mod_detection",
                "multi_mod_threshold",
                "adaptive_timing",
                "predictive_scoring",
                "roll_detection_window_ms",
                "chord_detection_window_ms",
                "double_tap_then_hold",
                "double_tap_window_ms",
                "cross_hand_unwrap",
                "adaptive_target_margin_ms",
                "pause_learning_in_game_mode",
                "ema_alpha",
                "auto_save_interval_secs",
                "hold_do_nothing_emits_tap",
            ],
            Fields,
        )
    }
}

/// MT (Mod-Tap) configuration
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MtConfig {
    /// Enable permissive hold - if another key is pressed while MT is pending,
    /// immediately resolve to hold (default: true)
    #[serde(default = "default_true")]
    pub permissive_hold: bool,

    /// Enable same-hand roll detection - rolls on same hand favor tap (default: true)
    #[serde(default = "default_true", alias = "enable_roll_detection")]
    pub same_hand_roll_detection: bool,

    /// Enable opposite-hand chord detection - chords on opposite hands favor hold (default: true)
    #[serde(default = "default_true", alias = "enable_chord_detection")]
    pub opposite_hand_chord_detection: bool,

    /// Enable multi-mod detection - multiple modifiers held simultaneously
    /// on same hand all promote to hold (default: true)
    #[serde(default = "default_true", alias = "enable_multi_mod_detection")]
    pub multi_mod_detection: bool,

    /// Minimum number of MT keys held to trigger multi-mod (default: 2)
    #[serde(default = "default_multi_mod_threshold")]
    pub multi_mod_threshold: usize,

    /// Enable adaptive timing - adjust thresholds based on user behavior (default: false)
    #[serde(default, alias = "enable_adaptive_timing")]
    pub adaptive_timing: bool,

    /// Enable predictive intent scoring (default: false)
    #[serde(default, alias = "enable_predictive_scoring")]
    pub predictive_scoring: bool,

    /// Roll detection window in ms (default: 150)
    #[serde(default = "default_roll_window", alias = "roll_threshold_ms")]
    pub roll_detection_window_ms: u32,

    /// Chord detection window in ms (default: 50)
    #[serde(default = "default_chord_window", alias = "chord_threshold_ms")]
    pub chord_detection_window_ms: u32,

    /// Enable double-tap-then-hold - double tap to hold the tap key until released (default: false)
    #[serde(default, alias = "enable_double_tap_hold")]
    pub double_tap_then_hold: bool,

    /// Window (ms) for detecting double-taps (default: 300)
    #[serde(default = "default_double_tap_window")]
    pub double_tap_window_ms: u32,

    /// Enable cross-hand unwrap - when holding a modifier on one hand,
    /// MT keys on the opposite hand will unwrap to their tap key (default: true)
    /// Example: Hold ; (right hand, becomes Win), press f (left hand MT) → types 'f' not Shift
    #[serde(default = "default_true", alias = "enable_cross_hand_unwrap")]
    pub cross_hand_unwrap: bool,

    /// Target margin (ms) to keep adaptive threshold above average tap duration (default: 30)
    /// Example: If your average tap is 45ms, threshold becomes 45 + 30 = 75ms
    #[serde(default = "default_adaptive_margin", alias = "target_margin_ms")]
    pub adaptive_target_margin_ms: u32,

    /// Pause adaptive learning in game mode (default: true)
    #[serde(default = "default_true")]
    pub pause_learning_in_game_mode: bool,

    /// Exponential moving average alpha for adaptive learning (default: 0.02)
    #[serde(default = "default_ema_alpha")]
    pub ema_alpha: f32,

    /// Auto-save adaptive stats interval in seconds (default: 30)
    #[serde(default = "default_auto_save_interval")]
    pub auto_save_interval_secs: u32,

    /// When holding an MT key and doing nothing, emit tap on release (default: true)
    /// If true, holding then releasing without other action sends the tap key
    /// If false, holding then releasing without other action does nothing
    #[serde(default = "default_true")]
    pub hold_do_nothing_emits_tap: bool,
}

const fn default_ema_alpha() -> f32 {
    0.02
}

const fn default_auto_save_interval() -> u32 {
    30
}

const fn default_true() -> bool {
    true
}
const fn default_multi_mod_threshold() -> usize {
    2
}
const fn default_roll_window() -> u32 {
    150
}
const fn default_chord_window() -> u32 {
    50
}
const fn default_double_tap_window() -> u32 {
    300
}
const fn default_adaptive_margin() -> u32 {
    30
}

impl Default for MtConfig {
    fn default() -> Self {
        Self {
            permissive_hold: true,
            same_hand_roll_detection: true,
            opposite_hand_chord_detection: true,
            multi_mod_detection: true,
            multi_mod_threshold: 2,
            adaptive_timing: false,
            predictive_scoring: false,
            roll_detection_window_ms: 150,
            chord_detection_window_ms: 50,
            double_tap_then_hold: false,
            double_tap_window_ms: 300,
            cross_hand_unwrap: true,
            adaptive_target_margin_ms: 30,
            pause_learning_in_game_mode: true,
            ema_alpha: 0.02,
            auto_save_interval_secs: 30,
            hold_do_nothing_emits_tap: true,
        }
    }
}

/// Wrapper to track if enabled_keyboards was explicitly set in config
/// This allows distinguishing between "field absent" vs "field set to None"
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EnabledKeyboards {
    /// Field explicitly set to None (disable all)
    ExplicitNone,
    /// Some(None) - legacy format that means disable all
    SomeNone,
    /// Field set to a list of entries (bare [....])
    List(Vec<EnabledKeyboardEntry>),
    /// Field set to Some([....]) - legacy format, unwrapped to List
    SomeList(Vec<EnabledKeyboardEntry>),
}

impl EnabledKeyboards {
    /// Get the entries if this is a list
    pub fn entries(&self) -> Option<&[EnabledKeyboardEntry]> {
        match self {
            Self::ExplicitNone | Self::SomeNone => None,
            Self::List(entries) | Self::SomeList(entries) => Some(entries),
        }
    }

    /// Normalize to canonical form (convert legacy Some* variants)
    #[must_use]
    pub fn normalize(&self) -> Self {
        match self {
            Self::ExplicitNone => Self::ExplicitNone,
            Self::SomeNone => Self::ExplicitNone,
            Self::List(entries) => Self::List(entries.clone()),
            Self::SomeList(entries) => Self::List(entries.clone()),
        }
    }
}

impl Default for EnabledKeyboards {
    fn default() -> Self {
        Self::List(vec![EnabledKeyboardEntry::Bare("*".to_string())])
    }
}

/// Whether `new` is `old` with some layers renamed, and every mention of them renamed too.
fn renamed_layers_behave_alike(old: &Config, new: &Config) -> bool {
    use serde_json::Value;

    // More renames than this at once is far more likely to be an editing session than a rename,
    // and trying every pairing grows quickly
    const MAX_RENAMES: usize = 4;

    let (Ok(old), Ok(new)) = (serde_json::to_value(old), serde_json::to_value(new)) else {
        return false;
    };
    let names = |config: &Value| -> Vec<String> {
        let mut names: Vec<String> = config
            .get("layers")
            .and_then(Value::as_object)
            .map(|layers| layers.keys().cloned().collect())
            .unwrap_or_default();
        names.sort();
        names
    };
    let (old_names, new_names) = (names(&old), names(&new));
    let gone: Vec<&String> = old_names
        .iter()
        .filter(|n| !new_names.contains(n))
        .collect();
    let came: Vec<&String> = new_names
        .iter()
        .filter(|n| !old_names.contains(n))
        .collect();
    if gone.is_empty() || gone.len() != came.len() || gone.len() > MAX_RENAMES {
        return false;
    }

    fn rename(value: &Value, to: &dyn Fn(&str) -> Option<String>) -> Value {
        match value {
            Value::String(text) => Value::String(to(text).unwrap_or_else(|| text.clone())),
            Value::Array(items) => Value::Array(items.iter().map(|v| rename(v, to)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, v)| (to(key).unwrap_or_else(|| key.clone()), rename(v, to)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    // Try each way of pairing the old names with the new ones
    fn pairings(count: usize) -> Vec<Vec<usize>> {
        if count == 0 {
            return vec![Vec::new()];
        }
        let mut all = Vec::new();
        for rest in pairings(count - 1) {
            for at in 0..=rest.len() {
                let mut pairing = rest.clone();
                pairing.insert(at, count - 1);
                all.push(pairing);
            }
        }
        all
    }
    pairings(gone.len()).into_iter().any(|pairing| {
        let to = |text: &str| {
            gone.iter()
                .position(|name| name.as_str() == text)
                .map(|i| came[pairing[i]].clone())
        };
        rename(&old, &to) == new
    })
}

/// Whether one `enabled_keyboards`-style pattern names a keyboard.
///
/// It does when it is the keyboard's event file (`event17` or
/// `/dev/input/event17`), its hardware id (a prefix or any part of it, with or without
/// `@port`), or part of its name. `*` is not handled here: callers decide what it means.
/// Shared by `enabled_keyboards` and `keyboard_groups`, so both match alike.
#[must_use]
pub fn pattern_matches(
    pattern: &str,
    keyboard_id: &str,
    keyboard_name: Option<&str>,
    event_path: Option<&str>,
) -> bool {
    let normalized_event = event_path.map(|e| e.strip_prefix("/dev/input/").unwrap_or(e));
    let normalized_pattern = pattern.strip_prefix("/dev/input/").unwrap_or(pattern);
    // Event path match (e.g., "event17" or "/dev/input/event17")
    let by_event =
        normalized_event.is_some_and(|event| pattern == event || normalized_pattern == event);
    // ID match or name match
    let by_id_or_name = keyboard_id.contains(pattern)
        || keyboard_id.contains(normalized_pattern)
        || keyboard_id.starts_with(pattern)
        || keyboard_id.starts_with(normalized_pattern)
        || keyboard_name.is_some_and(|name| name.contains(pattern));
    by_event || by_id_or_name
}

/// A per-keyboard layer laid over the global layer of the same name: the global remaps stay
/// and the override's win key by key; what the override leaves out (`kind`, `priority`,
/// `disabled_in_game_mode`) is the global layer's. Two steno layers merge their layout
/// overrides the same way, and the override's key lists and dictionaries when it writes any.
fn merge_layer(global: &LayerConfig, own: &LayerConfig) -> LayerConfig {
    let mut merged = own.clone();
    merged.remaps.clone_from(&global.remaps);
    merged.remaps.extend(own.remaps.clone());
    if own.omitted.kind {
        merged.kind = global.kind.clone();
    } else if let (LayerKind::Steno(base), LayerKind::Steno(top)) = (&global.kind, &own.kind) {
        let mut steno = top.clone();
        steno.layout_overrides.clone_from(&base.layout_overrides);
        steno.layout_overrides.extend(top.layout_overrides.clone());
        if top.extra_keys.is_empty() {
            steno.extra_keys.clone_from(&base.extra_keys);
        }
        if top.join_keys.is_empty() {
            steno.join_keys.clone_from(&base.join_keys);
        }
        if top.dictionaries.is_empty() {
            steno.dictionaries.clone_from(&base.dictionaries);
        }
        merged.kind = LayerKind::Steno(steno);
    }
    if own.omitted.disabled_in_game_mode {
        merged.disabled_in_game_mode = global.disabled_in_game_mode;
    }
    if own.omitted.priority {
        merged.priority = global.priority;
    }
    merged.omitted = LayerOmitted::default();
    merged
}

/// Main configuration structure
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_tapping_term")]
    pub tapping_term_ms: u32,
    #[serde(default)]
    pub mt_config: MtConfig,
    #[serde(default)]
    pub enabled_keyboards: EnabledKeyboards,
    #[serde(default)]
    pub remaps: HashMap<KeyCode, KeyAction>,
    #[serde(default)]
    pub layers: HashMap<Layer, LayerConfig>,
    #[serde(default)]
    pub game_mode: GameMode,
    #[serde(default)]
    pub per_keyboard_overrides: HashMap<String, PerKeyboardConfig>,

    /// Keyboard groups: several physical keyboards used as ONE logical keyboard, by group name.
    /// Each member is a pattern exactly as in `enabled_keyboards` (a hardware id, a prefix of
    /// one, `id@port`, an event name, part of the keyboard's name). One processor serves the
    /// whole group, so a steno chord, a layer, a held modifier or a one-shot can span members.
    /// The group name is also accepted as a key of `per_keyboard_overrides`.
    #[serde(default)]
    pub keyboard_groups: BTreeMap<String, Vec<String>>,

    /// Double-tap window (milliseconds) - QMK tap dance inspired
    /// Default: 250ms (configurable, sensible default)
    pub double_tap_window_ms: Option<u64>,

    /// OneShot timeout (milliseconds) - QMK one-shot keys inspired
    /// Default: 5000ms (5 seconds, like QMK)
    pub oneshot_timeout_ms: Option<u64>,

    /// Enable hot config reload - automatically reload config when file changes (default: false)
    /// When enabled, changes to config.ron are immediately applied without restarting daemon
    #[serde(default)]
    pub hot_config_reload: bool,

    /// Per-keyboard configs inherit global layout by default (default: true)
    /// - true: per_keyboard_overrides merge with global config (override specific fields)
    /// - false: per_keyboard_overrides replace global config (build from scratch)
    #[serde(default = "default_true_bool")]
    pub per_keyboard_inherits_global_layout: bool,

    /// With inheritance on, a layer a keyboard override names that the global config also has
    /// keeps the global layer's remaps and adds its own on top (default: true). Its kind,
    /// priority and `disabled_in_game_mode` come from the override. Set false for the old
    /// behavior: the override's layer replaces the global one whole.
    #[serde(default = "default_true_bool")]
    pub per_keyboard_merges_layers: bool,

    /// A layer that is already on when the daemon starts a keyboard, instead of only the base
    /// layer. Per-keyboard `default_layer` overrides this for that keyboard.
    #[serde(default)]
    pub default_layer: Option<Layer>,

    /// The on-screen steno keyboard and tape drawn by `keymux overlay`.
    /// Read by the overlay process; the daemon ignores it.
    #[serde(default)]
    pub overlay: OverlayConfig,

    /// Named commands, run as the user the daemon serves (never as root) by name: from steno
    /// with `{:run:NAME}` in a dictionary entry. Example: `{ "password": "~/.config/keymux/password.sh" }`.
    /// A name is looked up when the stroke is made, so a reload picks up changes.
    #[serde(default)]
    pub commands: HashMap<String, String>,

    /// The dictionaries allowed to run inline shell commands (`{:shell:...}`):
    /// file or folder names in the steno folder. Unset means [`DEFAULT_TRUSTED_DICTIONARIES`];
    /// a set list replaces them, so an empty one trusts nothing.
    #[serde(default)]
    pub trusted_dictionaries: Option<Vec<String>>,

    /// How text with characters the keyboard has no key for (`—`, `é`, `Ī`, `™`) is typed.
    /// Text whose characters all have a key on the US layout is typed as keys, whatever this
    /// says. See [`UnicodeOutput`].
    #[serde(default)]
    pub unicode_output: UnicodeOutput,

    /// Steno machines that speak Plover HID (a keyboard's own USB interface with usage page
    /// `0xFF50`, as Plover reads them): their strokes go to a steno layer's engine. Off unless
    /// `enabled`. See [`PloverHidConfig`].
    #[serde(default)]
    pub plover_hid: PloverHidConfig,

    /// The lykboard's settings, in the board's own settings-file format, kept in step with the
    /// board while it is connected (see [`crate::lykboard`]). Read from the config text before
    /// the rest of it, never by serde: the block is the board's dialect, applied by its tool.
    #[serde(skip)]
    pub lykboard: Option<crate::lykboard::block::LykboardBlock>,
}

/// Strokes from a Plover HID steno machine.
///
/// With `enabled`, every Plover HID device connected (found by its report descriptor, plugged in
/// before or after the daemon starts) is read, and its strokes go to the engine of one steno
/// layer: that layer's dictionaries, history, undo, spacing and every other steno behaviour, as
/// if its keys had been struck on a keyboard on that layer. The machine needs no layer to be on
/// (it only sends steno keys); the layer's `disabled_in_game_mode` holds for it too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PloverHidConfig {
    /// Read Plover HID machines. Off by default: a machine Plover itself reads would type twice.
    pub enabled: bool,
    /// The steno layer whose engine and settings the strokes use. `None` takes the steno layer
    /// there is (the first by name when there are several).
    pub layer: Option<Layer>,
    /// Machine keys onto the layer's keys, beyond the default: a Plover HID key name (`"X1"`,
    /// `"#1"`, `"S2-"`) to the layer key names it presses, separated by spaces (`"+"`, `"# S-"`),
    /// or `""` for none. By default both `S` keys are `S-`, every `*` is `*`, every `#` is `#`,
    /// the other steno keys are themselves, and `X1` .. `X26` are nothing.
    pub keys: BTreeMap<String, String>,
    /// Read a lykboard's own Plover HID interface too. Off by default: a board that answered
    /// keymux's hello types its steno itself, and its Plover HID reports (in its `Mirror`
    /// mode) would type every stroke a second time.
    pub lykboard: bool,
}

impl Config {
    /// The steno layer Plover HID strokes go to, by `plover_hid.layer` or the first steno layer
    /// by name, with its settings. `None` when there is no such steno layer.
    #[must_use]
    pub fn plover_hid_layer(&self) -> Option<(&Layer, &LayerConfig, &StenoConfig)> {
        const fn steno<'a>(
            (layer, config): (&'a Layer, &'a LayerConfig),
        ) -> Option<(&'a Layer, &'a LayerConfig, &'a StenoConfig)> {
            if let LayerKind::Steno(steno) = &config.kind {
                Some((layer, config, steno))
            } else {
                None
            }
        }
        if let Some(name) = &self.plover_hid.layer {
            return self.layers.get_key_value(name).and_then(steno);
        }
        let mut layers: Vec<_> = self.layers.iter().filter_map(steno).collect();
        layers.sort_by(|a, b| a.0 .0.cmp(&b.0 .0));
        layers.into_iter().next()
    }
}

/// How keymux types a character the virtual keyboard has no key for.
///
/// Characters with a key on the US layout (letters, digits, ASCII punctuation, space, Enter,
/// Tab) are always typed as keys; this only decides the rest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnicodeOutput {
    /// The Wayland helper when one is connected, otherwise as `Off` with a warning in the log.
    /// The same as `Wayland` today; kept as the default so a later fallback (X11) can join it.
    #[default]
    Auto,
    /// Through the helper in the user's session (`keymux overlay`), which types with the
    /// Wayland virtual-keyboard protocol. With no helper connected: as `Off`, with a warning.
    Wayland,
    /// Ctrl+Shift+U, the code point in hex, then Space, as keys: the Unicode entry of GTK and
    /// IBus. Only apps that understand it get the character; others get the hex digits.
    CtrlShiftU,
    /// Each such character is typed as `?`, so that undo still deletes the right number of
    /// characters.
    Off,
}

/// The dictionaries trusted to run inline shell commands when `trusted_dictionaries` is unset:
/// the user's own file and the folder `user`.
pub const DEFAULT_TRUSTED_DICTIONARIES: [&str; 2] = ["00-user.json", "user"];

/// Which part of the keyboard's colours an extra key is drawn in on the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyColor {
    Left,
    Vowel,
    Right,
    Misc,
}

/// Which half of a split key an extra key's badge takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Half {
    Top,
    Bottom,
}

impl Half {
    /// The other half, for shrinking a split slot to whichever half its badge didn't take.
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// Where an extra key (beyond the standard 23) is drawn on the overlay panel. Keyed by the
/// extra key's own character (e.g. `"^"`) in [`OverlayConfig::overlay_overrides`].
///
/// The standard number key (`"#"`) takes `SplitKey` too, which draws it over half of a standard key instead
/// of as the full-width bar (and drops the bar's row); its other placements draw the bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayPlacement {
    /// The default: its own badge in a row above the keyboard, since most layouts give an
    /// extra key no fixed physical spot a diagram could assume.
    Badge,
    /// Drawn over half of an existing standard key's own spot instead — for a keyboard where
    /// an extra key really does share a key with one half of it, such as a split S-.
    SplitKey { slot: String, half: Half },
    /// Its own tall key (as tall as `*`, two rows), in a column of its own inserted just left
    /// of the named slot's column. The diagram grows one column wider; the slot's column and
    /// everything right of it shift over by one. `ColumnBefore("*")` puts a join key between the
    /// left hand and the star. Several extra keys may name the same slot: they line up in the
    /// order of `extra_keys`.
    ColumnBefore(String),
    /// Like `ColumnBefore`, but just right of the named slot's column.
    ColumnAfter(String),
    /// A key of its own in the thumb row, directly under the named standard key, in its column:
    /// for an extra key on the physical key below that finger's (`Below("S-")` for a key on the
    /// row under `S-`). The column's thumb-row spot must be free: only the outer two columns of
    /// each hand have one, so a slot over a thumb key, a thumb key itself, `#` or another extra
    /// key draws as a badge.
    Below(String),
}

/// How `keymux overlay` looks. Every field has a default, so `overlay: ()` is enough.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub enabled: bool,
    /// Monitor to draw on, such as `Some("DP-1")`. `None` lets the compositor pick.
    pub output: Option<String>,
    /// Gap between the overlay and the right screen edge, in logical pixels
    pub margin: u32,
    /// Space between the bottom of the keyboard diagram and the bottom of the screen, and the
    /// same space between the top of the tape's first line of ink and the top of the screen, in
    /// logical pixels, never under 6:
    /// the overlay is symmetric, and a bigger value gives both ends more room (and the tape
    /// fewer lines).
    pub margin_y: u32,
    /// Overlay width in logical pixels. It is as tall as the screen. The text and the keys
    /// are sized from this, so a wider overlay has bigger text.
    pub width: u32,
    /// Multiplies the text size on top of what `width` gives: 1.2 is a fifth bigger. Bigger
    /// text means fewer tape lines fit and the words get less room.
    pub text_scale: f32,
    /// How opaque the tape's and the lookup's text is, 0.0 to 1.0. Below 1.0 the text lets the
    /// window behind it show through a little, which is quieter; its soft shadow keeps it legible.
    pub text_opacity: f32,
    /// Opacity of a dark panel behind everything, 0.0 to 1.0. Zero is fully transparent:
    /// just the keys and the tape.
    pub background: f32,
    pub keyboard: bool,
    pub tape: bool,
    /// Most tape lines to show, newest at the bottom. `None` shows as many as fit the screen
    /// height, the tape running all the way up it; `Some(20)` caps it.
    pub tape_lines: Option<usize>,
    /// How strong the oldest (topmost) tape line is, 0.0 to 1.0. Only the last `tape_fade_lines`
    /// lines at the top fade, in a straight line down to this; every line below them is at full
    /// strength. 1.0 turns the fade off.
    pub tape_fade: f32,
    /// How many lines at the top of the tape fade out (see `tape_fade`). 0 turns the fade off.
    pub tape_fade_lines: usize,
    /// Show transparent strokes (a lookup, ...) on the tape, dimmed, since they are not part of
    /// the text. Off leaves them out of the overlay's tape.
    pub tape_transparent: bool,
    /// Drawn before a tape line whose text a plugin read (not a dictionary entry), so a guess can
    /// be told from an entry. Empty draws no marker.
    pub tape_read_marker: String,
    /// The colour (RGBA) of a plugin-read line's text; `None` leaves it in the usual colour
    pub tape_read_color: Option<[u8; 4]>,
    /// While stroke keys are held, the tape's live line shows, dimmed, what the chord would type
    /// if let go now: the word (as the engine would join, space and capitalise it), a command's
    /// entry as written (never run), `…` while a plugin is still reading it, `?` for no
    /// translation. The daemon works it out off the key path, only while an overlay is showing
    /// the tape. Off shows the keys alone.
    pub preview: bool,
    /// A .ttf/.otf to use instead of the embedded Atkinson Hyperlegible
    pub font: Option<String>,
    /// The theme file with the overlay's colours (see the README): `~/` is the home folder and a
    /// relative path is beside this config. `None` reads `overlay-theme.ron` beside this config
    /// if there is one. Read again whenever it is written; a colour it leaves out or gets wrong
    /// is the built-in one.
    pub theme: Option<String>,
    /// Ask the compositor to blur what is behind the keys (`ext-background-effect-v1`), exactly
    /// in their shapes, so see-through keys read as frosted glass. A compositor without it
    /// draws them as before.
    pub blur: bool,
    /// Steno layers that show the overlay. Empty means every steno layer.
    pub layers: Vec<Layer>,
    /// How long, in milliseconds, the overlay stays on screen after something other than a
    /// command would hide it: the steno layer was left (a key on another keyboard), a click, a
    /// window switch. Long enough that a screenshot key on another keyboard still catches it;
    /// steno activity inside the wait keeps it up. 0 hides at once. `{:overlay:hide}` and the
    /// other commands are never delayed, and showing never is.
    pub hide_delay_ms: u64,
    /// Keys beyond keymux's own standard 23, exactly as the steno layer's own `extra_keys`
    /// says - the overlay process never reads a steno layer's config directly (it runs
    /// separately from the daemon), so it needs its own copy to know such a key exists at all,
    /// just as `overlay_overrides` already needs its own copy of where to draw it.
    pub extra_keys: Vec<char>,
    /// Where an extra key (beyond the standard 23) is drawn, keyed by its own character, e.g.
    /// `{ "+": SplitKey(slot: "S-", half: Top) }` or `{ "+": ColumnBefore("*") }` (its own tall
    /// key in a new column just left of the star's). An extra key left out draws as the default
    /// badge. The number key takes `SplitKey` as well: `{ "#": SplitKey(slot: "S-", half: Top) }`
    /// draws it over the top half of `S-`, with no `#` bar.
    pub overlay_overrides: HashMap<String, OverlayPlacement>,
    /// Which keys one finger plays together, so the tape underlines them as one: a group number
    /// per key name (`"T-"`, `"-D"`, an extra key's own character), any number of keys per
    /// number - a pair, a trio, more. Each entry replaces that key's group in the default layout
    /// (see the README for the default pairs). An extra key drawn over a standard key
    /// (`SplitKey`) is in that key's group unless it has an entry here.
    pub key_groups: HashMap<String, u32>,
    /// The colour group an extra key is drawn in, keyed by its character: `Left`, `Vowel`,
    /// `Right` or `Misc`. An extra key left out is `Misc`.
    pub extra_colors: HashMap<String, KeyColor>,
    /// Master switch for merging: with it off every key is drawn on its own, whatever the
    /// groups below say. See [`KeyMerge`].
    pub merge_keys: bool,
    /// Whether the built-in groups (the standard steno letter chords: `T P H` is `N`, `P H`
    /// is `M`, ...) are used. Off leaves only `merges`.
    pub merge_defaults: bool,
    /// Groups of keys that fuse into one shape while all are down, added to the built-in ones:
    /// an entry with the same keys as a built-in one replaces it (a new label, or `enabled:
    /// false` to drop it).
    pub merges: Vec<KeyMerge>,
}

/// A group of keys the overlay draws as one bigger key while every one of them is in the
/// stroke. The keys must be next to each other on the diagram (see the README).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyMerge {
    /// Key names, as in `key_groups`: `"T-"`, `"P-"`, `"-B"`, `"A-"`, `"*"`
    pub keys: Vec<String>,
    /// Text drawn centred on the merged shape. `None` keeps each key's own letter.
    pub label: Option<String>,
    /// `false` removes the built-in group with these keys instead of adding one
    pub enabled: bool,
    /// Allow keys that are not all next to each other (`S-` and `R-`): the pieces are joined by
    /// a thin connector through the keys between them
    pub bridge: bool,
}

impl Default for KeyMerge {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            label: None,
            enabled: true,
            bridge: false,
        }
    }
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            output: None,
            margin: 0,
            margin_y: 14,
            width: 340,
            text_scale: 1.0,
            text_opacity: 0.65,
            background: 0.0,
            keyboard: true,
            tape: true,
            tape_lines: None,
            tape_fade: 0.15,
            tape_fade_lines: 5,
            tape_transparent: true,
            tape_read_marker: "~".to_owned(),
            tape_read_color: Some([150, 205, 235, 255]),
            preview: true,
            extra_keys: Vec::new(),
            overlay_overrides: HashMap::new(),
            key_groups: HashMap::new(),
            extra_colors: HashMap::new(),
            merge_keys: true,
            merge_defaults: true,
            merges: Vec::new(),
            font: None,
            theme: None,
            blur: true,
            layers: Vec::new(),
            hide_delay_ms: 40,
        }
    }
}

const fn default_tapping_term() -> u32 {
    130
}

const fn default_true_bool() -> bool {
    true
}

impl Config {
    /// Preprocess config text to allow bare KeyCode syntax everywhere
    /// Transforms `KC_*` → `Key(KC_*)` in all contexts except HashMap keys
    ///
    /// This heuristic allows cleaner config syntax:
    /// - `KC_CAPS: KC_ESC,` → `KC_CAPS: Key(KC_ESC),`
    /// - `MT(KC_A, KC_LGUI)` → `MT(Key(KC_A), Key(KC_LGUI))`
    /// - `"1234": Enable` → `("1234", Enable)`
    fn find_enabled_keyboards_array(content: &str) -> Option<(usize, usize)> {
        let marker = "enabled_keyboards:";
        if let Some(start) = content.find(marker) {
            let after_marker = start + marker.len();
            let rest = &content[after_marker..];

            // Skip whitespace and track the offset
            let leading_ws = rest.len() - rest.trim_start().len();
            let rest = rest.trim_start();

            if rest.starts_with("None") {
                return Some((after_marker + leading_ws, after_marker + leading_ws + 4));
            }

            if !rest.starts_with('[') {
                return None;
            }

            // Find matching ] - track brackets and strings
            let mut depth = 0;
            let mut in_string = false;
            let mut escaped = false;

            for (i, ch) in rest.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                match ch {
                    '\\' => escaped = true,
                    '"' => in_string = !in_string,
                    '[' if !in_string => depth += 1,
                    ']' if !in_string => {
                        depth -= 1;
                        if depth == 0 {
                            // Return positions in original string
                            let arr_start = after_marker + leading_ws;
                            let arr_end = after_marker + leading_ws + i + 1;
                            return Some((arr_start, arr_end));
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    fn preprocess_config(content: &str) -> String {
        use regex::Regex;

        // First, preprocess enabled_keyboards entries: "pattern": Enable/Disable -> ("pattern", "Enable") etc
        let re_enabled = Regex::new(r#""([^"]+)"\s*:\s*(\w+)"#).unwrap();

        let mut result = String::with_capacity(content.len() * 2);
        let last_end = 0;

        // Find and preprocess enabled_keyboards array
        if let Some((arr_start, arr_end)) = Self::find_enabled_keyboards_array(content) {
            // Copy content before and within the array, but do replacements only inside array
            let before_array = &content[last_end..arr_start];
            let arr_content = &content[arr_start..arr_end];
            let after_array = &content[arr_end..];

            // Do KC_* preprocessing on content before array (original logic)
            let _re_kc = Regex::new(r"\b(KC_[A-Z0-9_]+)\b").unwrap();
            let processed_before = Self::preprocess_kc_only(before_array);
            result.push_str(&processed_before);

            // Preprocess the array content - convert Enable->"Enable", Disable->"Disable"
            let preprocessed = re_enabled.replace_all(arr_content, |caps: &regex::Captures| {
                let pattern = &caps[1];
                let action_raw = &caps[2];
                let action = match action_raw.to_lowercase().as_str() {
                    "enable" => "\"Enable\"",
                    "disable" => "\"Disable\"",
                    _ => action_raw,
                };
                format!("(\"{}\", {})", pattern, action)
            });

            result.push_str(&preprocessed);

            // Do KC_* preprocessing on content after array
            let processed_after = Self::preprocess_kc_only(after_array);
            result.push_str(&processed_after);
        } else {
            // No enabled_keyboards found, just do KC_* preprocessing on everything
            result = Self::preprocess_kc_only(content);
        }

        result
    }

    fn preprocess_kc_only(content: &str) -> String {
        use regex::Regex;
        let re = Regex::new(r"\b(KC_[A-Z0-9_]+)\b").unwrap();

        let mut result = String::with_capacity(content.len() * 2);
        let mut last_end = 0;

        for cap in re.find_iter(content) {
            let start = cap.start();
            let end = cap.end();
            let keycode = cap.as_str();

            result.push_str(&content[last_end..start]);

            let suffix = &content[end..];
            let next_char = suffix.trim_start().chars().next();

            let prefix = &content[..start];
            let prev_trimmed = prefix.trim_end();
            let prev_char = prev_trimmed.chars().last();

            let is_hashmap_key = next_char == Some(':');
            let already_wrapped = prev_trimmed.ends_with("Key(");

            let should_wrap = !is_hashmap_key
                && !already_wrapped
                && matches!(prev_char, Some(':' | '(' | ',' | '['));

            if should_wrap {
                result.push_str(&format!("Key({})", keycode));
            } else {
                result.push_str(keycode);
            }

            last_end = end;
        }

        result.push_str(&content[last_end..]);
        result
    }

    /// Load config from RON file
    #[allow(clippy::missing_errors_doc)]
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Self::from_text(&content)
    }

    /// A config from its text, as [`Self::load`] reads a file.
    #[allow(clippy::missing_errors_doc)]
    pub fn from_text(content: &str) -> anyhow::Result<Self> {
        // The lykboard block is the board's settings format: cut out before anything else
        // reads the text, and kept as text
        let (content, lykboard) = crate::lykboard::block::split_config(content)
            .map_err(|e| anyhow::anyhow!("Config parsing error: {}", e))?;

        // Preprocess to support bare KeyCode syntax
        let preprocessed = Self::preprocess_config(&content);

        let mut config: Self = ron::from_str(&preprocessed)
            .map_err(|e| anyhow::anyhow!("Config parsing error: {}", e))?;
        config.lykboard = lykboard;
        Ok(config)
    }

    /// Save config to RON file
    #[allow(clippy::missing_errors_doc)]
    pub fn save(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let pretty = ron::ser::PrettyConfig::default();
        let content = ron::ser::to_string_pretty(self, pretty)?;
        std::fs::write(path, content)?;
        Ok(())
    }

    /// Load config from RON file, but with an actionable error message
    /// (mentioning the exact path and `keymux init`) when the file simply
    /// doesn't exist yet, instead of a bare OS error. Prefer this over
    /// `load` in CLI commands the user runs directly.
    #[allow(clippy::missing_errors_doc)]
    pub fn load_or_hint(path: &std::path::Path) -> anyhow::Result<Self> {
        if !path.exists() {
            anyhow::bail!(
                "No config found at {}\n\n  Run `keymux init` to create a starter config, or copy one from config.example.ron.",
                path.display()
            );
        }
        Self::load(path)
    }

    /// Get default config path
    #[allow(clippy::missing_errors_doc)]
    pub fn default_path() -> anyhow::Result<std::path::PathBuf> {
        let (uid, is_sudo) = crate::get_actual_user_uid();

        if is_sudo {
            // When run with sudo, use actual user's home directory
            let home_dir = crate::get_user_home_dir(uid)?;
            Ok(home_dir.join(".config").join("keymux").join("config.ron"))
        } else {
            // Normal case: use dirs crate
            let config_dir =
                dirs::config_dir().ok_or_else(|| anyhow::anyhow!("Failed to get config dir"))?;
            Ok(config_dir.join("keymux").join("config.ron"))
        }
    }

    /// Whether `other` makes the daemon behave exactly as this config does.
    ///
    /// Comments, whitespace and the order of entries in a `{ ... }` map are gone once a file is
    /// parsed, so they never differ. The order of a `[ ... ]` list is kept, and counts: for
    /// `enabled_keyboards` the last match wins, and dictionaries are searched in order. The
    /// `overlay` block is read by the overlay process alone, so it doesn't count: restyling the
    /// overlay shouldn't restart every keyboard.
    ///
    /// Renaming a layer doesn't count either, as long as every use of the name was renamed with
    /// it (`MO("steno")`, `default_layer`, per-keyboard overrides...): the layers do the same.
    #[must_use]
    pub fn behaves_like(&self, other: &Self) -> bool {
        let mut mine = self.clone();
        mine.overlay = other.overlay.clone();
        // The lykboard block is the board's: its changes are synced to the board, no keyboard
        // of keymux's restarts for them
        mine.lykboard.clone_from(&other.lykboard);
        // Leaving a setting out of a global layer is writing its default; only a keyboard's
        // own layers inherit what they leave out
        let mut other = other.clone();
        for layer in mine.layers.values_mut().chain(other.layers.values_mut()) {
            layer.omitted = LayerOmitted::default();
        }
        if mine == other {
            return true;
        }
        renamed_layers_behave_alike(&mine, &other)
    }

    /// Check if a keyboard should be enabled based on the enabled_keyboards config
    ///
    /// Parsing rules (applied in order):
    /// 1. Field absent entirely → treat as `["*": Enable]` (enable all)
    /// 2. None (ExplicitNone) → disable all
    /// 3. List → use the list (last match wins). A keyboard that no entry matches is disabled
    ///    when the list has any entry that enables something (it is a list of the keyboards to
    ///    use), and enabled when the list only disables (`["x": Disable]` leaves the rest on)
    /// 4. Bare string → defaults to Enable
    pub fn is_keyboard_enabled(
        &self,
        keyboard_id: &str,
        keyboard_name: Option<&str>,
        event_path: Option<&str>,
    ) -> bool {
        // Check the EnabledKeyboards wrapper (normalize first to handle legacy Some* variants)
        match self.enabled_keyboards.normalize() {
            // ExplicitNone/SomeNone means field was set to None → disable all
            EnabledKeyboards::ExplicitNone | EnabledKeyboards::SomeNone => false,
            // List/SomeList of entries - apply matching rules
            EnabledKeyboards::List(entries) | EnabledKeyboards::SomeList(entries) => {
                // If list is empty, disable all
                if entries.is_empty() {
                    return false;
                }

                // Track if we matched "*" (enable all glob)
                let mut matched_star_enable = false;
                // Track the final decision (last match wins)
                let mut final_action: Option<EnableDisable> = None;

                for entry in &entries {
                    let pattern = entry.pattern();
                    let action = entry.action();

                    // Check for glob "*"
                    if pattern == "*" {
                        if action == EnableDisable::Enable {
                            matched_star_enable = true;
                        }
                        final_action = Some(action);
                        continue;
                    }

                    // Match against: event path, ID (partial or exact), or keyboard name
                    let matches = pattern_matches(pattern, keyboard_id, keyboard_name, event_path);

                    if matches {
                        final_action = Some(action);
                    }
                }

                // If we matched "*" with enable and nothing else overrode, enable the keyboard
                if matched_star_enable && final_action.is_none() {
                    return true;
                }

                // A keyboard nothing matched is left out of a list of keyboards to enable, but not
                // out of a list that only names keyboards to disable
                let lists_enabled = entries
                    .iter()
                    .any(|entry| entry.action() == EnableDisable::Enable);
                final_action.map_or(!lists_enabled, |action| action == EnableDisable::Enable)
            }
        }
    }

    /// Get the entries for serialization (converts to appropriate format)
    /// This handles backwards compatibility for saving
    pub fn get_enabled_keyboards_entries(&self) -> Option<Vec<EnabledKeyboardEntry>> {
        match self.enabled_keyboards.normalize() {
            EnabledKeyboards::ExplicitNone | EnabledKeyboards::SomeNone => None,
            EnabledKeyboards::List(entries) | EnabledKeyboards::SomeList(entries) => Some(entries),
        }
    }

    /// The per-keyboard override for one keyboard: a key without "@port" matches any port of
    /// that hardware ID (backwards compatible); "@port" is exact.
    fn override_for(&self, keyboard_id: &str) -> Option<&PerKeyboardConfig> {
        let our_base = keyboard_id.split('@').next().unwrap_or(keyboard_id);
        self.per_keyboard_overrides.iter().find_map(|(key, cfg)| {
            let matches = if key.contains('@') {
                key == keyboard_id
            } else {
                key.as_str() == our_base
            };
            matches.then_some(cfg)
        })
    }

    /// The group a keyboard belongs to, if any: the first group, by name, with a member pattern
    /// that names it (matched exactly as `enabled_keyboards` entries are; `*` is every keyboard).
    #[must_use]
    pub fn group_of(
        &self,
        keyboard_id: &str,
        keyboard_name: Option<&str>,
        event_path: Option<&str>,
    ) -> Option<&str> {
        self.keyboard_groups
            .iter()
            .find(|(_, members)| {
                members.iter().any(|pattern| {
                    pattern == "*"
                        || pattern_matches(pattern, keyboard_id, keyboard_name, event_path)
                })
            })
            .map(|(name, _)| name.as_str())
    }

    /// The group this keyboard is a working member of: [`Self::group_of`], unless
    /// `enabled_keyboards` names the keyboard itself `Disable` (the last specific entry that
    /// names it decides; a `*` entry never takes a member out, and a group needs no
    /// `enabled_keyboards` entry to be enabled).
    #[must_use]
    pub fn active_group_of(
        &self,
        keyboard_id: &str,
        keyboard_name: Option<&str>,
        event_path: Option<&str>,
    ) -> Option<&str> {
        let group = self.group_of(keyboard_id, keyboard_name, event_path)?;
        let disabled = match self.enabled_keyboards.normalize() {
            EnabledKeyboards::ExplicitNone | EnabledKeyboards::SomeNone => false,
            EnabledKeyboards::List(entries) | EnabledKeyboards::SomeList(entries) => entries
                .iter()
                .filter(|entry| entry.pattern() != "*")
                .rfind(|entry| {
                    pattern_matches(entry.pattern(), keyboard_id, keyboard_name, event_path)
                })
                .is_some_and(|entry| entry.action() == EnableDisable::Disable),
        };
        (!disabled).then_some(group)
    }

    /// Get effective config for a specific keyboard
    /// Applies per-keyboard overrides on top of the global config (or replaces it)
    #[must_use]
    pub fn for_keyboard(&self, keyboard_id: &str) -> Self {
        self.with_override(self.override_for(keyboard_id))
    }

    /// The effective config of a keyboard group. An entry of `per_keyboard_overrides` named
    /// after the group wins; with none, the override of the first connected member that has
    /// one (`member_ids` in the order given) applies; with none, the global config.
    #[must_use]
    pub fn for_group(&self, group: &str, member_ids: &[String]) -> Self {
        let own = self.per_keyboard_overrides.get(group);
        self.with_override(own.or_else(|| member_ids.iter().find_map(|id| self.override_for(id))))
    }

    #[allow(clippy::option_if_let_else)] // Complex nested logic, keeping for readability
    fn with_override(&self, override_cfg: Option<&PerKeyboardConfig>) -> Self {
        if let Some(override_cfg) = override_cfg {
            if self.per_keyboard_inherits_global_layout {
                // INHERITING MODE: Start with global config, merge/override with per-keyboard settings
                let mut config = self.clone();

                // Apply all overrides - each field is optional and only overrides if Some
                if let Some(term) = override_cfg.tapping_term_ms {
                    config.tapping_term_ms = term;
                }
                if let Some(mt) = &override_cfg.mt_config {
                    config.mt_config = mt.onto(config.mt_config.clone());
                }

                // MERGE remaps: extend global remaps with per-keyboard remaps
                // Per-keyboard remaps override global ones for the same keys
                if let Some(remaps) = &override_cfg.remaps {
                    config.remaps.extend(remaps.clone());
                }

                // MERGE layers: extend global layers with per-keyboard layers
                // Per-keyboard layers override global ones for the same layer names
                if let Some(layers) = &override_cfg.layers {
                    for (name, layer) in layers {
                        let merged = match config.layers.get(name) {
                            Some(global) if self.per_keyboard_merges_layers => {
                                merge_layer(global, layer)
                            }
                            _ => layer.clone(),
                        };
                        config.layers.insert(name.clone(), merged);
                    }
                }

                // MERGE game_mode: extend global game_mode remaps with per-keyboard game_mode remaps
                if let Some(game_mode) = &override_cfg.game_mode {
                    config.game_mode.remaps.extend(game_mode.remaps.clone());
                }

                if let Some(layer) = &override_cfg.default_layer {
                    config.default_layer = Some(layer.clone());
                }
                if let Some(ms) = override_cfg.double_tap_window_ms {
                    config.double_tap_window_ms = Some(ms);
                }
                if let Some(ms) = override_cfg.oneshot_timeout_ms {
                    config.oneshot_timeout_ms = Some(ms);
                }

                config
            } else {
                // NON-INHERITING MODE: Build from scratch with per-keyboard config only
                // Use defaults for any fields not specified in per-keyboard config
                Self {
                    tapping_term_ms: override_cfg
                        .tapping_term_ms
                        .unwrap_or_else(default_tapping_term),
                    mt_config: override_cfg
                        .mt_config
                        .as_ref()
                        .map_or_else(MtConfig::default, |mt| mt.onto(MtConfig::default())),
                    enabled_keyboards: self.enabled_keyboards.clone(), // Keep global enabled_keyboards
                    keyboard_groups: self.keyboard_groups.clone(),     // Groups are global
                    remaps: override_cfg.remaps.clone().unwrap_or_default(),
                    layers: override_cfg.layers.clone().unwrap_or_default(),
                    game_mode: override_cfg.game_mode.clone().unwrap_or_default(),
                    per_keyboard_overrides: HashMap::new(), // Don't nest overrides
                    double_tap_window_ms: override_cfg
                        .double_tap_window_ms
                        .or(self.double_tap_window_ms),
                    oneshot_timeout_ms: override_cfg.oneshot_timeout_ms.or(self.oneshot_timeout_ms),
                    hot_config_reload: self.hot_config_reload, // Keep global hot reload setting
                    per_keyboard_inherits_global_layout: self.per_keyboard_inherits_global_layout, // Keep global setting
                    per_keyboard_merges_layers: self.per_keyboard_merges_layers,
                    default_layer: override_cfg.default_layer.clone(),
                    overlay: self.overlay.clone(), // The overlay is one per screen, not per keyboard
                    commands: self.commands.clone(), // Named commands and trust are global
                    trusted_dictionaries: self.trusted_dictionaries.clone(),
                    unicode_output: self.unicode_output, // One per user, like the overlay
                    plover_hid: self.plover_hid.clone(), // Machines are not keyboards
                    lykboard: self.lykboard.clone(),     // The board is one, not per keyboard
                }
            }
        } else {
            // No per-keyboard override found, return global config as-is
            self.clone()
        }
    }

    /// Save only the `enabled_keyboards` field, with optional comments for each pattern,
    /// preserving the rest of the file
    #[allow(clippy::missing_errors_doc)]
    pub fn save_enabled_keyboards_only_with_comments(
        &self,
        path: &std::path::Path,
        comments: Option<&std::collections::HashMap<String, String>>,
    ) -> anyhow::Result<()> {
        // Read the original file
        let content = std::fs::read_to_string(path)?;

        // Find the enabled_keyboards field
        let start_marker = "enabled_keyboards:";

        if let Some(start_pos) = content.find(start_marker) {
            // Find where the field starts (after the colon)
            let field_start = start_pos + start_marker.len();

            // Find the end of this field (next field or closing paren)
            let remaining = &content[field_start..];

            // Find the end by looking for comma at the end of the value
            let mut end_pos = field_start;
            let mut depth = 0;
            let mut in_string = false;
            let mut found_value_start = false;

            for (i, ch) in remaining.char_indices() {
                match ch {
                    '"' if i == 0
                        || remaining.as_bytes().get(i.wrapping_sub(1)) != Some(&b'\\') =>
                    {
                        in_string = !in_string;
                    }
                    '[' if !in_string => {
                        depth += 1;
                        found_value_start = true;
                    }
                    ']' if !in_string => {
                        depth -= 1;
                        if depth == 0 && found_value_start {
                            // Found the end of the array
                            end_pos = field_start + i + 1;
                            break;
                        }
                    }
                    'N' if !in_string
                        && !found_value_start
                        && remaining[i..].starts_with("None") =>
                    {
                        end_pos = field_start + i + 4;
                        break;
                    }
                    'S' if !in_string
                        && !found_value_start
                        && remaining[i..].starts_with("Some") =>
                    {
                        found_value_start = true;
                    }
                    '(' if !in_string && found_value_start => depth += 1,
                    ')' if !in_string && found_value_start => {
                        depth -= 1;
                        if depth == 0 {
                            end_pos = field_start + i + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if end_pos == field_start {
                // Couldn't parse, fall back to full save
                return self.save(path);
            }

            // Generate the new value (normalize to handle legacy Some* variants)
            let new_value = match self.enabled_keyboards.normalize() {
                EnabledKeyboards::ExplicitNone | EnabledKeyboards::SomeNone => " None".to_string(),
                EnabledKeyboards::List(keyboards) | EnabledKeyboards::SomeList(keyboards) => {
                    if keyboards.is_empty() {
                        " []".to_string()
                    } else {
                        let mut result = " [\n".to_string();
                        for kbd in keyboards {
                            match kbd {
                                EnabledKeyboardEntry::Bare(ref pattern) => {
                                    let comment = comments
                                        .and_then(|c| c.get(pattern))
                                        .map(|name| format!(" // {}", name))
                                        .unwrap_or_default();
                                    result.push_str(&format!(
                                        "        \"{}\",{}\n",
                                        pattern, comment
                                    ));
                                }
                                EnabledKeyboardEntry::Explicit(ref pattern, action) => {
                                    let action_str = match action {
                                        EnableDisable::Enable => "Enable",
                                        EnableDisable::Disable => "Disable",
                                    };
                                    let comment = comments
                                        .and_then(|c| c.get(pattern))
                                        .map(|name| format!(" // {}", name))
                                        .unwrap_or_default();
                                    result.push_str(&format!(
                                        "        \"{}\": {},{}\n",
                                        pattern, action_str, comment
                                    ));
                                }
                            }
                        }
                        result.push_str("    ]");
                        result
                    }
                }
            };
            let new_content = format!(
                "{}{}{}",
                &content[..field_start],
                new_value,
                &content[end_pos..]
            );

            // Write it back
            std::fs::write(path, new_content)?;
            Ok(())
        } else {
            // enabled_keyboards field not found, fall back to full save
            self.save(path)
        }
    }

    /// Check the config, rule by rule: everything the daemon's reload and `keymux validate`
    /// agree on. `dictionaries` says where a steno layer's relative and `~/` dictionary paths
    /// resolve from, so missing files can be warned about; without it that warning is skipped,
    /// which is all the daemon needs since its reload only ever acts on errors.
    #[must_use]
    pub fn validate(&self, dictionaries: Option<DictionaryRoots<'_>>) -> Report {
        Report {
            checks: vec![
                self.check_socd(),
                self.check_timing(),
                self.check_layer_references(),
                self.check_keyboard_groups(),
                self.check_steno_layers(dictionaries),
                self.check_overlay(),
                self.check_plover_hid(),
                self.check_lykboard(),
            ],
        }
    }

    /// The errors alone, as one `Err` naming them all: for the daemon's reload.
    pub fn validate_silent(&self) -> Result<()> {
        self.validate(None).into_result()
    }

    /// Every remap table a key can be found in: the global ones, then each keyboard's own.
    fn remap_tables(&self) -> impl Iterator<Item = &HashMap<KeyCode, KeyAction>> {
        let global = std::iter::once(&self.remaps)
            .chain(self.layers.values().map(|layer| &layer.remaps))
            .chain(std::iter::once(&self.game_mode.remaps));
        let per_keyboard = self.per_keyboard_overrides.values().flat_map(|keyboard| {
            keyboard
                .remaps
                .iter()
                .chain(
                    keyboard
                        .layers
                        .iter()
                        .flat_map(|layers| layers.values().map(|layer| &layer.remaps)),
                )
                .chain(keyboard.game_mode.iter().map(|game| &game.remaps))
        });
        global.chain(per_keyboard)
    }

    fn check_socd(&self) -> Check {
        let mut check = Check::new("SOCD pairs");
        let mut pairs: HashMap<KeyCode, KeyCode> = HashMap::new();
        for remaps in self.remap_tables() {
            for (key, action) in remaps {
                let KeyAction::SOCD(this, opposing) = action else {
                    continue;
                };
                let KeyAction::Key(this_key) = this.as_ref() else {
                    continue;
                };
                if key != this_key {
                    check.warnings.push(format!(
                        "SOCD key mismatch: {key:?} maps to SOCD({this_key:?}, ...)"
                    ));
                }
                for other in opposing {
                    if let KeyAction::Key(other_key) = other.as_ref() {
                        pairs.insert(*this_key, *other_key);
                    }
                }
            }
        }
        let mut sorted: Vec<(KeyCode, KeyCode)> = pairs.iter().map(|(&a, &b)| (a, b)).collect();
        sorted.sort_by_key(|&(key, _)| key.code());
        let mut checked = HashSet::new();
        for (key, other) in sorted {
            if checked.contains(&key) {
                continue;
            }
            match pairs.get(&other) {
                Some(&back) => {
                    if back != key {
                        check.errors.push(format!(
                            "SOCD pair asymmetric: {key:?} → {other:?}, but {other:?} → {back:?}"
                        ));
                    }
                    checked.insert(key);
                    checked.insert(other);
                }
                None => check.errors.push(format!(
                    "SOCD missing reverse pair: {key:?} → {other:?}, but {other:?} not defined"
                )),
            }
        }
        check.summary = format!("{} pairs", pairs.len() / 2);
        check
    }

    fn check_timing(&self) -> Check {
        let mut check = Check::new("timing settings");
        let mut settings: Vec<(String, u64)> = vec![
            ("tapping_term_ms".to_string(), self.tapping_term_ms.into()),
            (
                "mt_config.double_tap_window_ms".to_string(),
                self.mt_config.double_tap_window_ms.into(),
            ),
        ];
        for (id, keyboard) in &self.per_keyboard_overrides {
            if let Some(term) = keyboard.tapping_term_ms {
                settings.push((format!("keyboard \"{id}\": tapping_term_ms"), term.into()));
            }
            if let Some(mt) = &keyboard.mt_config {
                settings.push((
                    format!("keyboard \"{id}\": mt_config.double_tap_window_ms"),
                    u64::from(
                        mt.double_tap_window_ms
                            .unwrap_or(self.mt_config.double_tap_window_ms),
                    ),
                ));
            }
        }
        for (name, value) in settings {
            if value == 0 || value > 1000 {
                check
                    .errors
                    .push(format!("{name} out of reasonable range (0-1000): {value}"));
            }
        }
        check
    }

    fn check_layer_references(&self) -> Check {
        let mut check = Check::new("layer references");
        let referenced = |remaps: &[&HashMap<KeyCode, KeyAction>], default: Option<&Layer>| {
            let mut names = Vec::new();
            for table in remaps {
                for action in table.values() {
                    action.layer_refs(&mut names);
                }
            }
            names.extend(default.map(|layer| layer.0.clone()));
            names.sort();
            names.dedup();
            names
        };
        let defined = |name: &str, own: Option<&HashMap<Layer, LayerConfig>>| {
            name == "base"
                || self.layers.contains_key(&Layer(name.to_string()))
                || own.is_some_and(|layers| layers.contains_key(&Layer(name.to_string())))
        };
        let global: Vec<&HashMap<KeyCode, KeyAction>> = std::iter::once(&self.remaps)
            .chain(self.layers.values().map(|layer| &layer.remaps))
            .collect();
        for name in referenced(&global, self.default_layer.as_ref()) {
            if !defined(&name, None) {
                check
                    .errors
                    .push(format!("Referenced layer not defined: \"{name}\""));
            }
        }
        for (id, keyboard) in &self.per_keyboard_overrides {
            let own: Vec<&HashMap<KeyCode, KeyAction>> = keyboard
                .remaps
                .iter()
                .chain(
                    keyboard
                        .layers
                        .iter()
                        .flat_map(|layers| layers.values().map(|layer| &layer.remaps)),
                )
                .collect();
            for name in referenced(&own, keyboard.default_layer.as_ref()) {
                if !defined(&name, keyboard.layers.as_ref()) {
                    check.errors.push(format!(
                        "keyboard \"{id}\": referenced layer not defined: \"{name}\""
                    ));
                }
            }
        }
        check.summary = format!("{} layers", self.layers.len());
        check
    }

    fn check_keyboard_groups(&self) -> Check {
        let mut check = Check::new("keyboard groups");
        let named: Vec<(&String, &Vec<String>)> = self.keyboard_groups.iter().collect();
        for (name, members) in &named {
            if name.is_empty() || name.contains(['*', '@', ':']) {
                check.errors.push(format!(
                    "keyboard group \"{name}\": a name must be non-empty and have no '*', '@' or ':' (it would read as a hardware id)"
                ));
            }
            if members.is_empty() {
                check
                    .errors
                    .push(format!("keyboard group \"{name}\" has no members"));
            }
            if members.iter().any(String::is_empty) {
                check.errors.push(format!(
                    "keyboard group \"{name}\" has an empty member pattern"
                ));
            }
        }
        // A keyboard belongs to at most one group. Which keyboards exist is not known here, so
        // two patterns clash when one could name whatever the other names: equal, or one inside
        // the other ("046d" and "046d:c52b")
        for (i, (first, first_members)) in named.iter().enumerate() {
            for (second, second_members) in &named[i + 1..] {
                for a in *first_members {
                    for b in *second_members {
                        if a == b
                            || a == "*"
                            || b == "*"
                            || a.contains(b.as_str())
                            || b.contains(a.as_str())
                        {
                            check.errors.push(format!(
                                "keyboard groups \"{first}\" and \"{second}\" overlap: \"{a}\" and \"{b}\" can name the same keyboard (a keyboard belongs to at most one group)"
                            ));
                        }
                    }
                }
            }
        }
        check.summary = format!("{} groups", named.len());
        check
    }

    /// The member patterns of every group that name none of `keyboards` (id, name, event file).
    /// Keyboards come and go, so this is for a warning, never an error.
    #[must_use]
    pub fn unmatched_group_members(
        &self,
        keyboards: &[(String, String, Option<String>)],
    ) -> Vec<(String, String)> {
        let mut unmatched = Vec::new();
        for (group, members) in &self.keyboard_groups {
            for pattern in members {
                let found = pattern == "*"
                    || keyboards.iter().any(|(id, name, event)| {
                        pattern_matches(pattern, id, Some(name), event.as_deref())
                    });
                if !found {
                    unmatched.push((group.clone(), pattern.clone()));
                }
            }
        }
        unmatched
    }

    fn check_steno_layers(&self, dictionaries: Option<DictionaryRoots<'_>>) -> Check {
        use crate::steno::layout::{preset, Layout};
        let mut check = Check::new("steno layers");
        let mut count = 0;
        let own_layers = self
            .per_keyboard_overrides
            .iter()
            .filter_map(|(id, keyboard)| {
                keyboard
                    .layers
                    .as_ref()
                    .map(|layers| (Some(id.as_str()), layers))
            });
        for (keyboard, layers) in std::iter::once((None, &self.layers)).chain(own_layers) {
            for (layer, config) in layers {
                let LayerKind::Steno(steno) = &config.kind else {
                    continue;
                };
                count += 1;
                let name = keyboard.map_or_else(
                    || format!("steno layer \"{}\"", layer.0),
                    |id| format!("steno layer \"{}\" (keyboard \"{id}\")", layer.0),
                );
                let key_map = Layout::plover_with_joins(&steno.extra_keys, &steno.join_keys)
                    .and_then(|layout| {
                        preset(&steno.layout)
                            .map_err(|e| vec![e])
                            .and_then(|preset| {
                                layout.build_key_map(&preset, &steno.layout_overrides)
                            })
                    });
                if let Err(problems) = key_map {
                    check.errors.extend(
                        problems
                            .into_iter()
                            .map(|problem| format!("{name}: {problem}")),
                    );
                }
                if steno.translation_timeout_ms.is_some() {
                    check.warnings.push(format!(
                        "{name}: translation_timeout_ms is no longer used and can be removed"
                    ));
                }
                let Some(roots) = dictionaries else {
                    continue;
                };
                for raw in &steno.dictionaries {
                    let path = crate::steno::engine::resolve_dictionary_path(
                        raw,
                        roots.config_dir,
                        roots.home,
                    );
                    if !path.exists() {
                        // Not fatal: the layer loads without this dictionary
                        check
                            .warnings
                            .push(format!("{name}: dictionary not found: {}", path.display()));
                    }
                }
            }
        }
        check.summary = format!("{count} steno layers");
        check
    }

    /// The overlay's own copy of the extra keys is itself a valid layout, and each placement
    /// in `overlay_overrides` names an extra key and a standard key to draw it over.
    /// `plover_hid`: its layer is a steno layer, and its keys are machine keys onto keys that
    /// layer has. Checked when it is enabled or says anything at all.
    /// The `lykboard` block: its outline was checked when the config was read; here, that the
    /// text the board gets can be made, and what the owner may have meant to write.
    fn check_lykboard(&self) -> Check {
        let mut check = Check::new("lykboard");
        let Some(block) = &self.lykboard else {
            check.summary = "no block: a lykboard's settings are left as they are".to_string();
            return check;
        };
        if let Err(e) = block.board_text(self) {
            check.errors.push(format!("lykboard: {e}"));
            return check;
        }
        check.warnings.extend(block.warnings(self));
        let options = &block.options;
        if let Some(tools) = &options.tools {
            let home = dirs::home_dir().unwrap_or_default();
            let dir = crate::lykboard::tools::expand_home(tools, &home);
            if !dir.is_dir() {
                check.warnings.push(format!(
                    "lykboard keymux.tools: {} is not a folder",
                    dir.display()
                ));
            }
        }
        check.summary = format!(
            "settings sync {}, dictionary sync {}{}",
            if options.settings { "on" } else { "off" },
            if options.dictionary { "on" } else { "off" },
            if options.fill_from_keymux {
                ", shared fields from keymux"
            } else {
                ""
            }
        );
        check
    }

    fn check_plover_hid(&self) -> Check {
        let mut check = Check::new("Plover HID");
        let plover_hid = &self.plover_hid;
        if *plover_hid == PloverHidConfig::default() {
            check.summary = "off".to_string();
            return check;
        }
        let Some((layer, _, steno)) = self.plover_hid_layer() else {
            check.errors.push(plover_hid.layer.as_ref().map_or_else(
                || "plover_hid: there is no steno layer for its strokes to go to".to_string(),
                |layer| {
                    format!(
                        "plover_hid.layer: \"{}\" is not a steno layer of the global config",
                        layer.0
                    )
                },
            ));
            return check;
        };
        let steno_layers = self
            .layers
            .values()
            .filter(|config| matches!(config.kind, LayerKind::Steno(_)))
            .count();
        if plover_hid.enabled && plover_hid.layer.is_none() && steno_layers > 1 {
            check.warnings.push(format!(
                "plover_hid: no layer is named, so \"{}\" (the first steno layer by name) is used",
                layer.0
            ));
        }
        // A layer whose own layout is wrong is the steno layers check's error, not this one's
        if let Ok(layout) =
            crate::steno::layout::Layout::plover_with_joins(&steno.extra_keys, &steno.join_keys)
        {
            if let Err(problems) = crate::plover_hid::KeyMap::new(&layout, &plover_hid.keys) {
                check.errors.extend(problems);
            }
        }
        check.summary = format!(
            "{}, strokes to layer \"{}\"",
            if plover_hid.enabled { "on" } else { "off" },
            layer.0
        );
        check
    }

    fn check_overlay(&self) -> Check {
        let mut check = Check::new("overlay");
        let overlay = &self.overlay;
        match crate::steno::layout::Layout::plover_with(&overlay.extra_keys) {
            Err(problems) => check.errors.extend(
                problems
                    .into_iter()
                    .map(|problem| format!("overlay: {problem}")),
            ),
            Ok(layout) => {
                let mut probe = layout.clone();
                for (name, group) in &overlay.key_groups {
                    if let Err(problem) = probe.set_key_group(name, *group) {
                        check
                            .warnings
                            .push(format!("overlay: {problem}, so it does nothing"));
                    }
                }
                #[cfg(feature = "overlay")]
                check.errors.extend(
                    crate::overlay::merge::problems(overlay, &layout)
                        .into_iter()
                        .map(|problem| format!("overlay: {problem}")),
                );
                for key in overlay.extra_colors.keys() {
                    let mut chars = key.chars();
                    let extra = matches!((chars.next(), chars.next()), (Some(ch), None) if overlay.extra_keys.contains(&ch));
                    if !extra {
                        check.warnings.push(format!(
                            "overlay: extra_colors entry \"{key}\" names no extra key, so it does nothing"
                        ));
                    }
                }
                let number_slot = layout.number_slot();
                let number_key = layout
                    .key_at(number_slot)
                    .map(|k| k.char.to_string())
                    .unwrap_or_default();
                for (key, placement) in &overlay.overlay_overrides {
                    if *key == number_key {
                        check
                            .warnings
                            .extend(number_override_problem(overlay, &layout, key, placement));
                        continue;
                    }
                    let mut chars = key.chars();
                    let extra = matches!((chars.next(), chars.next()), (Some(ch), None) if overlay.extra_keys.contains(&ch));
                    if !extra {
                        check.warnings.push(format!(
                            "overlay: override for \"{key}\" names no extra key, so it does nothing"
                        ));
                    }
                    if let OverlayPlacement::Below(slot) = placement {
                        if let Some(problem) = below_problem(overlay, &layout, key, slot) {
                            check.warnings.push(problem);
                        }
                        continue;
                    }
                    let (OverlayPlacement::SplitKey { slot, .. }
                    | OverlayPlacement::ColumnBefore(slot)
                    | OverlayPlacement::ColumnAfter(slot)) = placement
                    else {
                        continue;
                    };
                    // The `#` bar spans every column, so a column can't go beside it
                    let column = !matches!(placement, OverlayPlacement::SplitKey { .. });
                    let standard = layout.slot_by_name(slot).is_some()
                        && !overlay.extra_keys.iter().any(|ch| ch.to_string() == *slot)
                        && !(column && slot == "#");
                    if !standard {
                        check.warnings.push(format!(
                            "overlay: \"{key}\" is placed on \"{slot}\", which is no standard key there, so it draws as a badge"
                        ));
                    }
                }
            }
        }
        check.summary = format!("{} extra keys", overlay.extra_keys.len());
        check
    }
}

/// What is wrong with an extra key's `Below(slot)` placement, if anything: `slot` must be a
/// standard key (not `#`, not an extra key) with a free spot in the thumb row under it (see
/// [`crate::overlay::geometry::below_free`]); otherwise the key draws as a badge.
fn below_problem(
    overlay: &OverlayConfig,
    layout: &crate::steno::layout::Layout,
    key: &str,
    slot: &str,
) -> Option<String> {
    let index = layout
        .slot_by_name(slot)
        .filter(|&idx| idx < layout.number_slot())
        .filter(|_| !overlay.extra_keys.iter().any(|ch| ch.to_string() == *slot));
    let Some(index) = index else {
        return Some(format!(
            "overlay: \"{key}\" is placed on \"{slot}\", which is no standard key there, so it draws as a badge"
        ));
    };
    #[cfg(feature = "overlay")]
    if !crate::overlay::geometry::below_free(index) {
        return Some(format!(
            "overlay: \"{key}\" is placed below \"{slot}\", which has no free spot in the thumb row under it, so it draws as a badge"
        ));
    }
    #[cfg(not(feature = "overlay"))]
    let _ = index;
    None
}

/// What is wrong with the number key's own `overlay_overrides` entry (`"#"`), if anything. It
/// takes only `Badge` (the bar, the default) or `SplitKey` over a standard key other than itself
/// that no extra key is already split over; anything else draws the bar.
fn number_override_problem(
    overlay: &OverlayConfig,
    layout: &crate::steno::layout::Layout,
    key: &str,
    placement: &OverlayPlacement,
) -> Option<String> {
    let number_slot = layout.number_slot();
    match placement {
        OverlayPlacement::Badge => None,
        OverlayPlacement::ColumnBefore(_)
        | OverlayPlacement::ColumnAfter(_)
        | OverlayPlacement::Below(_) => Some(format!(
            "overlay: \"{key}\" is the number key, which takes only SplitKey, so it draws as the bar"
        )),
        OverlayPlacement::SplitKey { slot, .. } => {
            if layout.slot_by_name(slot).is_none_or(|idx| idx >= number_slot) {
                return Some(format!(
                    "overlay: \"{key}\" is placed on \"{slot}\", which is no standard key there besides the number key, so it draws as the bar"
                ));
            }
            let shared = overlay.overlay_overrides.iter().find(|(other, placement)| {
                *other != key
                    && matches!(placement, OverlayPlacement::SplitKey { slot: s, .. } if s == slot || s == key)
                    && other.chars().count() == 1
                    && other.chars().all(|ch| overlay.extra_keys.contains(&ch))
            });
            shared.map(|(other, _)| format!(
                "overlay: \"{other}\" is also split over \"{slot}\" or over \"{key}\" itself, so \"{key}\" draws as the bar"
            ))
        }
    }
}

/// Where a steno layer's dictionary paths resolve from, so [`Config::validate`] can look for
/// the files: the config's own directory, and the user's home for `~/`.
#[derive(Debug, Clone, Copy)]
pub struct DictionaryRoots<'a> {
    pub config_dir: &'a Path,
    pub home: Option<&'a Path>,
}

/// What validating a config found, check by check. `keymux validate` shows every check; the
/// daemon's reload only asks whether there were errors.
#[derive(Debug)]
pub struct Report {
    pub checks: Vec<Check>,
}

/// One rule checked. It passed if it found no errors, whatever it warns about.
#[derive(Debug)]
pub struct Check {
    /// What was checked, as `keymux validate` lists it
    pub name: &'static str,
    /// What was looked at, shown when the check passed: "3 pairs"
    pub summary: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl Check {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            summary: String::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

impl Report {
    pub fn errors(&self) -> impl Iterator<Item = &str> {
        self.checks
            .iter()
            .flat_map(|check| check.errors.iter().map(String::as_str))
    }

    pub fn warnings(&self) -> impl Iterator<Item = &str> {
        self.checks
            .iter()
            .flat_map(|check| check.warnings.iter().map(String::as_str))
    }

    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.checks.iter().all(|check| check.errors.is_empty())
    }

    /// `Err` naming every error, for a caller that only needs to know the config can't be used.
    pub fn into_result(self) -> Result<()> {
        if self.is_ok() {
            return Ok(());
        }
        let errors: Vec<&str> = self.errors().collect();
        Err(anyhow::anyhow!(
            "Config validation failed: {}",
            errors.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Config {
        ron::from_str(text).unwrap()
    }

    #[test]
    fn unicode_output_defaults_to_auto_and_reads_each_choice() {
        assert_eq!(parse("()").unicode_output, UnicodeOutput::Auto);
        for (text, mode) in [
            ("Auto", UnicodeOutput::Auto),
            ("Wayland", UnicodeOutput::Wayland),
            ("CtrlShiftU", UnicodeOutput::CtrlShiftU),
            ("Off", UnicodeOutput::Off),
        ] {
            let config = parse(&format!("(unicode_output: {text})"));
            assert_eq!(config.unicode_output, mode);
            // A keyboard's own config keeps it, whether it inherits the global one or not
            let alone = parse(&format!(
                "(unicode_output: {text}, per_keyboard_inherits_global_layout: false, \
                 per_keyboard_overrides: {{\"kb\": ()}})"
            ));
            assert_eq!(alone.for_keyboard("kb").unicode_output, mode);
        }
    }

    #[test]
    fn a_bad_override_on_a_keyboards_own_steno_layer_is_reported_by_both_paths() {
        let config = parse(
            r#"(
            per_keyboard_overrides: {
                "16c0:27db": (layers: Some({
                    "steno": (kind: Steno((layout_overrides: { "Q-": Key(KC_Q) }))),
                })),
            },
        )"#,
        );
        let report = config.validate(None);
        let steno = report
            .checks
            .iter()
            .find(|check| check.name == "steno layers")
            .unwrap();
        assert_eq!(steno.errors.len(), 1, "{:?}", steno.errors);
        let error = &steno.errors[0];
        assert!(
            error.starts_with("steno layer \"steno\" (keyboard \"16c0:27db\"): "),
            "{error}"
        );
        assert!(error.contains("unknown steno key \"Q-\""), "{error}");
        // The daemon's reload sees the same thing the CLI shows
        let silent = config.validate_silent().unwrap_err().to_string();
        assert!(silent.contains(error.as_str()), "{silent}");
    }

    fn plover_hid_check(config: &Config) -> Check {
        config
            .validate(None)
            .checks
            .into_iter()
            .find(|check| check.name == "Plover HID")
            .unwrap()
    }

    #[test]
    fn plover_hid_is_off_unless_enabled() {
        let config = parse("()");
        assert_eq!(config.plover_hid, PloverHidConfig::default());
        assert!(!config.plover_hid.enabled);
        assert_eq!(plover_hid_check(&config).summary, "off");
        assert!(config.validate(None).is_ok());
    }

    #[test]
    fn plover_hid_reads_its_layer_and_keys() {
        let config = parse(
            r#"(
            layers: {
                "steno": (kind: Steno((extra_keys: ['+'], join_keys: ['+']))),
                "nav": (),
            },
            plover_hid: (enabled: true, layer: Some("steno"), keys: { "X1": "+", "X2": "+" }),
        )"#,
        );
        assert!(config.plover_hid.enabled);
        assert_eq!(config.plover_hid.keys["X1"], "+");
        let (layer, _, steno) = config.plover_hid_layer().unwrap();
        assert_eq!(layer.0, "steno");
        assert_eq!(steno.extra_keys, vec!['+']);
        let check = plover_hid_check(&config);
        assert!(check.errors.is_empty(), "{:?}", check.errors);
        assert_eq!(check.summary, "on, strokes to layer \"steno\"");
        // A keyboard's own config, inheriting or not, keeps it: it is not the keyboard's
        let alone = parse(
            r#"(plover_hid: (enabled: true), per_keyboard_inherits_global_layout: false,
                per_keyboard_overrides: {"kb": ()})"#,
        );
        assert!(alone.for_keyboard("kb").plover_hid.enabled);
    }

    #[test]
    fn plover_hid_takes_the_first_steno_layer_by_name_when_none_is_named() {
        let config = parse(
            r#"(
            layers: { "zeta": (kind: Steno(())), "alpha": (kind: Steno(())), "nav": () },
            plover_hid: (enabled: true),
        )"#,
        );
        assert_eq!(config.plover_hid_layer().unwrap().0 .0, "alpha");
        let check = plover_hid_check(&config);
        assert!(check.errors.is_empty(), "{:?}", check.errors);
        assert_eq!(check.warnings.len(), 1, "{:?}", check.warnings);
    }

    #[test]
    fn plover_hid_with_no_steno_layer_or_a_wrong_key_is_an_error() {
        let none = parse(r#"(layers: { "nav": () }, plover_hid: (enabled: true))"#);
        assert!(none.plover_hid_layer().is_none());
        assert_eq!(plover_hid_check(&none).errors.len(), 1);
        let remap = parse(
            r#"(layers: { "nav": (), "steno": (kind: Steno(())) },
                plover_hid: (enabled: true, layer: Some("nav")))"#,
        );
        let errors = plover_hid_check(&remap).errors;
        assert!(
            errors[0].contains("\"nav\" is not a steno layer"),
            "{errors:?}"
        );
        // "+" is no key of a layer without extra keys, and Y1 no machine key
        let keys = parse(
            r#"(layers: { "steno": (kind: Steno(())) },
                plover_hid: (enabled: true, keys: { "X1": "+", "Y1": "S-" }))"#,
        );
        let errors = plover_hid_check(&keys).errors;
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(keys.validate_silent().is_err());
    }

    #[test]
    fn a_removed_skew_option_in_an_old_config_is_ignored() {
        let old =
            parse(r#"(layers: { "steno": (kind: Steno((skew: (delay_ms: 8, half: Left)))) })"#);
        assert!(matches!(
            old.layers[&Layer::new("steno")].kind,
            LayerKind::Steno(_)
        ));
        assert!(old.validate(None).is_ok());
    }

    #[test]
    fn a_join_key_that_is_not_an_extra_key_is_reported_by_check() {
        let bad =
            parse(r#"(layers: { "steno": (kind: Steno((extra_keys: ['+'], join_keys: ['~']))) })"#);
        let report = bad.validate(None);
        let errors: Vec<&str> = report.errors().collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("steno layer \"steno\"") && errors[0].contains("join_keys"),
            "{errors:?}"
        );
        let good =
            parse(r#"(layers: { "steno": (kind: Steno((extra_keys: ['+'], join_keys: ['+']))) })"#);
        assert!(good.validate(None).is_ok());
    }

    #[test]
    fn an_overlay_placement_on_a_key_that_is_not_there_is_a_warning_not_an_error() {
        let config = parse(
            r#"(overlay: (
                extra_keys: ['+'],
                overlay_overrides: {
                    "+": SplitKey(slot: "Q-", half: Top),
                    "^": Badge,
                },
            ))"#,
        );
        let report = config.validate(None);
        assert!(report.is_ok(), "{:?}", report.errors().collect::<Vec<_>>());
        let warnings: Vec<&str> = report.warnings().collect();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            warnings.iter().any(|w| w.contains("\"Q-\"")),
            "{warnings:?}"
        );
        assert!(warnings.iter().any(|w| w.contains("\"^\"")), "{warnings:?}");
    }

    #[test]
    fn the_left_index_join_key_config_parses_and_checks() {
        let config = parse(
            r#"(
                layers: { "steno": (kind: Steno((
                    extra_keys: ['+'],
                    layout_overrides: {
                        "*": Key(KC_Y),
                        "+": Key(KC_T),
                        "+|G": Key(KC_G),
                    },
                ))) },
                overlay: (
                    extra_keys: ['+'],
                    overlay_overrides: { "+": ColumnBefore("*") },
                ),
            )"#,
        );
        let report = config.validate(None);
        assert!(report.is_ok(), "{:?}", report.errors().collect::<Vec<_>>());
        assert_eq!(report.warnings().count(), 0);
        assert_eq!(
            config.overlay.overlay_overrides["+"],
            OverlayPlacement::ColumnBefore("*".to_string())
        );
    }

    #[test]
    fn a_weak_vowel_key_below_s_config_parses_and_checks() {
        let config = parse(
            r##"(
                layers: { "steno": (kind: Steno((
                    extra_keys: ['+', '\''],
                    layout_overrides: {
                        "+": Key(KC_T),
                        "+|G": Key(KC_G),
                        "'": Key(KC_Z),
                        "*": Key(KC_Y),
                        "#|Q": Key(KC_Q),
                    },
                ))) },
                overlay: (
                    extra_keys: ['+', '\''],
                    overlay_overrides: {
                        "+": ColumnBefore("*"),
                        "#": SplitKey(slot: "S-", half: Top),
                        "'": Below("S-"),
                    },
                ),
            )"##,
        );
        let report = config.validate(None);
        assert!(report.is_ok(), "{:?}", report.errors().collect::<Vec<_>>());
        assert_eq!(
            report.warnings().count(),
            0,
            "{:?}",
            report.warnings().collect::<Vec<_>>()
        );
        assert_eq!(
            config.overlay.overlay_overrides["'"],
            OverlayPlacement::Below("S-".to_string())
        );
        let LayerKind::Steno(steno) = &config.layers.values().next().unwrap().kind else {
            panic!("a steno layer")
        };
        let layout =
            crate::steno::layout::Layout::plover_with_joins(&steno.extra_keys, &steno.join_keys)
                .unwrap();
        let map = layout
            .build_key_map(
                &crate::steno::layout::preset("qwerty").unwrap(),
                &steno.layout_overrides,
            )
            .unwrap();
        assert_eq!(
            map[&KeyCode::KC_Z],
            1 << 24,
            "the second extra key is bit 24"
        );
        assert_eq!(map[&KeyCode::KC_T], 1 << 23);
        assert_eq!(layout.slot_by_name("'"), Some(24));
        let strokes = layout.parse_strokes("'TABG/+-S").unwrap();
        assert_eq!(strokes[0] & (1 << 24), 1 << 24);
        assert_eq!(strokes[1] & (1 << 23), 1 << 23);
        assert_eq!(layout.render_strokes(&strokes), "'TABG/+-S");
        // Plover's notation: `'TAK` is lyk's short form, raw it is `'TABG`
        assert_eq!(layout.parse_strokes("'TAK"), None);
    }

    #[test]
    fn a_below_placement_it_cannot_take_is_a_warning() {
        for (slot, why) in [
            ("P-", "thumb row"),
            ("A-", "thumb row"),
            ("*", "thumb row"),
            ("#", "no standard key"),
            ("+", "no standard key"),
            ("NOPE", "no standard key"),
        ] {
            let config = parse(&format!(
                r#"(overlay: (extra_keys: ['+', '^'], overlay_overrides: {{ "^": Below("{slot}") }}))"#
            ));
            let report = config.validate(None);
            assert!(report.is_ok(), "{slot}");
            let warnings: Vec<&str> = report.warnings().collect();
            assert!(
                warnings.len() == 1 && warnings[0].contains(why) && warnings[0].contains("badge"),
                "{slot}: {warnings:?}"
            );
        }
        let number = parse(r##"(overlay: (overlay_overrides: { "#": Below("S-") }))"##);
        let report = number.validate(None);
        let warnings: Vec<&str> = report.warnings().collect();
        assert!(
            warnings.len() == 1 && warnings[0].contains("bar"),
            "{warnings:?}"
        );
    }

    #[test]
    fn a_layout_alias_that_clashes_is_an_error_in_check() {
        let config = parse(
            r#"(layers: { "steno": (kind: Steno((
                extra_keys: ['+'],
                layout_overrides: { "+": Key(KC_T), "+|G": Key(KC_G), "S-|G": Key(KC_G) },
            ))) })"#,
        );
        let report = config.validate(None);
        let errors: Vec<&str> = report.errors().collect();
        assert!(
            errors
                .iter()
                .any(|e| e.contains("KC_G") && e.contains("used by both")),
            "{errors:?}"
        );
    }

    #[test]
    fn a_column_placement_on_no_standard_key_is_a_warning() {
        let config = parse(
            r##"(overlay: (
                extra_keys: ['+', '^'],
                overlay_overrides: { "+": ColumnBefore("#"), "^": ColumnAfter("NOPE") },
            ))"##,
        );
        let report = config.validate(None);
        assert!(report.is_ok());
        assert_eq!(
            report.warnings().count(),
            2,
            "{:?}",
            report.warnings().collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_number_key_split_over_s_is_accepted_beside_a_join_column() {
        let config = parse(
            r##"(overlay: (
                extra_keys: ['+'],
                overlay_overrides: { "+": ColumnBefore("*"), "#": SplitKey(slot: "S-", half: Top) },
            ))"##,
        );
        let report = config.validate(None);
        assert!(report.is_ok());
        assert_eq!(
            report.warnings().count(),
            0,
            "{:?}",
            report.warnings().collect::<Vec<_>>()
        );
        assert_eq!(
            config.overlay.overlay_overrides["#"],
            OverlayPlacement::SplitKey {
                slot: "S-".to_string(),
                half: Half::Top
            }
        );
    }

    #[test]
    fn a_number_key_placement_it_cannot_take_is_a_warning() {
        for overrides in [
            r##"{ "#": SplitKey(slot: "#", half: Top) }"##,
            r##"{ "#": SplitKey(slot: "+", half: Top) }"##,
            r##"{ "#": SplitKey(slot: "NOPE", half: Top) }"##,
            r##"{ "#": ColumnBefore("*") }"##,
            r##"{ "#": ColumnAfter("S-") }"##,
            r##"{ "#": SplitKey(slot: "S-", half: Top), "+": SplitKey(slot: "S-", half: Bottom) }"##,
            r##"{ "#": SplitKey(slot: "S-", half: Top), "+": SplitKey(slot: "#", half: Top) }"##,
        ] {
            let config = parse(&format!(
                "(overlay: (extra_keys: ['+'], overlay_overrides: {overrides}))"
            ));
            let report = config.validate(None);
            assert!(report.is_ok(), "{overrides}");
            let warnings: Vec<&str> = report.warnings().collect();
            assert!(
                warnings
                    .iter()
                    .any(|w| w.contains("\"#\"") && w.contains("bar")),
                "{overrides}: {warnings:?}"
            );
        }
        // The default, spelled out, is fine
        let config = parse(r##"(overlay: (overlay_overrides: { "#": Badge }))"##);
        assert_eq!(config.validate(None).warnings().count(), 0);
    }

    #[cfg(feature = "overlay")]
    #[test]
    fn key_merges_parse_with_the_optional_fields_left_out_and_bad_ones_are_errors() {
        let config = parse(
            r#"(overlay: (
                merge_defaults: false,
                merges: [
                    (keys: ["T-", "P-", "H-"], label: Some("N")),
                    (keys: ["A-", "O-"]),
                    (keys: ["T-", "K-"], enabled: false),
                ],
            ))"#,
        );
        assert_eq!(config.overlay.merges.len(), 3);
        assert_eq!(config.overlay.merges[1].label, None);
        assert!(config.overlay.merges[1].enabled);
        assert!(!config.overlay.merges[2].enabled);
        assert!(config.overlay.merge_keys, "on unless switched off");
        let report = config.validate(None);
        assert!(report.is_ok(), "{:?}", report.errors().collect::<Vec<_>>());
        // Keys that are not next to each other, or no key at all: errors, in plain words
        let bad = parse(r#"(overlay: (merges: [(keys: ["T-", "-T"]), (keys: ["Q-", "T-"])]))"#);
        let report = bad.validate(None);
        let errors: Vec<&str> = report.errors().collect();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("next to each other")));
        assert!(errors.iter().any(|e| e.contains("no steno key")));
    }

    #[test]
    fn a_priority_that_is_the_default_written_out_does_not_change_how_a_config_behaves() {
        let left_out = parse(r#"(layers: { "nav": (kind: Remap, remaps: {}) })"#);
        let written = parse(r#"(layers: { "nav": (kind: Remap, remaps: {}, priority: 1) })"#);
        assert!(left_out.behaves_like(&written));
        assert_eq!(
            left_out.layers[&Layer::new("nav")].priority,
            DEFAULT_LAYER_PRIORITY
        );
    }

    #[test]
    fn changing_a_layers_priority_changes_how_a_config_behaves() {
        let before = parse(WITH_LAYERS);
        let after = parse(&WITH_LAYERS.replace(
            "\"soundboard\": (kind: Remap,",
            "\"soundboard\": (kind: Remap, priority: 5,",
        ));
        assert!(!before.behaves_like(&after));
    }

    #[test]
    fn renaming_a_layer_keeps_its_priority_in_the_comparison() {
        let with_priority = WITH_LAYERS.replace(
            "\"steno\": (kind: Remap,",
            "\"steno\": (kind: Remap, priority: 7,",
        );
        let renamed = with_priority.replace("\"steno\"", "\"stenography\"");
        assert!(parse(&with_priority).behaves_like(&parse(&renamed)));
        // ...but a rename that also changes the priority is a change
        let changed = renamed.replace("priority: 7", "priority: 8");
        assert!(!parse(&with_priority).behaves_like(&parse(&changed)));
    }

    #[test]
    fn comments_and_whitespace_do_not_change_how_a_config_behaves() {
        let before = parse("(tapping_term_ms: 130, remaps: {KC_A: Key(KC_B)})");
        let after = parse(
            "(\n  // faster\n  tapping_term_ms: 130,   /* same */\n  remaps: {\n    KC_A: Key(KC_B),\n  },\n)",
        );
        assert!(before.behaves_like(&after));
    }

    #[test]
    fn the_order_entries_are_written_in_does_not_change_how_a_config_behaves() {
        let before = parse("(remaps: {KC_A: Key(KC_B), KC_C: Key(KC_D)})");
        let after = parse("(remaps: {KC_C: Key(KC_D), KC_A: Key(KC_B)})");
        assert!(before.behaves_like(&after));
    }

    #[test]
    fn a_changed_remap_or_setting_changes_how_a_config_behaves() {
        let before = parse("(tapping_term_ms: 130, remaps: {KC_A: Key(KC_B)})");
        assert!(!before.behaves_like(&parse("(tapping_term_ms: 130, remaps: {KC_A: Key(KC_C)})")));
        assert!(!before.behaves_like(&parse("(tapping_term_ms: 140, remaps: {KC_A: Key(KC_B)})")));
        assert!(!before.behaves_like(&parse("(tapping_term_ms: 130, remaps: {})")));
    }

    #[test]
    fn restyling_the_overlay_does_not_change_how_the_daemon_behaves() {
        let before = parse("(overlay: (width: 340))");
        let after = parse("(overlay: (width: 400, text_scale: 1.2))");
        assert!(before.behaves_like(&after));
    }

    const WITH_LAYERS: &str = r#"(
        default_layer: Some("steno"),
        remaps: { KC_BSLS: TO("steno"), KC_LALT: MO("soundboard") },
        layers: {
            "steno": (kind: Remap, remaps: { KC_ESC: TO("soundboard"), KC_A: Key(KC_B) }),
            "soundboard": (kind: Remap, remaps: { KC_ESC: TO("steno") }),
        },
        per_keyboard_overrides: { "16c0:27db:0111:0003": (default_layer: Some("steno")) },
    )"#;

    #[test]
    fn renaming_a_layer_everywhere_it_is_used_does_not_change_how_a_config_behaves() {
        let renamed = WITH_LAYERS.replace("\"steno\"", "\"stenography\"");
        assert!(parse(WITH_LAYERS).behaves_like(&parse(&renamed)));
    }

    #[test]
    fn renaming_two_layers_at_once_does_not_change_how_a_config_behaves() {
        let renamed = WITH_LAYERS
            .replace("\"steno\"", "\"stenography\"")
            .replace("\"soundboard\"", "\"sounds\"");
        assert!(parse(WITH_LAYERS).behaves_like(&parse(&renamed)));
    }

    #[test]
    fn renaming_a_layer_but_not_everything_that_refers_to_it_changes_how_a_config_behaves() {
        // Only the definition is renamed, so `TO("steno")` points at nothing now
        let renamed = WITH_LAYERS.replace("\"steno\": (kind", "\"stenography\": (kind");
        assert!(!parse(WITH_LAYERS).behaves_like(&parse(&renamed)));
    }

    #[test]
    fn renaming_a_layer_and_changing_a_bind_in_the_same_edit_changes_how_a_config_behaves() {
        let edited = WITH_LAYERS
            .replace("\"steno\"", "\"stenography\"")
            .replace("KC_A: Key(KC_B)", "KC_A: Key(KC_C)");
        assert!(!parse(WITH_LAYERS).behaves_like(&parse(&edited)));
    }

    #[test]
    fn changing_a_keyboard_in_enabled_keyboards_changes_how_a_config_behaves() {
        let before = parse(r#"(enabled_keyboards: ["0c45:8092:0110:0003"])"#);
        let after = parse(r#"(enabled_keyboards: ["0c45:8092:0110:0003@1"])"#);
        assert!(!before.behaves_like(&after));
    }

    #[test]
    fn the_order_of_a_list_changes_how_a_config_behaves() {
        // Later entries win over earlier ones, so the order decides
        let before = parse(r#"(enabled_keyboards: ["*", ("16c0:27db", "Disable")])"#);
        let after = parse(r#"(enabled_keyboards: [("16c0:27db", "Disable"), "*"])"#);
        assert!(!before.behaves_like(&after));
    }

    #[test]
    fn the_order_layers_are_written_in_does_not_change_how_a_config_behaves() {
        // Layers are a map, with no order: nothing depends on which is written first
        let before = parse(
            r#"(layers: { "a": (kind: Remap, remaps: {}), "b": (kind: Remap, remaps: {}) })"#,
        );
        let after = parse(
            r#"(layers: { "b": (kind: Remap, remaps: {}), "a": (kind: Remap, remaps: {}) })"#,
        );
        assert!(before.behaves_like(&after));
    }

    #[test]
    fn changing_any_bind_changes_how_a_config_behaves() {
        let before = parse(WITH_LAYERS);
        let after = parse(&WITH_LAYERS.replace("KC_A: Key(KC_B)", "KC_A: Key(KC_C)"));
        assert!(!before.behaves_like(&after));
        let after = parse(&WITH_LAYERS.replace("KC_LALT: MO", "KC_RALT: MO"));
        assert!(!before.behaves_like(&after));
    }

    const HE80: &str = "0c45:8092:0110:0003@3-4.3";
    const GLOVE: &str = "16c0:27db:0111:0003@1-3";

    fn enabled(config: &str, id: &str) -> bool {
        let config: Config = ron::from_str(&format!("({config})")).unwrap();
        config.is_keyboard_enabled(id, None, None)
    }

    #[test]
    fn a_list_of_keyboards_to_enable_leaves_the_others_off() {
        let config = r#"enabled_keyboards: ["0c45:8092:0110:0003"]"#;
        assert!(enabled(config, HE80));
        assert!(!enabled(config, GLOVE));
    }

    #[test]
    fn star_enables_every_keyboard() {
        assert!(enabled(r#"enabled_keyboards: ["*"]"#, GLOVE));
    }

    #[test]
    fn star_with_a_keyboard_disabled_leaves_the_rest_on() {
        let config = r#"enabled_keyboards: ["*", ("16c0:27db", "Disable")]"#;
        assert!(enabled(config, HE80));
        assert!(!enabled(config, GLOVE));
    }

    #[test]
    fn a_list_that_only_disables_leaves_every_other_keyboard_on() {
        let config = r#"enabled_keyboards: [("16c0:27db", "Disable")]"#;
        assert!(enabled(config, HE80));
        assert!(!enabled(config, GLOVE));
    }

    #[test]
    fn an_empty_list_enables_nothing() {
        assert!(!enabled("enabled_keyboards: []", HE80));
    }

    #[test]
    fn leaving_the_field_out_enables_every_keyboard() {
        assert!(enabled("", HE80));
        assert!(enabled("", GLOVE));
    }

    #[test]
    fn default_layer_applies_only_to_the_keyboard_it_is_set_for() {
        let config: Config = ron::from_str(
            r#"(
                layers: { "steno": (kind: Remap, remaps: {}) },
                per_keyboard_overrides: {
                    "16c0:27db:0111:0003": (default_layer: Some("steno")),
                },
            )"#,
        )
        .unwrap();
        let glove = config.for_keyboard("16c0:27db:0111:0003@1-3");
        assert_eq!(glove.default_layer, Some(Layer::new("steno")));
        // Another keyboard keeps the global setting, which is none
        assert_eq!(
            config
                .for_keyboard("0c45:8092:0110:0003@3-4.3")
                .default_layer,
            None
        );
    }

    const INHERIT_CFG: &str = r#"(
        double_tap_window_ms: Some(250),
        layers: { "nav": (remaps: { KC_CAPS: TO("base"), KC_H: Key(KC_LEFT) }, priority: 1) },
        per_keyboard_overrides: {
            "kb": (
                double_tap_window_ms: Some(120),
                oneshot_timeout_ms: Some(900),
                layers: Some({ "nav": (remaps: { KC_H: Key(KC_UP) }) }),
            ),
        },
        %EXTRA%
    )"#;

    fn inherit(extra: &str) -> Config {
        let config: Config = ron::from_str(&INHERIT_CFG.replace("%EXTRA%", extra)).unwrap();
        config.for_keyboard("kb")
    }

    #[test]
    fn an_override_layer_keeps_the_global_layers_remaps_by_default() {
        let nav = &inherit("").layers[&Layer::new("nav")];
        assert!(nav.remaps.contains_key(&KeyCode::KC_CAPS));
        assert_eq!(nav.remaps[&KeyCode::KC_H], KeyAction::Key(KeyCode::KC_UP));
    }

    #[test]
    fn an_override_layer_replaces_the_global_one_when_merging_is_off() {
        let nav = &inherit("per_keyboard_merges_layers: false").layers[&Layer::new("nav")];
        assert!(!nav.remaps.contains_key(&KeyCode::KC_CAPS));
    }

    #[test]
    fn timing_overrides_apply_when_inheriting() {
        let config = inherit("");
        assert_eq!(config.double_tap_window_ms, Some(120));
        assert_eq!(config.oneshot_timeout_ms, Some(900));
    }

    #[test]
    fn an_override_layer_inherits_what_it_leaves_out() {
        let config: Config = ron::from_str(
            r#"(
                layers: { "steno": (
                    kind: Steno((extra_keys: ['+'], layout_overrides: { "*": Key(KC_Y) })),
                    disabled_in_game_mode: true,
                    priority: 5,
                ) },
                per_keyboard_overrides: { "kb": (layers: Some({
                    "steno": (kind: Steno((layout_overrides: { "A-": Key(KC_SPC) }))),
                })) },
            )"#,
        )
        .unwrap();
        let steno = &config.for_keyboard("kb").layers[&Layer::new("steno")];
        assert!(steno.disabled_in_game_mode);
        assert_eq!(steno.priority, 5);
        let LayerKind::Steno(kind) = &steno.kind else {
            panic!("still a steno layer")
        };
        assert_eq!(kind.extra_keys, vec!['+']);
        assert!(kind.layout_overrides.contains_key("*"));
        assert!(kind.layout_overrides.contains_key("A-"));
    }

    #[test]
    fn an_override_layer_that_writes_a_setting_keeps_its_own() {
        let config: Config = ron::from_str(
            r#"(
                layers: { "nav": (disabled_in_game_mode: true, priority: 5) },
                per_keyboard_overrides: { "kb": (layers: Some({
                    "nav": (disabled_in_game_mode: false, priority: 2),
                })) },
            )"#,
        )
        .unwrap();
        let nav = &config.for_keyboard("kb").layers[&Layer::new("nav")];
        assert!(!nav.disabled_in_game_mode);
        assert_eq!(nav.priority, 2);
    }

    #[test]
    fn an_override_changes_only_the_mt_settings_it_writes() {
        let config: Config = ron::from_str(
            r#"(
                mt_config: (permissive_hold: false, roll_detection_window_ms: 200),
                per_keyboard_overrides: { "kb": (mt_config: Some((enable_adaptive_timing: true))) },
            )"#,
        )
        .unwrap();
        let mt = config.for_keyboard("kb").mt_config;
        assert!(mt.adaptive_timing);
        assert!(!mt.permissive_hold);
        assert_eq!(mt.roll_detection_window_ms, 200);
    }

    #[test]
    fn default_layer_from_the_global_config_applies_to_every_keyboard() {
        let config: Config = ron::from_str(
            r#"(
                layers: { "steno": (kind: Remap, remaps: {}) },
                default_layer: Some("steno"),
            )"#,
        )
        .unwrap();
        assert_eq!(
            config
                .for_keyboard("0c45:8092:0110:0003@3-4.3")
                .default_layer,
            Some(Layer::new("steno"))
        );
    }

    #[test]
    fn existing_layers_default_to_remap() {
        let layer: LayerConfig = ron::from_str("(remaps: { KC_A: Key(KC_B) })").unwrap();
        assert_eq!(layer.kind, LayerKind::Remap);
        assert!(!layer.disabled_in_game_mode);
    }

    #[test]
    fn steno_layer_parses_with_defaults() {
        let layer: LayerConfig = ron::from_str(
            r#"(
                kind: Steno((
                    layout_overrides: { "S-": Key(KC_Q) },
                    dictionaries: ["~/.config/keymux/steno/main.json"],
                )),
                disabled_in_game_mode: true,
            )"#,
        )
        .unwrap();
        assert!(layer.disabled_in_game_mode);
        let LayerKind::Steno(steno) = layer.kind else {
            panic!("expected a steno layer");
        };
        assert_eq!(steno.layout, "qwerty");
        assert_eq!(steno.translation_timeout_ms, None);
        assert_eq!(steno.dictionaries.len(), 1);
    }

    #[test]
    fn a_removed_stroke_timeout_ms_in_an_old_config_is_ignored() {
        let layer: LayerConfig =
            ron::from_str(r"(kind: Steno((stroke_timeout_ms: 5000, dictionaries: [])))").unwrap();
        assert!(
            matches!(layer.kind, LayerKind::Steno(_)),
            "an old config still loads"
        );
    }

    #[test]
    fn test_preprocess_bare_keycode() {
        // Test bare KC_* after colon
        let input = "KC_CAPS: KC_ESC,";
        let expected = "KC_CAPS: Key(KC_ESC),";
        assert_eq!(Config::preprocess_config(input), expected);

        // Test already wrapped - should not double-wrap
        let input = "KC_CAPS: Key(KC_ESC),";
        let expected = "KC_CAPS: Key(KC_ESC),";
        assert_eq!(Config::preprocess_config(input), expected);

        // Test KC_* inside function calls - should wrap (function arguments)
        let input = "KC_A: MT(KC_A, KC_LCTL),";
        let expected = "KC_A: MT(Key(KC_A), Key(KC_LCTL)),";
        assert_eq!(Config::preprocess_config(input), expected);

        // Test multiple bare keycodes
        let input = "KC_CAPS: KC_ESC,\nKC_ESC: KC_GRV,";
        let expected = "KC_CAPS: Key(KC_ESC),\nKC_ESC: Key(KC_GRV),";
        assert_eq!(Config::preprocess_config(input), expected);

        // Test with closing brace
        let input = "KC_CAPS: KC_ESC}";
        let expected = "KC_CAPS: Key(KC_ESC)}";
        assert_eq!(Config::preprocess_config(input), expected);

        // Test with whitespace variations
        let input = "KC_CAPS:KC_ESC,";
        let expected = "KC_CAPS:Key(KC_ESC),";
        assert_eq!(Config::preprocess_config(input), expected);

        let input = "KC_CAPS:  KC_ESC,";
        let expected = "KC_CAPS:  Key(KC_ESC),";
        assert_eq!(Config::preprocess_config(input), expected);
    }

    #[test]
    fn test_preprocess_preserves_other_actions() {
        // TO action
        let input = r#"KC_LALT: TO("nav"),"#;
        assert_eq!(Config::preprocess_config(input), input);

        // MM: the modifier list is wrapped like any other list of keys
        let input = "KC_BSLS: MM(TO(\"steno\"), KC_BSLS, [KC_LCTL, KC_RCTL]),";
        let expected = "KC_BSLS: MM(TO(\"steno\"), Key(KC_BSLS), [Key(KC_LCTL), Key(KC_RCTL)]),";
        assert_eq!(Config::preprocess_config(input), expected);

        // SOCD action - KC inside function calls should be wrapped
        let input = "KC_W: SOCD(KC_W, [KC_S]),";
        let expected = "KC_W: SOCD(Key(KC_W), [Key(KC_S)]),";
        assert_eq!(Config::preprocess_config(input), expected);

        // CMD action
        let input = r#"KC_F1: CMD("/usr/bin/test"),"#;
        assert_eq!(Config::preprocess_config(input), input);
    }

    #[test]
    fn a_config_without_groups_has_none_and_every_keyboard_is_alone() {
        let config = parse(r#"(enabled_keyboards: ["16c0:27db"])"#);
        assert!(config.keyboard_groups.is_empty());
        assert_eq!(
            config.group_of("16c0:27db:0111:0003", Some("Glove80"), None),
            None
        );
        assert!(config.validate(None).errors().next().is_none());
    }

    const GROUPS: &str = r#"(keyboard_groups: { "desk": ["16c0:27db", "046d:c52b:0111:0003@3-1"], "lap": ["event9", "Planck"] })"#;

    #[test]
    fn group_members_match_like_enabled_keyboards_entries() {
        let config = parse(GROUPS);
        let of = |id, name, event| config.group_of(id, Some(name), event);
        assert_eq!(of("16c0:27db:0111:0003", "Glove80", None), Some("desk"));
        assert_eq!(of("16c0:27db:0111:0003@1-2", "Glove80", None), Some("desk"));
        assert_eq!(of("046d:c52b:0111:0003@3-1", "K", None), Some("desk"));
        assert_eq!(
            of("046d:c52b:0111:0003@3-2", "K", None),
            None,
            "@port is exact"
        );
        assert_eq!(of("1234:5678:0111:0003", "K", Some("event9")), Some("lap"));
        assert_eq!(of("1234:5678:0111:0003", "Planck EZ", None), Some("lap"));
        assert_eq!(of("1234:5678:0111:0003", "Other", None), None);
    }

    #[test]
    fn a_member_is_enabled_implicitly_unless_enabled_keyboards_disables_it() {
        let id = "16c0:27db:0111:0003";
        let none = parse(GROUPS);
        assert_eq!(none.active_group_of(id, None, None), Some("desk"));
        let only_others = parse(
            r#"(enabled_keyboards: ["abcd:0001"], keyboard_groups: { "desk": ["16c0:27db"] })"#,
        );
        assert_eq!(only_others.active_group_of(id, None, None), Some("desk"));
        let disabled = parse(
            r#"(enabled_keyboards: ["*", ("16c0:27db", "Disable")], keyboard_groups: { "desk": ["16c0:27db"] })"#,
        );
        assert_eq!(disabled.active_group_of(id, None, None), None);
        let star_disable = parse(
            r#"(enabled_keyboards: [("*", "Disable")], keyboard_groups: { "desk": ["16c0:27db"] })"#,
        );
        assert_eq!(star_disable.active_group_of(id, None, None), Some("desk"));
    }

    #[test]
    fn overlapping_groups_are_a_validation_error() {
        let config =
            parse(r#"(keyboard_groups: { "a": ["16c0:27db:0111:0003"], "b": ["16c0:27db"] })"#);
        let report = config.validate(None);
        let errors: Vec<&str> = report.errors().collect();
        assert!(errors.iter().any(|e| e.contains("overlap")), "{errors:?}");
        let same = parse(r#"(keyboard_groups: { "a": ["x1"], "b": ["x1"] })"#);
        assert!(same.validate(None).errors().any(|e| e.contains("overlap")));
        let apart = parse(GROUPS);
        assert!(apart.validate(None).errors().next().is_none());
    }

    #[test]
    fn a_bad_group_name_or_an_empty_group_is_an_error() {
        for text in [
            r#"(keyboard_groups: { "16c0:27db": ["a"] })"#,
            r#"(keyboard_groups: { "": ["a"] })"#,
            r#"(keyboard_groups: { "desk": [] })"#,
            r#"(keyboard_groups: { "desk": [""] })"#,
        ] {
            let report = parse(text).validate(None);
            assert!(report.errors().next().is_some(), "{text}");
        }
    }

    #[test]
    fn a_member_nothing_is_connected_for_is_listed_for_a_warning() {
        let config = parse(GROUPS);
        let connected = vec![(
            "16c0:27db:0111:0003".to_string(),
            "Glove80".to_string(),
            None,
        )];
        let unmatched = config.unmatched_group_members(&connected);
        assert_eq!(
            unmatched,
            vec![
                ("desk".to_string(), "046d:c52b:0111:0003@3-1".to_string()),
                ("lap".to_string(), "event9".to_string()),
                ("lap".to_string(), "Planck".to_string()),
            ]
        );
        assert!(
            config.validate(None).errors().next().is_none(),
            "absent members are no error"
        );
    }

    #[test]
    fn leave_mid_stroke_defaults_to_discard_and_rejects_unknown_values() {
        let layer = |extra: &str| {
            parse(&format!(
                r#"(layers: {{ "steno": (kind: Steno(({extra}))) }})"#
            ))
        };
        let steno = |config: &Config| match &config.layers[&Layer::new("steno")].kind {
            LayerKind::Steno(steno) => steno.leave_mid_stroke,
            LayerKind::Remap => panic!("not a steno layer"),
        };
        assert_eq!(steno(&layer("")), LeaveMidStroke::Discard);
        assert_eq!(
            steno(&layer("leave_mid_stroke: Send")),
            LeaveMidStroke::Send
        );
        assert!(ron::from_str::<Config>(
            r#"(layers: { "steno": (kind: Steno((leave_mid_stroke: Maybe)))})"#
        )
        .is_err());
    }

    #[test]
    fn a_groups_own_override_beats_a_members_and_a_members_applies_without_one() {
        let config = parse(
            r#"(
            keyboard_groups: { "desk": ["16c0:27db", "046d:c52b"] },
            per_keyboard_overrides: {
                "desk": (default_layer: Some("group")),
                "16c0:27db:0111:0003": (default_layer: Some("member")),
            },
            layers: { "group": (kind: Remap, remaps: {}), "member": (kind: Remap, remaps: {}) },
        )"#,
        );
        let ids = vec![
            "16c0:27db:0111:0003".to_string(),
            "046d:c52b:0111:0003".to_string(),
        ];
        let layer = |c: &Config| c.default_layer.as_ref().map(|l| l.0.clone());
        assert_eq!(layer(&config.for_group("desk", &ids)), Some("group".into()));
        let mut without = config.clone();
        without.per_keyboard_overrides.remove("desk");
        assert_eq!(
            layer(&without.for_group("desk", &ids)),
            Some("member".into())
        );
        assert_eq!(layer(&without.for_group("desk", &ids[1..])), None);
        // A keyboard that is not in a group is unchanged
        assert_eq!(
            layer(&config.for_keyboard("16c0:27db:0111:0003")),
            Some("member".into())
        );
    }
}
