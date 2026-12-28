//! The dictionary half of the sync, as plain computations: what the board's overlay should
//! hold, what to send it, when a full push is the better way, and the conflict rule.
//!
//! keymux is the master of the steno files. The board holds a main dictionary keymux packed
//! (the *base*, remembered as a [`Snapshot`]: every outline and a hash of its text) and an
//! overlay of changes in front of it. What the overlay should hold is the difference between
//! the dictionary as keymux reads its files now and the base: a put for every outline whose
//! text changed or is new, a delete (a tombstone) for every outline gone. Against the overlay as
//! the board has it, that is a few puts, deletes and reverts: one report for a small edit.

use super::state::{OverlayEntry, Snapshot};
use super::wire::{Item, Op, Origin, MAX_BATCH};
use crate::steno::dict::Dictionary;
use std::collections::BTreeMap;

/// More wanted overlay entries than this: a full push instead.
pub const MAX_OVERLAY_ENTRIES: usize = 300;
/// More bytes of overlay records than this (half a bank): a full push instead.
pub const MAX_OVERLAY_BYTES: usize = 14 * 1024;

/// FNV-1a of a translation: the same on every run and every build, so a snapshot keeps.
#[must_use]
pub fn text_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Every outline in force in `dict` and its text's hash.
#[must_use]
pub fn snapshot_of(dict: &Dictionary) -> Snapshot {
    dict.iter()
        .map(|(strokes, text)| (strokes.to_vec(), text_hash(text)))
        .collect()
}

/// What the overlay should say about one outline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    Put(String),
    Delete,
}

/// What the overlay should hold to make `base` read as `dict`: every outline whose text
/// differs from the base's (a put) or that is gone (a delete).
#[must_use]
pub fn wanted(dict: &Dictionary, base: &Snapshot) -> BTreeMap<Vec<u32>, Want> {
    let mut out = BTreeMap::new();
    for (strokes, text) in dict.iter() {
        if base.get(strokes) != Some(&text_hash(text)) {
            out.insert(strokes.to_vec(), Want::Put(text.to_string()));
        }
    }
    for strokes in base.keys() {
        if dict.lookup(strokes).is_none_or(is_deleted) {
            out.insert(strokes.clone(), Want::Delete);
        }
    }
    out
}

const fn is_deleted(text: &str) -> bool {
    text.eq_ignore_ascii_case(crate::steno::dict::DELETED)
        || text.eq_ignore_ascii_case("{plover:deleted}")
}

fn item(strokes: &[u32], want: &Want) -> Item {
    match want {
        Want::Put(text) => Item {
            op: Op::Put,
            origin: Origin::Host,
            strokes: strokes.to_vec(),
            text: text.clone(),
        },
        Want::Delete => Item {
            op: Op::Delete,
            origin: Origin::Host,
            strokes: strokes.to_vec(),
            text: String::new(),
        },
    }
}

/// Whether the wanted overlay is too big for the overlay: more than
/// [`MAX_OVERLAY_ENTRIES`] entries or [`MAX_OVERLAY_BYTES`] of records.
#[must_use]
pub fn too_big(wanted: &BTreeMap<Vec<u32>, Want>) -> bool {
    if wanted.len() > MAX_OVERLAY_ENTRIES {
        return true;
    }
    let bytes: usize = wanted
        .iter()
        .map(|(strokes, want)| item(strokes, want).record_len())
        .sum();
    bytes > MAX_OVERLAY_BYTES
}

/// What to send the overlay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub items: Vec<Item>,
    pub puts: usize,
    pub deletes: usize,
    pub reverts: usize,
    /// Wanted entries the overlay cannot hold (over 10 strokes, text over 1024 bytes, a stroke
    /// 0 or a metadata key): left to the next full push
    pub unfit: usize,
}

impl Plan {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The items that turn `overlay` (the board's live entries) into `wanted`: the puts and deletes
/// that differ, and a revert for every entry no longer wanted.
#[must_use]
pub fn plan(wanted: &BTreeMap<Vec<u32>, Want>, overlay: &[OverlayEntry]) -> Plan {
    let have: BTreeMap<&[u32], &OverlayEntry> = overlay
        .iter()
        .map(|entry| (entry.strokes.as_slice(), entry))
        .collect();
    let mut plan = Plan::default();
    for (strokes, want) in wanted {
        let same = have
            .get(strokes.as_slice())
            .is_some_and(|entry| match want {
                Want::Put(text) => entry.op == Op::Put && entry.text == *text,
                Want::Delete => entry.op == Op::Delete,
            });
        if same {
            continue;
        }
        let item = item(strokes, want);
        if !item.fits() {
            plan.unfit += 1;
            continue;
        }
        match want {
            Want::Put(_) => plan.puts += 1,
            Want::Delete => plan.deletes += 1,
        }
        plan.items.push(item);
    }
    for entry in overlay {
        if !wanted.contains_key(&entry.strokes) {
            plan.reverts += 1;
            plan.items.push(Item {
                op: Op::Revert,
                origin: Origin::Host,
                strokes: entry.strokes.clone(),
                text: String::new(),
            });
        }
    }
    plan
}

/// `items` in batches of at most [`MAX_BATCH`] bytes (the 4 time bytes included).
#[must_use]
pub fn batches(items: &[Item]) -> Vec<Vec<Item>> {
    let mut out: Vec<Vec<Item>> = Vec::new();
    let mut size = 4;
    for item in items {
        let len = item.batch_len();
        if out.is_empty() || size + len > MAX_BATCH {
            out.push(Vec::new());
            size = 4;
        }
        size += len;
        if let Some(batch) = out.last_mut() {
            batch.push(item.clone());
        }
    }
    out
}

/// keymux's copy of the overlay after `items` were applied, the last of them at `last_seq`
/// (each item took the next seq), at `time`.
pub fn apply_to_copy(overlay: &mut Vec<OverlayEntry>, items: &[Item], last_seq: u32, time: u32) {
    let first_seq = last_seq.wrapping_sub(items.len() as u32).wrapping_add(1);
    for (i, item) in items.iter().enumerate() {
        overlay.retain(|entry| entry.strokes != item.strokes);
        if item.op != Op::Revert {
            overlay.push(OverlayEntry {
                strokes: item.strokes.clone(),
                op: item.op,
                text: item.text.clone(),
                origin: item.origin,
                seq: first_seq.wrapping_add(i as u32),
                time,
            });
        }
    }
}

/// Who wins an outline changed on both sides since keymux last looked: the later time; a board
/// time of 0 (made where no keymux gave it the time) counts as later.
#[must_use]
pub const fn board_wins(board_time: u32, host_time: u32) -> bool {
    board_time == 0 || board_time >= host_time
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steno::layout::Layout;

    fn dict(json: &str) -> Dictionary {
        let mut dict = Dictionary::default();
        dict.merge_json(json, &Layout::plover()).unwrap();
        dict
    }

    fn s(outline: &str) -> Vec<u32> {
        Layout::plover().parse_strokes(outline).unwrap()
    }

    #[test]
    fn a_small_edit_is_one_put_and_a_removal_one_delete() {
        let base = snapshot_of(&dict(
            r#"{"KAT": "cat", "TKOG": "dog", "KAT/HROG": "catalog"}"#,
        ));
        let now = dict(r#"{"KAT": "kitty", "KAT/HROG": "catalog", "PWEURD": "bird"}"#);
        let wanted = wanted(&now, &base);
        assert_eq!(wanted.len(), 3);
        assert_eq!(wanted[&s("KAT")], Want::Put("kitty".into()));
        assert_eq!(wanted[&s("PWEURD")], Want::Put("bird".into()));
        assert_eq!(wanted[&s("TKOG")], Want::Delete);
        assert!(!too_big(&wanted));
        let plan = plan(&wanted, &[]);
        assert_eq!((plan.puts, plan.deletes, plan.reverts), (2, 1, 0));
        // One report: the three fit one batch
        assert_eq!(batches(&plan.items).len(), 1);
    }

    #[test]
    fn a_deleted_entry_in_a_file_hides_the_base_entry() {
        let base = snapshot_of(&dict(r#"{"KAT": "cat"}"#));
        let deleted = dict(&format!("{{\"KAT\": \"{}\"}}", crate::steno::dict::DELETED));
        let now = Dictionary::layered([&deleted, &dict(r#"{"KAT": "cat"}"#)]);
        assert_eq!(wanted(&now, &base)[&s("KAT")], Want::Delete);
    }

    #[test]
    fn what_the_overlay_already_holds_is_not_sent_again_and_what_is_unwanted_is_reverted() {
        let base = snapshot_of(&dict(r#"{"KAT": "cat", "TKOG": "dog"}"#));
        let now = dict(r#"{"KAT": "kitty", "TKOG": "dog"}"#);
        let wanted = wanted(&now, &base);
        let overlay = vec![
            OverlayEntry {
                strokes: s("KAT"),
                op: Op::Put,
                text: "kitty".into(),
                origin: Origin::Board,
                seq: 4,
                time: 0,
            },
            OverlayEntry {
                strokes: s("TKOG"),
                op: Op::Delete,
                text: String::new(),
                origin: Origin::Host,
                seq: 5,
                time: 0,
            },
        ];
        let plan = plan(&wanted, &overlay);
        assert_eq!((plan.puts, plan.deletes, plan.reverts), (0, 0, 1));
        assert_eq!(plan.items[0].op, Op::Revert);
        assert_eq!(plan.items[0].strokes, s("TKOG"));
    }

    #[test]
    fn multi_stroke_outlines_go_whole_and_too_long_ones_wait_for_a_full_push() {
        let base = Snapshot::default();
        let now = dict(r#"{"KAT/HROG/-S": "catalogs", "A/A/A/A/A/A/A/A/A/A/A": "eleven"}"#);
        let wanted = wanted(&now, &base);
        let plan = plan(&wanted, &[]);
        assert_eq!(plan.puts, 1);
        assert_eq!(plan.unfit, 1);
        assert_eq!(plan.items[0].strokes, s("KAT/HROG/-S"));
    }

    #[test]
    fn many_changes_or_many_bytes_make_a_full_push() {
        let base = Snapshot::default();
        let mut few = BTreeMap::new();
        let mut many = BTreeMap::new();
        for i in 1..=301u32 {
            many.insert(vec![i], Want::Put("x".into()));
        }
        for i in 1..=20u32 {
            few.insert(vec![i], Want::Put("y".repeat(1000)));
        }
        assert!(too_big(&many));
        assert!(too_big(&few));
        assert!(!too_big(&wanted(&dict(r#"{"KAT": "cat"}"#), &base)));
    }

    #[test]
    fn batches_stay_under_the_limit() {
        let items: Vec<Item> = (1..=40u32)
            .map(|i| Item {
                op: Op::Put,
                origin: Origin::Host,
                strokes: vec![i],
                text: "z".repeat(100),
            })
            .collect();
        let batches = batches(&items);
        assert!(batches.len() > 1);
        for batch in &batches {
            assert!(4 + batch.iter().map(Item::batch_len).sum::<usize>() <= MAX_BATCH);
        }
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), 40);
    }

    #[test]
    fn the_copy_follows_what_was_applied() {
        let mut overlay = Vec::new();
        let put = |strokes: Vec<u32>, text: &str, op| Item {
            op,
            origin: Origin::Host,
            strokes,
            text: text.into(),
        };
        apply_to_copy(
            &mut overlay,
            &[put(vec![1], "a", Op::Put), put(vec![2], "", Op::Delete)],
            11,
            100,
        );
        assert_eq!(overlay.len(), 2);
        assert_eq!((overlay[0].seq, overlay[1].seq), (10, 11));
        apply_to_copy(
            &mut overlay,
            &[put(vec![1], "b", Op::Put), put(vec![2], "", Op::Revert)],
            13,
            101,
        );
        assert_eq!(overlay.len(), 1);
        assert_eq!((overlay[0].text.as_str(), overlay[0].seq), ("b", 12));
    }

    #[test]
    fn the_later_side_wins_and_an_unknown_board_time_counts_as_later() {
        assert!(board_wins(200, 100));
        assert!(!board_wins(100, 200));
        assert!(board_wins(0, 200));
    }
}
