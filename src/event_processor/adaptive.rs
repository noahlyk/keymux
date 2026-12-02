//! How long each key is held when tapped, learned over time and kept between runs.

use crate::event_processor::actions::mt::RollingStats;
use crate::keycode::KeyCode;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;
use std::time::Instant;

/// The number of the newest save asked for, so the writer never puts an older one over it.
static NEWEST: AtomicU64 = AtomicU64::new(0);

/// A save for the writer: its number, the file and what goes in it.
type Save = (u64, PathBuf, String);

/// The thread that writes stats files, started when the first save is asked for. `None` when
/// it could not be started.
fn writer() -> Option<&'static Sender<Save>> {
    static WRITER: OnceLock<Option<Sender<Save>>> = OnceLock::new();
    WRITER
        .get_or_init(|| {
            let (send, jobs) = mpsc::channel::<Save>();
            std::thread::Builder::new()
                .name("stats-writer".to_string())
                .spawn(move || {
                    for (number, path, json) in jobs {
                        // Skipped when a newer save was asked for or written meanwhile
                        if NEWEST.load(Ordering::Relaxed) == number {
                            if let Err(e) = std::fs::write(&path, json) {
                                tracing::warn!("Could not save {}: {e}", path.display());
                            }
                        }
                    }
                })
                .ok()
                .map(|_| send)
        })
        .as_ref()
}

/// Taps shorter than this count as taps worth learning from
const TAP_THRESHOLD_MS: f32 = 130.0;
const TARGET_MARGIN_MS: f32 = 30.0;

pub struct AdaptiveProcessor {
    all_key_stats: HashMap<KeyCode, RollingStats>,
    key_press_times: HashMap<KeyCode, Instant>,
    /// Something was learned since the stats were last written to disk
    unsaved: bool,
}

impl AdaptiveProcessor {
    pub fn new() -> Self {
        Self {
            all_key_stats: HashMap::new(),
            key_press_times: HashMap::new(),
            unsaved: false,
        }
    }

    #[must_use]
    pub const fn has_unsaved_stats(&self) -> bool {
        self.unsaved
    }

    /// The key went down at `at`.
    pub fn record_key_press(&mut self, keycode: KeyCode, at: Instant) {
        self.key_press_times.insert(keycode, at);
    }

    /// The key came up at `at`: a tap's length is learned, outside game mode.
    pub fn record_key_release(&mut self, keycode: KeyCode, at: Instant, is_game_mode: bool) {
        let Some(press_time) = self.key_press_times.remove(&keycode) else {
            return;
        };
        let duration_ms = at.saturating_duration_since(press_time).as_millis() as f32;
        if duration_ms < TAP_THRESHOLD_MS && !is_game_mode {
            self.all_key_stats
                .entry(keycode)
                .or_insert_with(|| RollingStats::new(TAP_THRESHOLD_MS))
                .update_tap(duration_ms, TARGET_MARGIN_MS);
            self.unsaved = true;
        }
    }

    /// The stats as the file holds them, if anything was learned since they were last taken.
    fn take_unsaved(&mut self) -> Option<String> {
        if !self.unsaved {
            return None;
        }
        self.unsaved = false;
        let stats_map: HashMap<String, &RollingStats> = self
            .all_key_stats
            .iter()
            .map(|(keycode, stats)| (format!("{keycode:?}").replace("KC_", ""), stats))
            .collect();
        serde_json::to_string_pretty(&stats_map).ok()
    }

    /// Write the stats to disk now, if anything was learned since they were last written.
    /// For a keyboard that is about to be given back; while it types, see
    /// [`Self::save_adaptive_stats_later`].
    pub fn save_adaptive_stats(&mut self, user_id: u32) -> Result<(), std::io::Error> {
        let Some(json) = self.take_unsaved() else {
            return Ok(());
        };
        // Anything still queued for the writer is older than this
        NEWEST.fetch_add(1, Ordering::Relaxed);
        std::fs::write(Self::stats_path(user_id), json)?;
        tracing::debug!("ALL KEYS: Saved {} key stats", self.all_key_stats.len());
        Ok(())
    }

    /// Have the stats written to disk, if anything was learned since they were last written,
    /// by a thread of its own: the caller is a keyboard thread, and no key waits for a file.
    pub fn save_adaptive_stats_later(&mut self, user_id: u32) {
        let Some(json) = self.take_unsaved() else {
            return;
        };
        let job = (
            NEWEST.fetch_add(1, Ordering::Relaxed) + 1,
            Self::stats_path(user_id),
            json,
        );
        if let Some(job) = writer().and_then(|writer| writer.send(job).err()) {
            // No writer thread: written here after all
            let _ = std::fs::write(&job.0 .1, &job.0 .2);
        }
    }

    pub fn load_adaptive_stats(&mut self, user_id: u32) -> Result<(), std::io::Error> {
        let path = Self::stats_path(user_id);
        if !path.exists() {
            return Ok(());
        }
        let json = std::fs::read_to_string(path)?;
        let stats_map: HashMap<String, RollingStats> = serde_json::from_str(&json)?;
        self.all_key_stats.clear();
        for (key_str, stats) in stats_map {
            let key_json = format!("\"KC_{key_str}\"");
            if let Ok(keycode) = serde_json::from_str::<KeyCode>(&key_json) {
                self.all_key_stats.insert(keycode, stats);
            }
        }
        tracing::info!("ALL KEYS: Loaded {} key stats", self.all_key_stats.len());
        Ok(())
    }

    pub fn get_all_key_stats(&self) -> HashMap<KeyCode, RollingStats> {
        self.all_key_stats.clone()
    }

    fn stats_path(user_id: u32) -> PathBuf {
        crate::get_user_home_dir(user_id)
            .unwrap_or_else(|_| PathBuf::from("/root"))
            .join(".config/keymux/all_key_stats.json")
    }
}

impl Default for AdaptiveProcessor {
    fn default() -> Self {
        Self::new()
    }
}
