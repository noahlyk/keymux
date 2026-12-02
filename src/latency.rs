//! How long keymux takes for a key: from the moment the kernel stamped the event to the moment
//! what it turned into was sent.
//!
//! It counts the wake-up of the keyboard thread, the keymap and, for steno, the stroke's
//! translation: keymux's own share of the delay between a key and the text.
//!
//! Waits made on purpose are counted apart, by what was waited on, so a slow key can be told
//! from a key that was held back: the output pacer, a plugin's reading, the unicode helper.
//! `keymux latency` prints both.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// What a keyboard thread waited on, on purpose, while a key was being handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// The output pacer: earlier output had to be read before more could be sent
    Output = 0,
    /// A plugin reading a stroke the dictionary does not have, up to `plugin_deadline_ms`
    Plugin = 1,
    /// The user's unicode helper typing a character the virtual keyboard has no key for
    Helper = 2,
}

const WAITS: [(Wait, &str); 3] = [
    (Wait::Output, "output pacing"),
    (Wait::Plugin, "plugin reading"),
    (Wait::Helper, "unicode helper"),
];

/// Keys that waited, the total and the longest wait, for one kind of wait.
struct Waited {
    keys: AtomicU64,
    total_us: AtomicU64,
    worst_us: AtomicU64,
}

static WAITED: [Waited; WAITS.len()] = [const {
    Waited {
        keys: AtomicU64::new(0),
        total_us: AtomicU64::new(0),
        worst_us: AtomicU64::new(0),
    }
}; WAITS.len()];

thread_local! {
    /// What the key this thread is handling has waited so far, per kind, in microseconds
    static THIS_KEY: Cell<[u64; WAITS.len()]> = const { Cell::new([0; WAITS.len()]) };
}

/// A key starts: nothing waited on its behalf yet.
pub fn begin() {
    THIS_KEY.set([0; WAITS.len()]);
}

/// The key this thread is handling waited `took` on `what`, on purpose.
pub fn waited(what: Wait, took: Duration) {
    let us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    let mut waits = THIS_KEY.get();
    waits[what as usize] = waits[what as usize].saturating_add(us);
    THIS_KEY.set(waits);
}

/// Sleep until `at`, counted as a wait on `what`. Returns at once when `at` has passed.
pub fn sleep_until(what: Wait, at: std::time::Instant) {
    if let Some(wait) = at.checked_duration_since(std::time::Instant::now()) {
        std::thread::sleep(wait);
        waited(what, wait);
    }
}

/// Upper edge of each bucket, in microseconds; the last bucket has no edge.
const EDGES_US: [u64; 11] = [
    25, 50, 100, 200, 500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000,
];

static BUCKETS: [AtomicU64; EDGES_US.len() + 1] = [const { AtomicU64::new(0) }; EDGES_US.len() + 1];
static WORST_US: AtomicU64 = AtomicU64::new(0);
static TOTAL_US: AtomicU64 = AtomicU64::new(0);

/// Count one key that took `took` from the kernel's stamp to its output, waits included:
/// what was waited on purpose since [`begin`] is counted apart, and the rest is keymux's own.
pub fn record(took: Duration) {
    let waits = THIS_KEY.replace([0; WAITS.len()]);
    for (kind, &us) in waits.iter().enumerate() {
        if us > 0 {
            WAITED[kind].keys.fetch_add(1, Ordering::Relaxed);
            WAITED[kind].total_us.fetch_add(us, Ordering::Relaxed);
            WAITED[kind].worst_us.fetch_max(us, Ordering::Relaxed);
        }
    }
    let us = u64::try_from(took.as_micros())
        .unwrap_or(u64::MAX)
        .saturating_sub(waits.iter().sum());
    let bucket = EDGES_US
        .iter()
        .position(|&edge| us < edge)
        .unwrap_or(EDGES_US.len());
    BUCKETS[bucket].fetch_add(1, Ordering::Relaxed);
    TOTAL_US.fetch_add(us, Ordering::Relaxed);
    WORST_US.fetch_max(us, Ordering::Relaxed);
}

fn label(us: u64) -> String {
    if us >= 10_000 {
        format!("{} ms", us / 1_000)
    } else if us >= 1_000 {
        format!("{:.1} ms", us as f64 / 1_000.0)
    } else {
        format!("{us} µs")
    }
}

/// The counts so far as text.
///
/// How many keys, keymux's own time for them (the average, the worst, the 50th, 99th and
/// 99.9th percentile as the upper edge of the bucket they fall in, and the share under each
/// edge), then the waits made on purpose, by kind.
pub fn report() -> String {
    let counts: Vec<u64> = BUCKETS.iter().map(|b| b.load(Ordering::Relaxed)).collect();
    let keys: u64 = counts.iter().sum();
    if keys == 0 {
        return "No keys seen yet.\n".to_string();
    }
    let percentile = |share: f64| {
        let want = (keys as f64 * share).ceil() as u64;
        let mut seen = 0;
        for (i, count) in counts.iter().enumerate() {
            seen += count;
            if seen >= want {
                return EDGES_US.get(i).map_or_else(
                    || format!("over {}", label(EDGES_US[EDGES_US.len() - 1])),
                    |&edge| format!("under {}", label(edge)),
                );
            }
        }
        String::new()
    };
    let mut out = format!(
        "{keys} keys, average {} µs, worst {} (keymux's own time, waits below not counted)\n  50% {}\n  99% {}\n  99.9% {}\n\n",
        TOTAL_US.load(Ordering::Relaxed) / keys,
        label(WORST_US.load(Ordering::Relaxed)),
        percentile(0.5),
        percentile(0.99),
        percentile(0.999),
    );
    for (i, count) in counts.iter().enumerate() {
        let name = EDGES_US.get(i).map_or_else(
            || format!("over {}", label(EDGES_US[EDGES_US.len() - 1])),
            |&edge| format!("under {}", label(edge)),
        );
        out.push_str(&format!("  {name:>12}  {count}\n"));
    }
    out.push_str("\nWaits made on purpose:\n");
    for (kind, name) in WAITS {
        let waited = &WAITED[kind as usize];
        let count = waited.keys.load(Ordering::Relaxed);
        if count == 0 {
            out.push_str(&format!("  {name:>14}  none\n"));
            continue;
        }
        out.push_str(&format!(
            "  {name:>14}  {count} keys, average {}, worst {}\n",
            label(waited.total_us.load(Ordering::Relaxed) / count),
            label(waited.worst_us.load(Ordering::Relaxed)),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_lands_in_the_bucket_for_its_time_and_the_worst_is_kept() {
        record(Duration::from_micros(10));
        record(Duration::from_micros(120));
        record(Duration::from_millis(3));
        let text = report();
        assert!(text.contains("keys, average"), "{text}");
        assert!(WORST_US.load(Ordering::Relaxed) >= 3_000);
        assert!(text.contains("under 25 µs"), "{text}");
    }

    #[test]
    fn a_wait_made_on_purpose_is_counted_apart_from_the_keys_own_time() {
        begin();
        waited(Wait::Plugin, Duration::from_millis(30));
        record(Duration::from_micros(30_040));
        // 40 µs of its own: nowhere near the 30 ms it was held back
        assert!(
            WAITED[Wait::Plugin as usize]
                .worst_us
                .load(Ordering::Relaxed)
                >= 30_000
        );
        let text = report();
        assert!(text.contains("plugin reading"), "{text}");
        // The next key starts clean
        record(Duration::from_micros(10));
        assert_eq!(
            WAITED[Wait::Plugin as usize].keys.load(Ordering::Relaxed),
            1
        );
    }
}
