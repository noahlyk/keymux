//! The overlay's colours from a theme file, so a desktop's theme tool (matugen, pywal, a script)
//! can restyle it.
//!
//! The file is RON, one optional colour per part, each a `"#rrggbb"` or `"#rrggbbaa"` string:
//!
//! ```ron
//! (
//!     key: "#1a191f8c",
//!     outline: "#77747e90",
//!     left: "#f39c5b",
//! )
//! ```
//!
//! Anything left out, misspelt or unreadable keeps the built-in colour; a file that does not
//! parse at all is the built-in theme. The overlay reads it at start and again whenever it is
//! written (see `client::watch_config`). Where it is: `OverlayConfig::theme`, or
//! `overlay-theme.ron` beside the config file.

use super::render::Theme;
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// The file's name beside `config.ron` when `theme` is not set
pub const DEFAULT_FILE: &str = "overlay-theme.ron";

/// The theme file as written: every colour optional, as text.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThemeFile {
    panel: Option<String>,
    key: Option<String>,
    outline: Option<String>,
    rim: Option<String>,
    rim_lit: Option<String>,
    label: Option<String>,
    label_lit: Option<String>,
    left: Option<String>,
    vowel: Option<String>,
    right: Option<String>,
    misc: Option<String>,
    strokes: Option<String>,
    words: Option<String>,
    unmatched: Option<String>,
    gone: Option<String>,
    hint: Option<String>,
    resolved: Option<String>,
    shadow: Option<String>,
}

/// `"#rrggbb"` (opaque) or `"#rrggbbaa"`, case-insensitive; the `#` may be left out.
#[must_use]
pub fn parse_color(text: &str) -> Option<[u8; 4]> {
    let hex = text.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if !(hex.len() == 6 || hex.len() == 8) || !hex.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    let alpha = if hex.len() == 8 { byte(6)? } else { 255 };
    Some([byte(0)?, byte(2)?, byte(4)?, alpha])
}

/// `base` with every colour `text` (a theme file) gives that reads, and a note for each that
/// does not. A file that does not parse at all leaves `base` as it is.
pub fn apply(text: &str, base: Theme) -> (Theme, Vec<String>) {
    // Plain strings, as a theme tool writes them: `key: "#..."`, not `key: Some("#...")`
    let options =
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    let file: ThemeFile = match options.from_str(text) {
        Ok(file) => file,
        Err(e) => {
            return (
                base,
                vec![format!("not read, using the built-in colours: {e}")],
            )
        }
    };
    let mut theme = base;
    let mut problems = Vec::new();
    let mut set = |name: &str, value: &Option<String>, slot: &mut [u8; 4]| {
        if let Some(text) = value {
            match parse_color(text) {
                Some(color) => *slot = color,
                None => problems.push(format!("{name}: {text:?} is not #rrggbb or #rrggbbaa")),
            }
        }
    };
    let mut panel = [theme.panel[0], theme.panel[1], theme.panel[2], 255];
    let mut shadow = [theme.shadow[0], theme.shadow[1], theme.shadow[2], 255];
    set("panel", &file.panel, &mut panel);
    set("shadow", &file.shadow, &mut shadow);
    set("key", &file.key, &mut theme.key);
    set("outline", &file.outline, &mut theme.outline);
    set("rim", &file.rim, &mut theme.rim);
    set("rim_lit", &file.rim_lit, &mut theme.rim_lit);
    set("label", &file.label, &mut theme.label);
    set("label_lit", &file.label_lit, &mut theme.label_lit);
    set("left", &file.left, &mut theme.left);
    set("vowel", &file.vowel, &mut theme.vowel);
    set("right", &file.right, &mut theme.right);
    set("misc", &file.misc, &mut theme.misc);
    set("strokes", &file.strokes, &mut theme.strokes);
    set("words", &file.words, &mut theme.words);
    set("unmatched", &file.unmatched, &mut theme.unmatched);
    set("gone", &file.gone, &mut theme.gone);
    set("hint", &file.hint, &mut theme.hint);
    set("resolved", &file.resolved, &mut theme.resolved);
    // Their opacity comes from elsewhere (`background`, and the text's own)
    theme.panel = [panel[0], panel[1], panel[2]];
    theme.shadow = [shadow[0], shadow[1], shadow[2]];
    (theme, problems)
}

/// Where the theme file is: `configured` (from `OverlayConfig::theme`; `~/` is the home folder, a
/// relative path is beside the config file), or [`DEFAULT_FILE`] beside the config file.
#[must_use]
pub fn path(configured: Option<&str>, config_dir: Option<&Path>) -> Option<PathBuf> {
    match configured {
        Some(text) => {
            let text = text.trim();
            if let Some(rest) = text.strip_prefix("~/") {
                return dirs::home_dir().map(|home| home.join(rest));
            }
            let path = PathBuf::from(text);
            if path.is_absolute() {
                Some(path)
            } else {
                config_dir.map(|dir| dir.join(path))
            }
        }
        None => config_dir.map(|dir| dir.join(DEFAULT_FILE)),
    }
}

/// The theme `path` gives, or the built-in one. A file that is missing is the built-in theme
/// quietly when it was not asked for by name (`explicit`), with a warning when it was.
#[must_use]
pub fn load(path: Option<&Path>, explicit: bool) -> Theme {
    let base = Theme::default();
    let Some(path) = path else {
        return base;
    };
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let (theme, problems) = apply(&text, base);
            for problem in problems {
                tracing::warn!("overlay theme {}: {problem}", path.display());
            }
            theme
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => base,
        Err(e) => {
            tracing::warn!("overlay theme {} not read: {e}", path.display());
            base
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_hex_with_or_without_alpha() {
        assert_eq!(parse_color("#ff8000"), Some([255, 128, 0, 255]));
        assert_eq!(parse_color("FF800040"), Some([255, 128, 0, 64]));
        assert_eq!(parse_color(" #1a191f8c "), Some([26, 25, 31, 140]));
        for bad in [
            "",
            "#fff",
            "#ff80",
            "#gg0000",
            "#ff00000",
            "#ff0000ff00",
            "#ffé000",
        ] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }

    #[test]
    fn what_the_file_leaves_out_or_gets_wrong_keeps_the_built_in_colour() {
        let base = Theme::default();
        let (theme, problems) = apply(
            r##"( key: "#10203080", left: "orange", words: "#ffffff", shadow: "#00000000" )"##,
            base,
        );
        assert_eq!(theme.key, [16, 32, 48, 128]);
        assert_eq!(theme.left, base.left, "an unreadable colour is the default");
        assert_eq!(theme.words, [255, 255, 255, 255]);
        assert_eq!(theme.vowel, base.vowel, "left out");
        assert_eq!(
            theme.shadow,
            [0, 0, 0],
            "its alpha is not the file's to set"
        );
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("left:"), "{problems:?}");
    }

    #[test]
    fn a_file_that_does_not_parse_is_the_built_in_theme() {
        let (theme, problems) = apply("( key: 12 ", Theme::default());
        assert_eq!(theme, Theme::default());
        assert_eq!(problems.len(), 1);
        let (theme, problems) = apply("()", Theme::default());
        assert_eq!((theme, problems.len()), (Theme::default(), 0));
    }

    #[test]
    fn unknown_names_are_ignored() {
        let (theme, problems) = apply(
            r##"( sparkle: "#ffffff", key: "#000000" )"##,
            Theme::default(),
        );
        assert_eq!(theme.key, [0, 0, 0, 255]);
        assert_eq!(problems, Vec::<String>::new());
    }

    #[test]
    fn the_file_is_beside_the_config_unless_named() {
        let dir = Path::new("/c/keymux");
        assert_eq!(
            path(None, Some(dir)),
            Some(PathBuf::from("/c/keymux/overlay-theme.ron"))
        );
        assert_eq!(
            path(Some("themes/a.ron"), Some(dir)),
            Some(PathBuf::from("/c/keymux/themes/a.ron"))
        );
        assert_eq!(
            path(Some("/t/a.ron"), Some(dir)),
            Some(PathBuf::from("/t/a.ron"))
        );
        assert_eq!(path(None, None), None);
    }

    #[test]
    fn a_missing_file_is_the_built_in_theme() {
        let missing = Path::new("/nonexistent/keymux/overlay-theme.ron");
        assert_eq!(load(Some(missing), false), Theme::default());
        assert_eq!(load(Some(missing), true), Theme::default());
        assert_eq!(load(None, false), Theme::default());
    }
}
