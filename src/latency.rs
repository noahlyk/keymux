//! How long keymux takes for a key: from the moment the kernel stamped the event to the moment
//! what it turned into was sent.
//!
//! It counts the wake-up of the keyboard thread, the keymap and,
//! for steno, the stroke's translation and any wait the output pacer made, so it is keymux's
//! whole share of the delay between a key and the text. `keymux latency` prints it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Upper edge of each bucket, in microseconds; the last bucket has no edge.
const EDGES_US: [u64; 11] = [
    25, 50, 100, 200, 500, 1_000, 2_000, 5_000, 10_000, 20_000, 50_000,
];

static BUCKETS: [AtomicU64; EDGES_US.len() + 1] = [const { AtomicU64::new(0) }; EDGES_US.len() + 1];
static WORST_US: AtomicU64 = AtomicU64::new(0);
static TOTAL_US: AtomicU64 = AtomicU64::new(0);

/// Count one key that took `took`.
pub fn record(took: Duration) {
    let us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    let bucket = EDGES_US
        .iter()
        .position(|&edge| us < edge)
        .unwrap_or(EDGES_US.len());
    BUCKETS[bucket].fetch_add(1, Ordering::Relaxed);
    TOTAL_US.fetch_add(us, Ordering::Relaxed);
    WORST_US.fetch_max(us, Ordering::Relaxed);
}

fn label(us: u64) -> String {
    if us >= 1_000 {
        format!("{} ms", us / 1_000)
    } else {
        format!("{us} µs")
    }
}

/// The counts so far as text: how many keys, the average, the worst, the share under each
/// edge and the 50th, 99th and 99.9th percentile (the upper edge of the bucket they fall in).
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
        "{keys} keys, average {} µs, worst {}\n  50% {}\n  99% {}\n  99.9% {}\n\n",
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
}
