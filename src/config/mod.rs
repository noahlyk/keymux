pub mod config;
pub mod config_manager;
pub mod validator;

pub use config::{
    Check, Config, DictionaryRoots, EnableDisable, EnabledKeyboardEntry, EnabledKeyboards,
    GameMode, Half, KeyAction, KeyColor, KeyMerge, Layer, LayerConfig, LayerKind, LeaveMidStroke,
    MtConfig, OverlayConfig, OverlayPlacement, PloverHidConfig, Report, StenoConfig, UnicodeOutput,
    DEFAULT_LAYER_PRIORITY,
};
pub use config_manager::ConfigManager;
pub use validator::validate_config;
