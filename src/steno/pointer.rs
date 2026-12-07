//! Mouse clicks, which move the cursor where the steno history cannot see it.
//!
//! keymux does not grab pointers: it only listens for a button going down, then stops trusting what it has on
//! screen (see [`super::journal::History::sure_from`]).

use evdev::{InputEventKind, Key};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const BUTTONS: [Key; 3] = [Key::BTN_LEFT, Key::BTN_RIGHT, Key::BTN_MIDDLE];

/// Listen to every pointer not already listened to, one blocked thread each. Called at start and
/// again after devices are plugged in.
pub fn watch_clicks() {
    static WATCHED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let watched = WATCHED.get_or_init(Mutex::default);
    for (path, mut device) in evdev::enumerate() {
        let pointer = device
            .supported_keys()
            .is_some_and(|keys| keys.contains(Key::BTN_LEFT));
        if !pointer || !crate::lock(watched).insert(path.clone()) {
            continue;
        }
        let gone = path.clone();
        let spawned = std::thread::Builder::new()
            .name("steno-clicks".into())
            .spawn(move || {
                while let Ok(events) = device.fetch_events() {
                    let clicked = events.fold(false, |clicked, event| {
                        let button = matches!(
                            event.kind(),
                            InputEventKind::Key(key) if BUTTONS.contains(&key)
                        );
                        clicked || (button && event.value() == 1)
                    });
                    if clicked {
                        super::journal::distrust_all();
                    }
                }
                // Unplugged: the same path may be another pointer later
                crate::lock(watched).remove(&gone);
            });
        if let Err(e) = spawned {
            tracing::warn!("clicks on {} are not seen: {e}", path.display());
        }
    }
}
