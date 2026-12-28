//! Plover HID: a steno machine on its own USB HID interface, as Plover reads it.
//!
//! The protocol is dnaq/plover-machine-hid's, now part of Plover itself
//! (`plover/machine/plover_hid.py`), and QMK and RMK send it the same way. A device says it
//! speaks it with a top-level collection of usage page `0xFF50`, usage `0x4C56` in its report
//! descriptor. It sends input report `0x50`: the report ID, then eight bytes, a 64-bit bitmap of
//! the keys down now, sent whenever a key goes down or up. The host builds the strokes.
//!
//! **Bit order:** the eight bytes are one big-endian number and key `i` of [`KEY_NAMES`] is its
//! bit `63 - i`: `S1-` is the top bit of the first byte, `X26` the bottom bit of the last.
//! `S- T- K-` is `50 E0 00 00 00 00 00 00 00`. This is Plover's reading
//! (`int.from_bytes(report[1:9], 'big')` and `key_state >> (63 - i) & 1`), QMK's
//! (`data[button / 8] |= 1 << (7 - button % 8)`) and RMK's.
//!
//! Here: the key names, a report to the keys down ([`parse_report`]), the descriptor match
//! ([`top_level_usages`], [`is_plover_hid`]), the machine's keys onto a steno layer's keys
//! ([`KeyMap`]), and finding the devices in sysfs ([`find`]).

use crate::steno::layout::Layout;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Usage page (vendor defined; with the usage it spells "STN").
pub const USAGE_PAGE: u16 = 0xFF50;
/// Usage.
pub const USAGE: u16 = 0x4C56;
/// The report ID of the key bitmap.
pub const REPORT_ID: u8 = 0x50;
/// Bytes of a report: the ID and the bitmap.
pub const REPORT_LEN: usize = 9;

/// The protocol's 64 keys, key 0 first: the bits of [`parse_report`]'s result.
#[rustfmt::skip]
pub const KEY_NAMES: [&str; 64] = [
    "S1-", "T-", "K-", "P-", "W-", "H-", "R-", "A-", "O-", "*1", "-E", "-U",
    "-F", "-R", "-P", "-B", "-L", "-G", "-T", "-S", "-D", "-Z", "#1",
    "S2-", "*2", "*3", "*4", "#2", "#3", "#4", "#5", "#6", "#7", "#8", "#9", "#A", "#B", "#C",
    "X1", "X2", "X3", "X4", "X5", "X6", "X7", "X8", "X9", "X10", "X11", "X12", "X13",
    "X14", "X15", "X16", "X17", "X18", "X19", "X20", "X21", "X22", "X23", "X24", "X25", "X26",
];

/// The keys down in a report, bit `i` for key `i` of [`KEY_NAMES`]. `None` for a report that
/// is not the key bitmap (another report ID, or too short); bytes past the bitmap are ignored,
/// as Plover ignores them.
#[must_use]
pub fn parse_report(report: &[u8]) -> Option<u64> {
    if report.len() < REPORT_LEN || report[0] != REPORT_ID {
        return None;
    }
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&report[1..REPORT_LEN]);
    // Key i is bit 63 - i of the big-endian number: reversed, it is bit i
    Some(u64::from_be_bytes(bytes).reverse_bits())
}

/// The report a machine sends with `keys` down (bit `i` for key `i`): [`parse_report`]'s inverse.
#[must_use]
pub fn encode_report(keys: u64) -> [u8; REPORT_LEN] {
    let mut report = [0u8; REPORT_LEN];
    report[0] = REPORT_ID;
    report[1..].copy_from_slice(&keys.reverse_bits().to_be_bytes());
    report
}

/// The key of a protocol name (`"S1-"`, `"X26"`).
#[must_use]
pub fn key_index(name: &str) -> Option<usize> {
    KEY_NAMES.iter().position(|key| *key == name)
}

/// The `(usage page, usage)` of every top-level collection of a HID report descriptor, in order.
///
/// That is what hidapi reports a device's usage as, and so what Plover matches on. A usage given
/// as four bytes carries its own page. A descriptor that ends early yields what came before.
#[must_use]
pub fn top_level_usages(descriptor: &[u8]) -> Vec<(u16, u16)> {
    let mut found = Vec::new();
    let mut page: u32 = 0;
    // Push and Pop of the global state: only the usage page matters here
    let mut pushed: Vec<u32> = Vec::new();
    // The local Usage items since the last main item: (value, bytes)
    let mut usages: Vec<(u32, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut at = 0;
    while at < descriptor.len() {
        let prefix = descriptor[at];
        if prefix == 0xFE {
            // A long item: its size, its tag, its data. No standard one exists; skip it
            let Some(&size) = descriptor.get(at + 1) else {
                break;
            };
            at += 3 + usize::from(size);
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => usize::from(n),
        };
        let Some(data) = descriptor.get(at + 1..at + 1 + size) else {
            break;
        };
        let value = data
            .iter()
            .rev()
            .fold(0u32, |value, &byte| (value << 8) | u32::from(byte));
        let kind = (prefix >> 2) & 0x03;
        let tag = prefix >> 4;
        match (kind, tag) {
            // Main: Collection, End Collection; any main item ends the local items before it
            (0, tag) => {
                if tag == 0x0A {
                    if depth == 0 {
                        if let Some(&(usage, bytes)) = usages.first() {
                            let (usage_page, usage) = if bytes == 4 {
                                (usage >> 16, usage & 0xFFFF)
                            } else {
                                (page, usage)
                            };
                            found.push((usage_page as u16, usage as u16));
                        }
                    }
                    depth += 1;
                } else if tag == 0x0C {
                    depth = depth.saturating_sub(1);
                }
                usages.clear();
            }
            // Global: Usage Page, Push, Pop
            (1, 0x00) => page = value,
            (1, 0x0A) => pushed.push(page),
            (1, 0x0B) => page = pushed.pop().unwrap_or(page),
            // Local: Usage
            (2, 0x00) => usages.push((value, size)),
            _ => {}
        }
        at += 1 + size;
    }
    found
}

/// Whether a report descriptor has the Plover HID collection.
#[must_use]
pub fn is_plover_hid(descriptor: &[u8]) -> bool {
    top_level_usages(descriptor).contains(&(USAGE_PAGE, USAGE))
}

/// The steno layer key a protocol key is unless the config says otherwise: the two `S-` keys
/// are `S-`, every `*` is `*` and every `#` is `#` (as Plover's own Plover HID keymap has it),
/// the other steno keys are themselves, and `X1` .. `X26` are nothing.
fn default_target(name: &str) -> Option<&str> {
    match name {
        "S1-" | "S2-" => Some("S-"),
        _ if name.starts_with('*') => Some("*"),
        _ if name.starts_with('#') => Some("#"),
        _ if name.starts_with('X') => None,
        _ => Some(name),
    }
}

/// Which stroke bits of a steno layer each machine key presses: the default (see
/// [`default_target`]) with the config's `plover_hid.keys` on top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyMap {
    bits: [u32; 64],
}

impl KeyMap {
    /// The map onto `layout` (the steno layer's: Plover's keys and its `extra_keys`).
    /// `overrides` is the config's `plover_hid.keys`: a protocol key name to the layer's key
    /// names it presses, separated by spaces (`"X1": "+"`, `"#1": "# S-"`), or `""` for none.
    ///
    /// # Errors
    /// One message per problem: a name that is not a protocol key, a key the layout lacks.
    pub fn new(layout: &Layout, overrides: &BTreeMap<String, String>) -> Result<Self, Vec<String>> {
        let mut errors = Vec::new();
        for name in overrides.keys() {
            if key_index(name).is_none() {
                errors.push(format!(
                    "plover_hid.keys: \"{name}\" is not a Plover HID key (S1- T- K- P- W- H- R- \
                     A- O- *1 -E -U -F -R -P -B -L -G -T -S -D -Z #1 S2- *2 *3 *4 #2 .. #9 #A #B \
                     #C X1 .. X26)"
                ));
            }
        }
        let mut bits = [0u32; 64];
        for (index, name) in KEY_NAMES.iter().enumerate() {
            let targets: Vec<&str> = overrides.get(*name).map_or_else(
                || default_target(name).into_iter().collect(),
                |text| text.split_whitespace().collect(),
            );
            for target in targets {
                match layout.slot_by_name(target) {
                    Some(slot) => bits[index] |= 1 << slot,
                    None => errors.push(format!(
                        "plover_hid.keys: \"{name}\" is set to \"{target}\", which is not a key of \
                         the steno layer (its keys: Plover's 23 and its extra_keys)"
                    )),
                }
            }
        }
        if errors.is_empty() {
            Ok(Self { bits })
        } else {
            Err(errors)
        }
    }

    /// The stroke bits the machine keys `down` press (bit `i` for key `i`).
    #[must_use]
    pub fn stroke_bits(&self, down: u64) -> u32 {
        (0..64)
            .filter(|i| down & (1 << i) != 0)
            .fold(0, |bits, i| bits | self.bits[i])
    }
}

/// The lykboard's keys that Plover HID has no key for.
///
/// As the board sends them (its `steno_common::plover::MAP`): the join keys on `X1` and `X2`, the vowel key on `X3`. Each
/// is added to `overrides` (the config's `plover_hid.keys`, which win) where `layout` has the
/// key it presses.
#[must_use]
pub fn lykboard_keys(
    layout: &Layout,
    overrides: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut keys = overrides.clone();
    for (machine_key, layer_key) in [("X1", "+"), ("X2", "+"), ("X3", "ə")] {
        if layout.slot_by_name(layer_key).is_some() {
            keys.entry(machine_key.to_string())
                .or_insert_with(|| layer_key.to_string());
        }
    }
    keys
}

/// A Plover HID device found in sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Its node, `/dev/hidrawN`
    pub node: PathBuf,
    /// The name the device gives (`HID_NAME`), for the logs and the virtual keyboard
    pub name: String,
}

/// The `HID_NAME` of a HID device's `uevent` text.
fn hid_name(uevent: &str) -> Option<&str> {
    uevent
        .lines()
        .find_map(|line| line.strip_prefix("HID_NAME="))
        .filter(|name| !name.is_empty())
}

/// Every hidraw node in `sys_class_hidraw` (`/sys/class/hidraw`) whose report descriptor has
/// the Plover HID collection, as nodes in `dev` (`/dev`), in node order.
#[must_use]
pub fn find_in(sys_class_hidraw: &Path, dev: &Path) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(sys_class_hidraw) else {
        return Vec::new();
    };
    let mut nodes: Vec<_> = entries.flatten().map(|entry| entry.file_name()).collect();
    nodes.sort();
    nodes
        .into_iter()
        .filter_map(|node| {
            let device = sys_class_hidraw.join(&node).join("device");
            let descriptor = std::fs::read(device.join("report_descriptor")).ok()?;
            if !is_plover_hid(&descriptor) {
                return None;
            }
            let uevent = std::fs::read_to_string(device.join("uevent")).unwrap_or_default();
            Some(Found {
                node: dev.join(&node),
                name: hid_name(&uevent).unwrap_or("Plover HID").to_string(),
            })
        })
        .collect()
}

/// [`find_in`] on the real sysfs.
#[must_use]
pub fn find() -> Vec<Found> {
    find_in(Path::new("/sys/class/hidraw"), Path::new("/dev"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    /// The descriptor of the protocol's README, byte for byte (the lykboard sends it too).
    #[rustfmt::skip]
    const DESCRIPTOR: [u8; 25] = [
        0x06, 0x50, 0xFF, 0x0A, 0x56, 0x4C, 0xA1, 0x02, 0x85, 0x50, 0x25, 0x01, 0x75, 0x01,
        0x95, 0x40, 0x05, 0x0A, 0x19, 0x00, 0x29, 0x3F, 0x81, 0x02, 0xC0,
    ];

    /// A boot keyboard's descriptor (generic desktop, keyboard), shortened to its collection.
    #[rustfmt::skip]
    const KEYBOARD: [u8; 12] = [
        0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7,
    ];

    fn keys(names: &[&str]) -> u64 {
        names
            .iter()
            .fold(0, |bits, name| bits | 1 << key_index(name).unwrap())
    }

    #[test]
    fn the_key_order_is_plovers() {
        let first = "S1- T- K- P- W- H- R- A- O- *1 -E -U -F -R -P -B -L -G -T -S -D -Z #1 \
                     S2- *2 *3 *4 #2 #3 #4 #5 #6 #7 #8 #9 #A #B #C";
        let first: Vec<&str> = first.split_whitespace().collect();
        assert_eq!(&KEY_NAMES[..38], &first[..]);
        for (i, name) in KEY_NAMES[38..].iter().enumerate() {
            assert_eq!(*name, format!("X{}", i + 1));
        }
        for (i, name) in KEY_NAMES.iter().enumerate() {
            assert_eq!(key_index(name), Some(i), "{name} twice");
        }
    }

    #[test]
    fn a_report_is_read_big_endian_with_s1_the_top_bit() {
        // Plover's reading: S- T- K- is the top three bits of the first byte
        assert_eq!(
            parse_report(&[0x50, 0xE0, 0, 0, 0, 0, 0, 0, 0]),
            Some(keys(&["S1-", "T-", "K-"]))
        );
        // X26 is the bottom bit of the last byte
        assert_eq!(
            parse_report(&[0x50, 0, 0, 0, 0, 0, 0, 0, 0x01]),
            Some(keys(&["X26"]))
        );
        // *1 is key 9: the second byte's top bit but one
        assert_eq!(
            parse_report(&[0x50, 0, 0x40, 0, 0, 0, 0, 0, 0]),
            Some(keys(&["*1"]))
        );
        assert_eq!(parse_report(&[0x50; 9]).map(u64::count_ones), Some(16));
        assert_eq!(parse_report(&[0x50, 0, 0, 0, 0, 0, 0, 0, 0]), Some(0));
    }

    #[test]
    fn other_reports_are_not_key_bitmaps() {
        assert_eq!(parse_report(&[0x01, 0xE0, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(parse_report(&[0x50, 0xE0, 0, 0]), None);
        assert_eq!(parse_report(&[]), None);
        // Longer is fine: what follows the bitmap is ignored
        assert_eq!(
            parse_report(&[0x50, 0x80, 0, 0, 0, 0, 0, 0, 0, 0xFF]),
            Some(keys(&["S1-"]))
        );
    }

    #[test]
    fn encoding_and_parsing_agree() {
        for bits in [0, 1, 1 << 63, 0x0123_4567_89AB_CDEF, u64::MAX] {
            assert_eq!(parse_report(&encode_report(bits)), Some(bits));
        }
        assert_eq!(
            encode_report(keys(&["S1-", "T-", "K-"])),
            [0x50, 0xE0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn the_readmes_descriptor_is_plover_hid() {
        assert_eq!(top_level_usages(&DESCRIPTOR), vec![(0xFF50, 0x4C56)]);
        assert!(is_plover_hid(&DESCRIPTOR));
    }

    #[test]
    fn a_keyboard_is_not_plover_hid() {
        assert_eq!(top_level_usages(&KEYBOARD), vec![(0x01, 0x06)]);
        assert!(!is_plover_hid(&KEYBOARD));
        assert!(!is_plover_hid(&[]));
    }

    #[test]
    fn a_second_top_level_collection_is_found_too() {
        // A keyboard and the steno machine in one descriptor; the keyboard's collection closed
        let mut both = KEYBOARD.to_vec();
        both.push(0xC0);
        both.extend_from_slice(&DESCRIPTOR);
        assert_eq!(
            top_level_usages(&both),
            vec![(0x01, 0x06), (0xFF50, 0x4C56)]
        );
        assert!(is_plover_hid(&both));
    }

    #[test]
    fn a_nested_collection_is_not_top_level() {
        // Generic desktop keyboard, then inside it a logical collection with the steno usage
        let mut nested = KEYBOARD.to_vec();
        nested.extend_from_slice(&DESCRIPTOR);
        nested.push(0xC0);
        assert_eq!(top_level_usages(&nested), vec![(0x01, 0x06)]);
        assert!(!is_plover_hid(&nested));
    }

    #[test]
    fn a_four_byte_usage_carries_its_page() {
        // Usage (0xFF50_4C56) with no usage page item, then a collection
        let extended = [0x0B, 0x56, 0x4C, 0x50, 0xFF, 0xA1, 0x01, 0xC0];
        assert!(is_plover_hid(&extended));
    }

    #[test]
    fn push_and_pop_keep_the_usage_page() {
        // Page 0xFF50, push, page 1, pop: back to 0xFF50 for the usage
        let pushed = [
            0x06, 0x50, 0xFF, 0xA4, 0x05, 0x01, 0xB4, 0x0A, 0x56, 0x4C, 0xA1, 0x02, 0xC0,
        ];
        assert!(is_plover_hid(&pushed));
    }

    #[test]
    fn a_cut_short_descriptor_is_read_up_to_the_cut() {
        assert_eq!(top_level_usages(&DESCRIPTOR[..7]), vec![]);
        assert_eq!(top_level_usages(&DESCRIPTOR[..8]), vec![(0xFF50, 0x4C56)]);
        // A long item that runs past the end
        assert_eq!(top_level_usages(&[0xFE, 0x10, 0x00]), vec![]);
    }

    fn plover() -> Layout {
        Layout::plover()
    }

    fn stroke(text: &str) -> u32 {
        plover().parse_stroke(text).unwrap()
    }

    #[test]
    fn by_default_the_machine_keys_are_plovers_keys() {
        let map = KeyMap::new(&plover(), &BTreeMap::new()).unwrap();
        assert_eq!(map.stroke_bits(keys(&["K-", "A-", "-T"])), stroke("KAT"));
        // Both S keys are S-, every star is *, every number key is #
        assert_eq!(map.stroke_bits(keys(&["S1-"])), stroke("S"));
        assert_eq!(map.stroke_bits(keys(&["S2-"])), stroke("S"));
        assert_eq!(map.stroke_bits(keys(&["S1-", "S2-"])), stroke("S"));
        for star in ["*1", "*2", "*3", "*4"] {
            assert_eq!(map.stroke_bits(keys(&[star])), stroke("*"));
        }
        for number in ["#1", "#2", "#9", "#A", "#B", "#C"] {
            assert_eq!(map.stroke_bits(keys(&[number])), stroke("#"));
        }
        // The extra keys are nothing until the config names them
        assert_eq!(map.stroke_bits(keys(&["X1", "X2", "X26"])), 0);
        // All 23 of Plover's keys
        let all: Vec<&str> = KEY_NAMES[..23].to_vec();
        assert_eq!(map.stroke_bits(keys(&all)).count_ones(), 23);
    }

    #[test]
    fn the_config_maps_an_extra_key_onto_a_layer_key() {
        let layout = Layout::plover_with_joins(&['+'], &['+']).unwrap();
        let overrides = BTreeMap::from([
            ("X1".to_string(), "+".to_string()),
            ("X2".to_string(), "+".to_string()),
            ("#1".to_string(), String::new()),
            ("*4".to_string(), "* -Z".to_string()),
        ]);
        let map = KeyMap::new(&layout, &overrides).unwrap();
        let plus = 1u32 << layout.slot_by_name("+").unwrap();
        assert_eq!(map.stroke_bits(keys(&["X1"])), plus);
        assert_eq!(map.stroke_bits(keys(&["X2"])), plus);
        assert_eq!(map.stroke_bits(keys(&["#1"])), 0);
        assert_eq!(
            map.stroke_bits(keys(&["*4"])),
            layout.parse_stroke("*Z").unwrap()
        );
        // The rest keep their default
        assert_eq!(
            map.stroke_bits(keys(&["#2"])),
            layout.parse_stroke("#").unwrap()
        );
    }

    #[test]
    fn a_wrong_key_name_is_an_error() {
        let overrides = BTreeMap::from([
            ("Y1".to_string(), "S-".to_string()),
            ("X1".to_string(), "+".to_string()),
        ]);
        let errors = KeyMap::new(&plover(), &overrides).unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("\"Y1\" is not a Plover HID key"));
        assert!(errors[1].contains("\"X1\" is set to \"+\""));
    }

    #[test]
    fn plover_hid_nodes_are_found_by_their_descriptor() {
        let dir = TestDir::new("keymux-plover-hid-find");
        let class = dir.join("class/hidraw");
        for (node, descriptor, uevent) in [
            ("hidraw0", &KEYBOARD[..], "HID_NAME=Some Keyboard\n"),
            (
                "hidraw1",
                &DESCRIPTOR[..],
                "HID_ID=0003:00001209:0000C001\nHID_NAME=lykboard\n",
            ),
            (
                "hidraw2",
                &DESCRIPTOR[..],
                "HID_ID=0003:0000FEED:00001337\n",
            ),
        ] {
            let device = class.join(node).join("device");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::write(device.join("report_descriptor"), descriptor).unwrap();
            std::fs::write(device.join("uevent"), uevent).unwrap();
        }
        // A node whose descriptor cannot be read is passed over
        std::fs::create_dir_all(class.join("hidraw3/device")).unwrap();
        assert_eq!(
            find_in(&class, Path::new("/dev")),
            vec![
                Found {
                    node: PathBuf::from("/dev/hidraw1"),
                    name: "lykboard".to_string()
                },
                Found {
                    node: PathBuf::from("/dev/hidraw2"),
                    name: "Plover HID".to_string()
                },
            ]
        );
        assert_eq!(find_in(&dir.join("nothing"), Path::new("/dev")), vec![]);
    }

    #[test]
    fn a_lykboards_lyk_keys_press_the_layers_join_and_vowel_keys_and_the_config_wins() {
        let layout = Layout::plover_with_joins(&['+', 'ə'], &['+']).unwrap();
        let keys = lykboard_keys(&layout, &BTreeMap::new());
        assert_eq!(keys["X1"], "+");
        assert_eq!(keys["X2"], "+");
        assert_eq!(keys["X3"], "ə");
        let map = KeyMap::new(&layout, &keys).unwrap();
        let plus = 1 << layout.slot_by_name("+").unwrap();
        assert_eq!(map.stroke_bits(1 << key_index("X1").unwrap()), plus);
        assert_eq!(map.stroke_bits(1 << key_index("X2").unwrap()), plus);
        // The config's own say wins, and a layer without the key gets nothing for it
        let mine = BTreeMap::from([("X1".to_string(), String::new())]);
        assert_eq!(lykboard_keys(&layout, &mine)["X1"], "");
        let plover = lykboard_keys(&Layout::plover(), &BTreeMap::new());
        assert!(plover.is_empty());
    }
}
