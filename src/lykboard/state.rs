//! What keymux remembers about each lykboard, per user, in the user's state folder:
//! `~/.local/state/keymux/lykboard/` (`$KEYMUX_LYKBOARD_STATE` overrides it).
//!
//! - `boards.json`: per board (by USB serial) whether it is backed off, the settings pair
//!   (`fingerprint`, `block_hash`) of the last apply, the dictionary's base and keymux's copy of
//!   its overlay, and when each was last synced.
//! - `dict-<serial>.snapshot`: the merged dictionary keymux last pushed in full (outline and a
//!   hash of its text), the base the overlay is a difference against.
//! - `board-sync.log`: each board-origin entry pulled and each conflict (outline, both texts,
//!   both times, the winner).
//! - `board-settings-<date>.ron`: the board's settings as they were before keymux overwrote a
//!   change made on the board.
//!
//! The daemon runs as root: everything it writes here is handed to the folder's owner.

use super::wire::{Op, Origin};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The state folder of the user whose home is `home`.
#[must_use]
pub fn dir_for(home: &Path) -> PathBuf {
    std::env::var_os("KEYMUX_LYKBOARD_STATE")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".local/state/keymux/lykboard"), PathBuf::from)
}

/// The settings keymux applied last: the board's fingerprint after the apply and the hash of
/// the text applied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsPair {
    pub fingerprint: u32,
    pub block_hash: String,
}

/// The main dictionary keymux last pushed (or found on the board equal to what it would push).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub crc: u32,
    pub version: u32,
    pub length: u32,
}

/// One live entry of the board's overlay, as keymux last saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayEntry {
    pub strokes: Vec<u32>,
    pub op: Op,
    /// The text of a put (empty for a delete)
    pub text: String,
    pub origin: Origin,
    pub seq: u32,
    pub time: u32,
}

/// The dictionary half of a board's state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DictState {
    pub base: Base,
    /// The overlay's seq when keymux last read or wrote it: board-origin entries up to here
    /// are pulled
    pub last_seq: u32,
    /// The overlay's generation then
    pub generation: u32,
    /// keymux's copy of the overlay's live entries
    pub overlay: Vec<OverlayEntry>,
    /// Unix time of the last sync that left the board as keymux wants it
    pub synced: u64,
}

/// One board.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardState {
    /// It answered a hello once: its keyboard is never grabbed (until `keymux board forget`)
    pub backed_off: bool,
    pub first_hello: u64,
    pub last_hello: u64,
    pub board_fw: String,
    pub brain_fw: String,
    pub settings: Option<SettingsPair>,
    pub settings_synced: u64,
    pub dict: Option<DictState>,
}

/// Every board a user's keymux knows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub boards: BTreeMap<String, BoardState>,
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        crate::steno::setup::create_dir_owned(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    crate::steno::setup::hand_to_owner_of_parent(path);
    Ok(())
}

impl State {
    /// The state in `dir`, empty when there is none (or it does not read).
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join("boards.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_atomically(&dir.join("boards.json"), text.as_bytes())
    }

    /// The serials of the boards that are backed off.
    #[must_use]
    pub fn backed_off(&self) -> Vec<String> {
        self.boards
            .iter()
            .filter(|(_, board)| board.backed_off)
            .map(|(serial, _)| serial.clone())
            .collect()
    }
}

/// A serial as a file name part.
fn file_part(serial: &str) -> String {
    let part: String = serial
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if part.is_empty() {
        "no-serial".to_string()
    } else {
        part
    }
}

/// Outlines and a hash of each one's text: a merged dictionary, small enough to keep.
pub type Snapshot = FxHashMap<Vec<u32>, u64>;

#[must_use]
pub fn snapshot_path(dir: &Path, serial: &str) -> PathBuf {
    dir.join(format!("dict-{}.snapshot", file_part(serial)))
}

pub fn save_snapshot(dir: &Path, serial: &str, snapshot: &Snapshot) -> std::io::Result<()> {
    let mut entries: Vec<(&Vec<u32>, &u64)> = snapshot.iter().collect();
    entries.sort();
    let bytes = bincode::serialize(&entries).map_err(std::io::Error::other)?;
    write_atomically(&snapshot_path(dir, serial), &bytes)
}

#[must_use]
pub fn load_snapshot(dir: &Path, serial: &str) -> Option<Snapshot> {
    let bytes = std::fs::read(snapshot_path(dir, serial)).ok()?;
    let entries: Vec<(Vec<u32>, u64)> = bincode::deserialize(&bytes).ok()?;
    Some(entries.into_iter().collect())
}

/// Add lines to `board-sync.log`.
pub fn log(dir: &Path, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let path = dir.join("board-sync.log");
    let _ = crate::steno::setup::create_dir_owned(dir);
    let fresh = !path.exists();
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        for line in lines {
            let _ = writeln!(file, "{line}");
        }
    }
    if fresh {
        crate::steno::setup::hand_to_owner_of_parent(&path);
    }
}

/// Where the board's settings go before keymux overwrites a change made on the board.
#[must_use]
pub fn settings_backup_path(dir: &Path, serial: &str, stamp: &str) -> PathBuf {
    dir.join(format!("board-settings-{}-{stamp}.ron", file_part(serial)))
}

/// `YYYYMMDD-HHMMSS` of a unix time, UTC.
#[must_use]
pub fn stamp(unix: u64) -> String {
    let days = unix / 86_400;
    let secs = unix % 86_400;
    // Civil from days (Howard Hinnant's algorithm)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Now, in unix seconds.
#[must_use]
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn state_and_snapshot_survive_a_save() {
        let dir = TestDir::new("keymux-lykboard-state");
        let mut state = State::default();
        state.boards.insert(
            "0.9.1".into(),
            BoardState {
                backed_off: true,
                settings: Some(SettingsPair {
                    fingerprint: 7,
                    block_hash: "ab".into(),
                }),
                dict: Some(DictState {
                    last_seq: 3,
                    overlay: vec![OverlayEntry {
                        strokes: vec![1, 2],
                        op: Op::Put,
                        text: "cat".into(),
                        origin: Origin::Board,
                        seq: 3,
                        time: 9,
                    }],
                    ..DictState::default()
                }),
                ..BoardState::default()
            },
        );
        state.boards.insert("other".into(), BoardState::default());
        state.save(&dir).unwrap();
        let back = State::load(&dir);
        assert_eq!(back, state);
        assert_eq!(back.backed_off(), ["0.9.1"]);
        assert_eq!(State::load(&dir.join("nothing")), State::default());

        let snapshot: Snapshot = [(vec![1, 2], 5u64), (vec![3], 6)].into_iter().collect();
        save_snapshot(&dir, "0.9.1", &snapshot).unwrap();
        assert_eq!(load_snapshot(&dir, "0.9.1"), Some(snapshot));
        assert_eq!(load_snapshot(&dir, "x"), None);
        assert!(snapshot_path(&dir, "a/b c").ends_with("dict-a_b_c.snapshot"));
    }

    #[test]
    fn a_stamp_is_the_utc_date_and_time() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_798_416_000 + 3661), "20261228-010101");
    }

    #[test]
    fn the_log_appends() {
        let dir = TestDir::new("keymux-lykboard-log");
        log(&dir, &["one".into()]);
        log(&dir, &["two".into()]);
        assert_eq!(
            std::fs::read_to_string(dir.join("board-sync.log")).unwrap(),
            "one\ntwo\n"
        );
    }
}
