//! The lykboard's vendor HID messages keymux speaks, byte for byte: 64-byte reports, no report
//! id, every number little endian.
//!
//! Ported from the board's own codecs (`firmware/protocol/src/tagteam.rs`) and its spec
//! (`docs/board-sync.md`, tag-team version 3): the hello (`0x80`), the brain status (`0x84`),
//! the dictionary overlay (`0x88`-`0x8C`), the settings fingerprint (`0x8D`), the handed-off
//! stroke (`0x8E`) and the host heartbeat (`0x62`, protocol 5). A request is one report, byte 0
//! its command; its answer is one report with the same byte 0 and a status in byte 1 (the hello
//! answers with a hello instead). Reports the board sends unasked (events `0x70`-`0x7F`,
//! `0x81`, `0x82`, `0x86`, `0x8E`) are told apart by [`is_unasked`].

/// Bytes in a report on the vendor interface.
pub const REPORT_LEN: usize = 64;

/// One report.
pub type Report = [u8; REPORT_LEN];

/// The tag-team version keymux speaks.
pub const TAGTEAM_VERSION: u8 = 3;

/// Command bytes.
pub mod cmd {
    /// The host heartbeat (protocol 5): keymux is there.
    pub const HEARTBEAT: u8 = 0x62;
    /// Activate a profile slot (RAM only), protocol 2/5.
    pub const ACTIVATE_PROFILE: u8 = 0x41;
    /// The game mode flag alone (the board's firmware of late 2026; older answers unknown).
    pub const GAME_MODE: u8 = 0x6E;
    /// Board events (protocol 5), unasked: the first and the last.
    pub const EVENT_FIRST: u8 = 0x70;
    /// Event: the board's active profile changed, `[2]` the slot (sent at once, unasked)
    pub const EVENT_PROFILE: u8 = 0x70;
    pub const EVENT_LAST: u8 = 0x7F;
    pub const HELLO: u8 = 0x80;
    pub const UNICODE: u8 = 0x81;
    pub const SOLVER_OFFLOAD: u8 = 0x82;
    pub const BRAIN_UPDATE: u8 = 0x83;
    pub const BRAIN_STATUS: u8 = 0x84;
    pub const STENO_COMMAND: u8 = 0x86;
    pub const DICT_STATUS: u8 = 0x88;
    pub const DICT_WRITE: u8 = 0x89;
    pub const DICT_GET: u8 = 0x8A;
    pub const DICT_LIST: u8 = 0x8B;
    pub const DICT_CLEAR: u8 = 0x8C;
    pub const SETTINGS_FINGERPRINT: u8 = 0x8D;
    pub const STROKE: u8 = 0x8E;
    /// What a stroke the board's brain translated typed, unasked ([`super::Echo`]).
    pub const STROKE_ECHO: u8 = 0x8F;
    /// What reached the PC besides the board, for its brain's record of the text ([`super::host_keys`]).
    pub const HOST_KEYS: u8 = 0x90;
    /// The PC's volume, microphone and display brightness, for the board's knob meters
    /// ([`super::host_levels`]).
    pub const HOST_LEVELS: u8 = 0x91;
    /// Strokes to keymux (`0x8E`) while one of its windows is open ([`super::capture`]).
    pub const CAPTURE: u8 = 0x92;
}

/// Status bytes of the board's answers.
pub mod status {
    pub const OK: u8 = 0;
    pub const UNKNOWN_COMMAND: u8 = 1;
    pub const BAD_ARGUMENT: u8 = 5;
    /// `ActivateProfile` while an on-board profile key holds the override.
    pub const OVERRIDDEN: u8 = 12;
    pub const NO_BRAIN: u8 = 15;
    /// Another request is in flight: send the same report again.
    pub const BUSY: u8 = 16;
    /// The brain refused; byte 2 says why ([`super::brain_code`]).
    pub const BRAIN: u8 = 17;
    pub const TIMEOUT: u8 = 18;
    /// The brain's firmware has no overlay.
    pub const UNSUPPORTED: u8 = 19;
}

/// Why the brain refused an overlay request (byte 2 with [`status::BRAIN`]).
pub mod brain_code {
    pub const BAD_REQUEST: u8 = 1;
    pub const FULL: u8 = 2;
    pub const FLASH: u8 = 3;
    pub const CONFLICT: u8 = 4;
    pub const NO_REGION: u8 = 5;
    pub const BATCH_ORDER: u8 = 6;
    pub const TOO_LONG: u8 = 7;
}

/// Capability bits of the hello. A job runs only when both sides set its bit.
pub mod caps {
    pub const CMD_KEYS: u32 = 1 << 0;
    pub const PROFILE_EVENTS: u32 = 1 << 1;
    pub const UNICODE: u32 = 1 << 2;
    /// The board runs steno itself: keymux passes its keys through untouched.
    pub const STENO_ON_BOARD: u32 = 1 << 3;
    pub const SOLVER_OFFLOAD: u32 = 1 << 4;
    pub const BRAIN_UPDATE: u32 = 1 << 5;
    pub const ROM_LOADER: u32 = 1 << 6;
    /// The brain has a dictionary overlay (`0x88`-`0x8C`).
    pub const DICT_OVERLAY: u32 = 1 << 7;
    /// What the board types is final: it runs the keymaps, layers and mod-taps itself.
    pub const BOARD_KEYMAP: u32 = 1 << 8;
    /// During a full dictionary push the board sends its strokes to keymux (`0x8E`).
    pub const STROKE_HANDOFF: u32 = 1 << 9;
    /// The board answers the settings fingerprint (`0x8D`).
    pub const SETTINGS_SYNC: u32 = 1 << 10;
    /// The board reports what each stroke typed (`0x8F`), for keymux's overlay.
    pub const STROKE_ECHO: u32 = 1 << 11;
    /// The board mirrors its steno keys on Plover HID (its interface 7) as they change.
    ///
    /// Its brain types as ever; keymux reads the reports for the overlay only. Asked for only
    /// while keymux reads that interface (the session's `Hooks::mirror_ready`).
    pub const KEYS_MIRROR: u32 = 1 << 12;

    /// keymux tells the board when its steno history forgets what is on screen (0x90).
    ///
    /// A focus change, a mouse click (`journal::fence_all`, `journal::distrust_all`): the board's
    /// own history (on its brain) does the same.
    pub const HOST_KEYS: u32 = 1 << 13;

    /// keymux sends the PC's levels for the board's knob meters (0x91): the board shows the
    /// volume, microphone and display brightness knobs' meter from them, and no meter without.
    pub const HOST_LEVELS: u32 = 1 << 14;

    /// keymux takes the board's strokes while its lookup or add window is open (0x92): the board
    /// types nothing for them.
    pub const STROKE_CAPTURE: u32 = 1 << 15;

    /// What keymux implements: it backs off the board's keyboard (steno on the board, the
    /// board's keymap), keeps its dictionary and settings in step, and types handed-off strokes.
    pub const KEYMUX: u32 = STENO_ON_BOARD
        | DICT_OVERLAY
        | BOARD_KEYMAP
        | STROKE_HANDOFF
        | SETTINGS_SYNC
        | STROKE_ECHO
        | HOST_KEYS
        | HOST_LEVELS
        | STROKE_CAPTURE;

    /// The names of the bits, bit 0 first.
    pub const NAMES: [&str; 16] = [
        "cmd-keys",
        "profile-events",
        "unicode",
        "steno-on-board",
        "solver-offload",
        "brain-update",
        "rom-loader",
        "dict-overlay",
        "board-keymap",
        "stroke-handoff",
        "settings-sync",
        "stroke-echo",
        "keys-mirror",
        "host-keys",
        "host-levels",
        "stroke-capture",
    ];

    /// The names of the bits set in `bits`, comma separated.
    #[must_use]
    pub fn describe(bits: u32) -> String {
        let names: Vec<&str> = NAMES
            .iter()
            .enumerate()
            .filter(|(bit, _)| bits & (1 << bit) != 0)
            .map(|(_, name)| *name)
            .collect();
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    }
}

/// Whether `report` is one the board sends unasked: an event, Unicode, a solver question, an
/// engine command or a handed-off stroke. Never an answer to keymux's requests.
#[must_use]
pub const fn is_unasked(report: &Report) -> bool {
    matches!(
        report[0],
        cmd::EVENT_FIRST
            ..=cmd::EVENT_LAST
                | cmd::UNICODE
                | cmd::SOLVER_OFFLOAD
                | cmd::STENO_COMMAND
                | cmd::STROKE
                | cmd::STROKE_ECHO
    )
}

const fn u16_at(r: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([r[at], r[at + 1]])
}

const fn u32_at(r: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]])
}

fn put_u16(r: &mut [u8], at: usize, value: u16) {
    r[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(r: &mut [u8], at: usize, value: u32) {
    r[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// Longest firmware version string a hello carries.
pub const MAX_FW: usize = 22;

/// The handshake, either way.
///
/// `[0] 0x80 [1] version [2..6] caps [6..14] solver blob id [14..18]
/// dict version [18] board fw len [19..41] board fw [41] brain fw len [42..64] brain fw`. The
/// host sends its own version string in the board field and zeros for the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    pub version: u8,
    pub caps: u32,
    pub blob_id: u64,
    pub dict_version: u32,
    pub board_fw: String,
    pub brain_fw: String,
}

/// `s` cut to at most `max` bytes on a character boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut n = max;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

impl Hello {
    /// keymux's hello: its version and caps, its own version string.
    #[must_use]
    pub fn keymux(version: &str) -> Self {
        Self::keymux_with(version, caps::KEYMUX)
    }

    /// keymux's hello asking for `caps`.
    #[must_use]
    pub fn keymux_with(version: &str, caps: u32) -> Self {
        Self {
            version: TAGTEAM_VERSION,
            caps,
            blob_id: 0,
            dict_version: 0,
            board_fw: version.to_string(),
            brain_fw: String::new(),
        }
    }

    #[must_use]
    pub fn encode(&self) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = cmd::HELLO;
        r[1] = self.version;
        put_u32(&mut r, 2, self.caps);
        r[6..14].copy_from_slice(&self.blob_id.to_le_bytes());
        put_u32(&mut r, 14, self.dict_version);
        let board = cut(&self.board_fw, MAX_FW).as_bytes();
        r[18] = board.len() as u8;
        r[19..19 + board.len()].copy_from_slice(board);
        let brain = cut(&self.brain_fw, MAX_FW).as_bytes();
        r[41] = brain.len() as u8;
        r[42..42 + brain.len()].copy_from_slice(brain);
        r
    }

    /// A hello, or `None` for anything else. A board without the tag-team range answers the
    /// hello's command byte with a short status (`UnknownCommand`, 1): a version below 2 is not
    /// a hello.
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        if r[0] != cmd::HELLO || r[1] < 2 {
            return None;
        }
        let (nb, nr) = (r[18] as usize, r[41] as usize);
        if nb > MAX_FW || nr > MAX_FW {
            return None;
        }
        let mut blob = [0u8; 8];
        blob.copy_from_slice(&r[6..14]);
        Some(Self {
            version: r[1],
            caps: u32_at(r, 2),
            blob_id: u64::from_le_bytes(blob),
            dict_version: u32_at(r, 14),
            board_fw: String::from_utf8_lossy(&r[19..19 + nb]).into_owned(),
            brain_fw: String::from_utf8_lossy(&r[42..42 + nr]).into_owned(),
        })
    }
}

/// The board's profile slots, by their fixed names.
pub mod slot {
    pub const GAMING: u8 = 0;
    pub const TYPING: u8 = 1;
    pub const STENO: u8 = 2;
    pub const RAW: u8 = 3;
}

/// `0x6E GameMode`'s `[1]`.
pub mod game_mode {
    pub const OFF: u8 = 0;
    pub const ON: u8 = 1;
    pub const ASK: u8 = 2;
}

/// The game mode flag without naming a profile: in steno and raw the board stays there, typing
/// and gaming are one profile with the flag off and on. The answer's `[2]` is the flag.
#[must_use]
pub const fn game_mode(mode: u8) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::GAME_MODE;
    r[1] = mode;
    r
}

/// `0x41 ActivateProfile`: `[1]` slot, `[2]` 1 = caused by a window or focus change on the host
/// (ends an on-board profile key's override). RAM only; applied at the board's next scan.
#[must_use]
pub const fn activate_profile(slot: u8) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::ACTIVATE_PROFILE;
    r[1] = slot;
    r[2] = 1;
    r
}

/// The heartbeat request: nothing but its command byte.
#[must_use]
pub const fn heartbeat() -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::HEARTBEAT;
    r
}

/// The heartbeat's answer: `[2]` active slot `[3]` flags (bit 0 override, bit 1 raw keys with
/// the host, bit 2 a switch pending) `[4]` pending slot `[5]` keymap page status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heartbeat {
    pub active_slot: u8,
    pub flags: u8,
}

impl Heartbeat {
    /// An on-board key holds the profile (flags bit 0).
    #[must_use]
    pub const fn overridden(&self) -> bool {
        self.flags & 1 != 0
    }

    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        (r[0] == cmd::HEARTBEAT && r[1] == status::OK).then_some(Self {
            active_slot: r[2],
            flags: r[3],
        })
    }
}

/// `[0] 0x92 [1] 1` hand every stroke to keymux (`0x8E`), `0` stop. Answer `[0x92, status]`.
#[must_use]
pub fn capture(on: bool) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::CAPTURE;
    r[1] = u8::from(on);
    r
}

/// The brain status request.
#[must_use]
pub const fn brain_status() -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::BRAIN_STATUS;
    r
}

/// `0x90 HostKeys`: `[1]` length `[2..]` UTF-8 in the board's `link::keys` language.
///
/// [`HOST_FENCE`]: what is on screen is not known any more, the focus moved; [`HOST_DISTRUST`]:
/// it may not be what was typed, a mouse button went down. Answer `[0x90, status]`.
#[must_use]
pub fn host_keys(text: &str) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::HOST_KEYS;
    let n = text.len().min(REPORT_LEN - 2);
    r[1] = n as u8;
    r[2..2 + n].copy_from_slice(&text.as_bytes()[..n]);
    r
}

/// The PC's levels for the board's knob meters: volume, microphone, display brightness.
///
/// Each is permille (0-1000; a volume over 100 % is sent as it is, the board shows it full) and
/// muted, `None` where the PC has none or keymux cannot read it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostLevels {
    pub levels: [Option<(u16, bool)>; 3],
}

/// `0x91 HostLevels`: `[1]` known (bit 0 volume, 1 microphone, 2 display) `[2]` muted (same
/// bits) `[3..5]` volume `[5..7]` microphone `[7..9]` display, permille, little endian. Answer
/// `[0x91, status]`.
#[must_use]
pub fn host_levels(levels: &HostLevels) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = cmd::HOST_LEVELS;
    for (i, level) in levels.levels.iter().enumerate() {
        if let Some((permille, muted)) = *level {
            r[1] |= 1 << i;
            r[2] |= u8::from(muted) << i;
            r[3 + 2 * i..5 + 2 * i].copy_from_slice(&permille.to_le_bytes());
        }
    }
    r
}

/// The focus moved: the board forgets the text before the caret (`link::keys::FENCE`).
pub const HOST_FENCE: char = '\u{c}';
/// A mouse button went down: what is on screen may not be what was typed (`link::keys::DISTRUST`).
pub const HOST_DISTRUST: char = '\u{e}';

/// What keymux reads of the brain status: `[2]` flags (bit 0 fitted, 1 up, 3 updating) `[19..23]`
/// dictionary version `[31..35]` the caps agreed with the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrainStatus {
    pub flags: u8,
    pub dict_version: u32,
    pub agreed: u32,
}

impl BrainStatus {
    pub const UP: u8 = 1 << 1;
    pub const UPDATING: u8 = 1 << 3;

    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        (r[0] == cmd::BRAIN_STATUS && r[1] == status::OK).then(|| Self {
            flags: r[2],
            dict_version: u32_at(r, 19),
            agreed: u32_at(r, 31),
        })
    }
}

/// A request of the overlay and fingerprint range (`0x88`-`0x8D`): `[0]` command `[1]` the id
/// the host picks, echoed in the answer's byte 3.
const fn request(command: u8, id: u8) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = command;
    r[1] = id;
    r
}

/// Whether `answer` answers `request`: the same command, and for the id-carrying commands the
/// same id (a short error answer carries the id too).
#[must_use]
pub const fn answers(request: &Report, answer: &Report) -> bool {
    if request[0] != answer[0] {
        return false;
    }
    match request[0] {
        cmd::DICT_STATUS..=cmd::SETTINGS_FINGERPRINT => {
            // An `UnknownCommand` from a board without these commands has no id in it
            answer[1] == status::UNKNOWN_COMMAND || answer[3] == request[1]
        }
        _ => true,
    }
}

/// `0x88 DictStatus`: `[2..6]` the host's unix time (0: none).
#[must_use]
pub fn dict_status(id: u8, unix_time: u32) -> Report {
    let mut r = request(cmd::DICT_STATUS, id);
    put_u32(&mut r, 2, unix_time);
    r
}

/// The overlay's state and the main dictionary's identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DictStatus {
    pub format: u8,
    pub flags: u8,
    pub seq: u32,
    pub live_puts: u16,
    pub live_deletes: u16,
    pub bytes_used: u32,
    pub bytes_free: u32,
    pub main_version: u32,
    pub main_crc: u32,
    pub main_length: u32,
    pub main_entries: u32,
    pub generation: u32,
    /// The highest seq of a board-origin entry (0: none)
    pub board_high_water: u32,
}

impl DictStatus {
    /// The overlay region is there.
    pub const REGION: u8 = 1 << 0;
    /// A main dictionary is loaded.
    pub const MAIN_LOADED: u8 = 1 << 1;
    /// A torn tail was repaired at boot.
    pub const REPAIRED: u8 = 1 << 2;

    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        (r[0] == cmd::DICT_STATUS && r[1] == status::OK).then(|| Self {
            format: r[4],
            flags: r[5],
            seq: u32_at(r, 6),
            live_puts: u16_at(r, 10),
            live_deletes: u16_at(r, 12),
            bytes_used: u32_at(r, 14),
            bytes_free: u32_at(r, 18),
            main_version: u32_at(r, 22),
            main_crc: u32_at(r, 26),
            main_length: u32_at(r, 30),
            main_entries: u32_at(r, 34),
            generation: u32_at(r, 38),
            board_high_water: u32_at(r, 42),
        })
    }

    /// The answer the board gives for `self` to request `id`, for fakes and tests.
    #[must_use]
    pub fn encode(&self, id: u8) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = cmd::DICT_STATUS;
        r[3] = id;
        r[4] = self.format;
        r[5] = self.flags;
        put_u32(&mut r, 6, self.seq);
        put_u16(&mut r, 10, self.live_puts);
        put_u16(&mut r, 12, self.live_deletes);
        put_u32(&mut r, 14, self.bytes_used);
        put_u32(&mut r, 18, self.bytes_free);
        put_u32(&mut r, 22, self.main_version);
        put_u32(&mut r, 26, self.main_crc);
        put_u32(&mut r, 30, self.main_length);
        put_u32(&mut r, 34, self.main_entries);
        put_u32(&mut r, 38, self.generation);
        put_u32(&mut r, 42, self.board_high_water);
        r
    }
}

/// What an overlay item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Op {
    /// The outline types the item's text
    Put = 1,
    /// A tombstone: the main dictionary's entry is hidden
    Delete = 2,
    /// The overlay forgets the outline: the main dictionary shows again
    Revert = 3,
}

impl Op {
    #[must_use]
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Put),
            2 => Some(Self::Delete),
            3 => Some(Self::Revert),
            _ => None,
        }
    }
}

/// Where an overlay entry was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Origin {
    Host = 0,
    Board = 1,
}

impl Origin {
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        if value == 1 {
            Self::Board
        } else {
            Self::Host
        }
    }
}

/// Most strokes in an overlay outline.
pub const MAX_STROKES: usize = 10;
/// Longest overlay text, in bytes.
pub const MAX_TEXT: usize = 1024;
/// Most bytes in one batch.
pub const MAX_BATCH: usize = 2048;
/// Batch bytes in one `DictWrite` report.
pub const WRITE_PIECE: usize = 60;
/// The first stroke of a metadata key: refused by the overlay.
pub const META_FIRST: u32 = 0xFFFF_FF00;

/// One item of a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub op: Op,
    pub origin: Origin,
    pub strokes: Vec<u32>,
    pub text: String,
}

impl Item {
    /// Bytes the item takes in a batch.
    #[must_use]
    pub const fn batch_len(&self) -> usize {
        5 + 4 * self.strokes.len() + self.text.len()
    }

    /// Bytes its record takes in the overlay's flash: 16 + 4n + t rounded up to 4, plus its CRC.
    #[must_use]
    pub fn record_len(&self) -> usize {
        let text = if self.op == Op::Put {
            self.text.len()
        } else {
            0
        };
        (16 + 4 * self.strokes.len() + text).div_ceil(4) * 4 + 4
    }

    /// Whether the overlay can hold it: 1 to 10 strokes, none 0 or a metadata key, at most
    /// 1024 bytes of text (none for a delete or revert).
    #[must_use]
    pub fn fits(&self) -> bool {
        (1..=MAX_STROKES).contains(&self.strokes.len())
            && !self.strokes.contains(&0)
            && self.strokes[0] < META_FIRST
            && self.text.len() <= MAX_TEXT
            && (self.op == Op::Put || self.text.is_empty())
    }
}

/// The batch bytes of `items` made at `unix_time`: `[0..4]` the time, then each item `[0]` op
/// `[1]` origin `[2]` n `[3..5]` text length `[5..5+4n]` strokes, text.
#[must_use]
pub fn encode_batch(unix_time: u32, items: &[Item]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + items.iter().map(Item::batch_len).sum::<usize>());
    out.extend_from_slice(&unix_time.to_le_bytes());
    for item in items {
        out.push(item.op as u8);
        out.push(item.origin as u8);
        out.push(item.strokes.len() as u8);
        out.extend_from_slice(&(item.text.len() as u16).to_le_bytes());
        for stroke in &item.strokes {
            out.extend_from_slice(&stroke.to_le_bytes());
        }
        out.extend_from_slice(item.text.as_bytes());
    }
    out
}

/// [`encode_batch`]'s inverse, for fakes and tests: the time and the items, or `None` when the
/// bytes do not parse.
#[must_use]
pub fn decode_batch(bytes: &[u8]) -> Option<(u32, Vec<Item>)> {
    let time = u32_at(bytes.get(..4)?, 0);
    let mut at = 4;
    let mut items = Vec::new();
    while at < bytes.len() {
        let head = bytes.get(at..at + 5)?;
        let op = Op::from_u8(head[0])?;
        let origin = Origin::from_u8(head[1]);
        let n = head[2] as usize;
        let t = u16_at(head, 3) as usize;
        at += 5;
        let strokes = (0..n)
            .map(|i| bytes.get(at + 4 * i..at + 4 * i + 4).map(|b| u32_at(b, 0)))
            .collect::<Option<Vec<u32>>>()?;
        at += 4 * n;
        let text = std::str::from_utf8(bytes.get(at..at + t)?)
            .ok()?
            .to_string();
        at += t;
        items.push(Item {
            op,
            origin,
            strokes,
            text,
        });
    }
    Some((time, items))
}

/// The `DictWrite` reports of one batch: `[1]` id `[2]` flags (bit 0 first piece, bit 1 last)
/// `[3]` length `[4..]` up to 60 batch bytes.
#[must_use]
pub fn dict_write_pieces(first_id: u8, batch: &[u8]) -> Vec<Report> {
    let pieces: Vec<&[u8]> = if batch.is_empty() {
        vec![&[][..]]
    } else {
        batch.chunks(WRITE_PIECE).collect()
    };
    let count = pieces.len();
    pieces
        .into_iter()
        .enumerate()
        .map(|(i, piece)| {
            let mut r = request(cmd::DICT_WRITE, first_id.wrapping_add(i as u8));
            r[2] = u8::from(i == 0) | (u8::from(i + 1 == count) << 1);
            r[3] = piece.len() as u8;
            r[4..4 + piece.len()].copy_from_slice(piece);
            r
        })
        .collect()
}

/// The answer to a batch's last piece: the overlay's new seq, the items applied, the bytes free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteDone {
    pub seq: u32,
    pub applied: u16,
    pub bytes_free: u32,
}

impl WriteDone {
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        (r[0] == cmd::DICT_WRITE && r[1] == status::OK).then(|| Self {
            seq: u32_at(r, 6),
            applied: u16_at(r, 10),
            bytes_free: u32_at(r, 12),
        })
    }
}

/// `0x8A DictGet`: the text of an outline from `offset` on.
#[must_use]
pub fn dict_get(id: u8, strokes: &[u32], offset: u16) -> Report {
    let mut r = request(cmd::DICT_GET, id);
    put_u16(&mut r, 2, offset);
    let n = strokes.len().min(MAX_STROKES);
    r[4] = n as u8;
    for (i, stroke) in strokes.iter().take(n).enumerate() {
        put_u32(&mut r, 5 + 4 * i, *stroke);
    }
    r
}

/// Where `DictGet` found an outline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Nowhere,
    OverlayPut,
    OverlayDelete,
    Main,
}

/// One piece of `DictGet`'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Got {
    pub found: Found,
    pub origin: Origin,
    pub seq: u32,
    pub text_len: u16,
    pub offset: u16,
    pub piece: Vec<u8>,
}

impl Got {
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        if r[0] != cmd::DICT_GET || r[1] != status::OK {
            return None;
        }
        let found = match r[4] {
            0 => Found::Nowhere,
            1 => Found::OverlayPut,
            2 => Found::OverlayDelete,
            3 => Found::Main,
            _ => return None,
        };
        let n = (r[14] as usize).min(REPORT_LEN - 15);
        Some(Self {
            found,
            origin: Origin::from_u8(r[5]),
            seq: u32_at(r, 6),
            text_len: u16_at(r, 10),
            offset: u16_at(r, 12),
            piece: r[15..15 + n].to_vec(),
        })
    }
}

/// Which entries `DictList` walks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All = 0,
    Host = 1,
    Board = 2,
}

/// `0x8B DictList`: the live entry with the smallest seq above `after`.
#[must_use]
pub fn dict_list(id: u8, after: u32, filter: Filter) -> Report {
    let mut r = request(cmd::DICT_LIST, id);
    put_u32(&mut r, 2, after);
    r[6] = filter as u8;
    r
}

/// One entry of `DictList`, with the start of its text (the rest with `DictGet`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub op: Op,
    pub origin: Origin,
    pub seq: u32,
    pub time: u32,
    pub strokes: Vec<u32>,
    pub text_len: u16,
    pub text_start: Vec<u8>,
}

impl Listed {
    /// An entry, `Some(None)` when none are left, `None` for a report that is neither.
    #[must_use]
    pub fn decode(r: &Report) -> Option<Option<Self>> {
        if r[0] != cmd::DICT_LIST || r[1] != status::OK {
            return None;
        }
        if r[4] == 0 {
            return Some(None);
        }
        let n = r[15] as usize;
        if n == 0 || n > MAX_STROKES {
            return None;
        }
        let strokes: Vec<u32> = (0..n).map(|i| u32_at(r, 19 + 4 * i)).collect();
        let start = 19 + 4 * n;
        let here = (r[18] as usize).min(REPORT_LEN - start);
        Some(Some(Self {
            op: Op::from_u8(r[5])?,
            origin: Origin::from_u8(r[6]),
            seq: u32_at(r, 7),
            time: u32_at(r, 11),
            strokes,
            text_len: u16_at(r, 16),
            text_start: r[start..start + here].to_vec(),
        }))
    }

    /// The board's answer listing `self` to request `id`, for fakes and tests.
    #[must_use]
    pub fn encode(&self, id: u8) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = cmd::DICT_LIST;
        r[3] = id;
        r[4] = 1;
        r[5] = self.op as u8;
        r[6] = self.origin as u8;
        put_u32(&mut r, 7, self.seq);
        put_u32(&mut r, 11, self.time);
        r[15] = self.strokes.len() as u8;
        put_u16(&mut r, 16, self.text_len);
        for (i, stroke) in self.strokes.iter().enumerate() {
            put_u32(&mut r, 19 + 4 * i, *stroke);
        }
        let start = 19 + 4 * self.strokes.len();
        let here = self.text_start.len().min(REPORT_LEN - start);
        r[18] = here as u8;
        r[start..start + here].copy_from_slice(&self.text_start[..here]);
        r
    }
}

/// `0x8C DictClear`: clear the overlay, only if its seq is `if_seq` (0: always).
#[must_use]
pub fn dict_clear(id: u8, if_seq: u32) -> Report {
    let mut r = request(cmd::DICT_CLEAR, id);
    put_u32(&mut r, 2, if_seq);
    r
}

/// The overlay's seq after a clear.
#[must_use]
pub fn dict_cleared(r: &Report) -> Option<u32> {
    (r[0] == cmd::DICT_CLEAR && r[1] == status::OK).then(|| u32_at(r, 4))
}

/// `0x8D SettingsFingerprint`.
#[must_use]
pub const fn settings_fingerprint(id: u8) -> Report {
    request(cmd::SETTINGS_FINGERPRINT, id)
}

/// The fingerprint of the board's stored settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    /// CRC-32 of the stored settings without the calibration page (0: nothing stored)
    pub fingerprint: u32,
    /// The stored image's sequence number
    pub image_seq: u32,
    pub stored: bool,
}

impl Fingerprint {
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        (r[0] == cmd::SETTINGS_FINGERPRINT && r[1] == status::OK).then(|| Self {
            fingerprint: u32_at(r, 4),
            image_seq: u32_at(r, 8),
            stored: r[12] & 1 != 0,
        })
    }

    /// The board's answer for `self` to request `id`, for fakes and tests.
    #[must_use]
    pub fn encode(&self, id: u8) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = cmd::SETTINGS_FINGERPRINT;
        r[3] = id;
        put_u32(&mut r, 4, self.fingerprint);
        put_u32(&mut r, 8, self.image_seq);
        r[12] = u8::from(self.stored);
        r
    }
}

/// A stroke the board hands keymux during a full dictionary push (`0x8E`, unasked): `[2..6]`
/// stroke bits (keymux's) `[6]` repeat (0 struck, 1 first repeat, 2 later) `[7..11]` the board's
/// clock in ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    pub bits: u32,
    pub repeat: u8,
    pub board_ms: u32,
}

impl Stroke {
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        (r[0] == cmd::STROKE).then(|| Self {
            bits: u32_at(r, 2),
            repeat: r[6],
            board_ms: u32_at(r, 7),
        })
    }

    #[must_use]
    pub fn encode(&self) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = cmd::STROKE;
        put_u32(&mut r, 2, self.bits);
        r[6] = self.repeat;
        put_u32(&mut r, 7, self.board_ms);
        r
    }
}

/// What a stroke typed on the board (`0x8F`, unasked, display only).
///
/// `[1]` bit 0 more pieces
/// follow, bit 1 the text is a key combination `[2..6]` stroke bits (0: not known) `[6..8]`
/// backspaces `[8]` length `[9..]` UTF-8.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Echo {
    pub more: bool,
    pub combo: bool,
    pub bits: u32,
    pub backspaces: u16,
    pub text: String,
}

impl Echo {
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        let n = usize::from(r[8]);
        (r[0] == cmd::STROKE_ECHO && n <= REPORT_LEN - 9).then(|| Self {
            more: r[1] & 1 != 0,
            combo: r[1] & 2 != 0,
            bits: u32_at(r, 2),
            backspaces: u16_at(r, 6),
            text: String::from_utf8_lossy(&r[9..9 + n]).into_owned(),
        })
    }

    #[must_use]
    pub fn encode(&self) -> Report {
        let mut r = [0u8; REPORT_LEN];
        r[0] = cmd::STROKE_ECHO;
        r[1] = u8::from(self.more) | u8::from(self.combo) << 1;
        put_u32(&mut r, 2, self.bits);
        r[6..8].copy_from_slice(&self.backspaces.to_le_bytes());
        let n = self.text.len().min(REPORT_LEN - 9);
        r[8] = n as u8;
        r[9..9 + n].copy_from_slice(&self.text.as_bytes()[..n]);
        r
    }
}

/// An engine command the board's text made (`0x86`, unasked): `[1]` more pieces follow `[2]`
/// kind (0 engine) `[3]` length `[4..]` UTF-8.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StenoCommand {
    pub more: bool,
    pub kind: u8,
    pub text: String,
}

impl StenoCommand {
    #[must_use]
    pub fn decode(r: &Report) -> Option<Self> {
        if r[0] != cmd::STENO_COMMAND {
            return None;
        }
        let n = (r[3] as usize).min(REPORT_LEN - 4);
        Some(Self {
            more: r[1] != 0,
            kind: r[2],
            text: String::from_utf8_lossy(&r[4..4 + n]).into_owned(),
        })
    }
}

/// A short answer `[cmd, status, detail lo, detail hi]`, and for the id-carrying commands the
/// id in byte 3: what the board sends when a request fails.
#[must_use]
pub const fn short_answer(command: u8, status: u8, code: u8, id: u8) -> Report {
    let mut r = [0u8; REPORT_LEN];
    r[0] = command;
    r[1] = status;
    r[2] = code;
    r[3] = id;
    r
}

/// CRC-32/ISO-HDLC (zlib's): what the board's fingerprints, records and image CRCs use.
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut b = 0;
            while b < 8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
                b += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crc_is_zlibs() {
        // The standard check value of CRC-32/ISO-HDLC
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn keymuxs_hello_has_the_boards_layout() {
        let hello = Hello::keymux("1.27.0+3.gabc");
        let r = hello.encode();
        assert_eq!(r[0], 0x80);
        assert_eq!(r[1], 3);
        // Bits 3, 7, 8, 9, 10, 11, 13, 14 and 15
        assert_eq!(&r[2..6], &[0x88, 0xEF, 0, 0]);
        assert_eq!(r[18] as usize, "1.27.0+3.gabc".len());
        assert_eq!(&r[19..19 + 13], b"1.27.0+3.gabc");
        assert_eq!(r[41], 0);
        assert_eq!(Hello::decode(&r), Some(hello));
    }

    #[test]
    fn a_boards_hello_reads_back_with_its_firmware_strings() {
        // Byte for byte as the board's `Hello::encode` writes one
        let mut r = [0u8; REPORT_LEN];
        r[0] = 0x80;
        r[1] = 3;
        r[2..6].copy_from_slice(&0x7FFu32.to_le_bytes());
        r[6..14].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        r[14..18].copy_from_slice(&42u32.to_le_bytes());
        r[18] = 5;
        r[19..24].copy_from_slice(b"0.9.1");
        r[41] = 3;
        r[42..45].copy_from_slice(b"b-2");
        let hello = Hello::decode(&r).unwrap();
        assert_eq!(hello.caps, 0x7FF);
        assert_eq!(hello.blob_id, 0x1122_3344_5566_7788);
        assert_eq!(hello.dict_version, 42);
        assert_eq!(hello.board_fw, "0.9.1");
        assert_eq!(hello.brain_fw, "b-2");
        assert_eq!(hello.encode(), r);
    }

    #[test]
    fn an_unknown_command_answer_is_not_a_hello() {
        let r = short_answer(0x80, status::UNKNOWN_COMMAND, 0, 0);
        assert_eq!(Hello::decode(&r), None);
        let mut bad = Hello::keymux("x").encode();
        bad[18] = 30;
        assert_eq!(Hello::decode(&bad), None);
    }

    #[test]
    fn a_long_version_is_cut_on_a_character_boundary() {
        let hello = Hello::keymux("1.27.0+145.g0123456789abcdé");
        let r = hello.encode();
        assert!(r[18] as usize <= MAX_FW);
        assert!(std::str::from_utf8(&r[19..19 + r[18] as usize]).is_ok());
    }

    #[test]
    fn the_dict_status_answer_reads_every_field() {
        let status = DictStatus {
            format: 1,
            flags: DictStatus::REGION | DictStatus::MAIN_LOADED,
            seq: 77,
            live_puts: 5,
            live_deletes: 2,
            bytes_used: 300,
            bytes_free: 28_340,
            main_version: 9,
            main_crc: 0xDEAD_BEEF,
            main_length: 9_600_000,
            main_entries: 285_000,
            generation: 4,
            board_high_water: 70,
        };
        let r = status.encode(12);
        assert_eq!(r[3], 12);
        assert_eq!(&r[26..30], &0xDEAD_BEEFu32.to_le_bytes());
        assert_eq!(&r[42..46], &70u32.to_le_bytes());
        assert_eq!(DictStatus::decode(&r), Some(status));
        assert!(answers(&dict_status(12, 0), &r));
        assert!(!answers(&dict_status(13, 0), &r));
    }

    #[test]
    fn a_batch_has_the_boards_byte_layout() {
        let items = [
            Item {
                op: Op::Put,
                origin: Origin::Host,
                strokes: vec![0x0102_0304, 5],
                text: "cat".into(),
            },
            Item {
                op: Op::Delete,
                origin: Origin::Host,
                strokes: vec![7],
                text: String::new(),
            },
        ];
        let bytes = encode_batch(0x6000_0000, &items);
        #[rustfmt::skip]
        let want: Vec<u8> = vec![
            0x00, 0x00, 0x00, 0x60,
            1, 0, 2, 3, 0, 0x04, 0x03, 0x02, 0x01, 5, 0, 0, 0, b'c', b'a', b't',
            2, 0, 1, 0, 0, 7, 0, 0, 0,
        ];
        assert_eq!(bytes, want);
        assert_eq!(bytes.len(), 4 + items[0].batch_len() + items[1].batch_len());
        assert_eq!(decode_batch(&bytes), Some((0x6000_0000, items.to_vec())));
    }

    #[test]
    fn a_two_stroke_ten_letter_record_takes_forty_bytes() {
        // The spec's sizing example
        let item = Item {
            op: Op::Put,
            origin: Origin::Host,
            strokes: vec![1, 2],
            text: "abcdefghij".into(),
        };
        assert_eq!(item.record_len(), 40);
    }

    #[test]
    fn what_the_overlay_cannot_hold_does_not_fit() {
        let item = |strokes: Vec<u32>, text: &str, op| Item {
            op,
            origin: Origin::Host,
            strokes,
            text: text.into(),
        };
        assert!(item(vec![1], "a", Op::Put).fits());
        assert!(!item(vec![], "a", Op::Put).fits());
        assert!(!item(vec![1; 11], "a", Op::Put).fits());
        assert!(!item(vec![1, 0], "a", Op::Put).fits());
        assert!(!item(vec![0xFFFF_FF01], "a", Op::Put).fits());
        assert!(!item(vec![1], &"x".repeat(1025), Op::Put).fits());
        assert!(!item(vec![1], "a", Op::Delete).fits());
        assert!(item(vec![1], "", Op::Revert).fits());
    }

    #[test]
    fn a_batch_goes_in_sixty_byte_pieces_first_and_last_flagged() {
        let batch: Vec<u8> = (0..130u8).collect();
        let pieces = dict_write_pieces(9, &batch);
        assert_eq!(pieces.len(), 3);
        assert_eq!((pieces[0][1], pieces[0][2], pieces[0][3]), (9, 0b01, 60));
        assert_eq!(&pieces[0][4..64], &batch[..60]);
        assert_eq!((pieces[1][1], pieces[1][2], pieces[1][3]), (10, 0, 60));
        assert_eq!((pieces[2][1], pieces[2][2], pieces[2][3]), (11, 0b10, 10));
        // One small edit is one report, first and last
        let one = dict_write_pieces(1, &[1, 2, 3]);
        assert_eq!((one.len(), one[0][2]), (1, 0b11));
    }

    #[test]
    fn a_listed_entry_round_trips_with_its_text_start() {
        let entry = Listed {
            op: Op::Put,
            origin: Origin::Board,
            seq: 12,
            time: 1_700_000_000,
            strokes: vec![0x10, 0x20],
            text_len: 70,
            text_start: vec![b'x'; 64 - 19 - 8],
        };
        let r = entry.encode(3);
        assert_eq!(r[18] as usize, 64 - 19 - 8);
        assert_eq!(Listed::decode(&r), Some(Some(entry)));
        let mut none = [0u8; REPORT_LEN];
        none[0] = cmd::DICT_LIST;
        assert_eq!(Listed::decode(&none), Some(None));
    }

    #[test]
    fn the_fingerprint_answer_reads_back() {
        let fp = Fingerprint {
            fingerprint: 0x1234_5678,
            image_seq: 9,
            stored: true,
        };
        let r = fp.encode(4);
        assert_eq!(&r[4..8], &[0x78, 0x56, 0x34, 0x12]);
        assert_eq!(Fingerprint::decode(&r), Some(fp));
        assert!(answers(&settings_fingerprint(4), &r));
    }

    #[test]
    fn a_handed_off_stroke_reads_back() {
        let stroke = Stroke {
            bits: (1 << 0) | (1 << 7),
            repeat: 0,
            board_ms: 123_456,
        };
        let r = stroke.encode();
        assert_eq!(&r[2..6], &[0x81, 0, 0, 0]);
        assert_eq!(Stroke::decode(&r), Some(stroke));
        assert!(is_unasked(&r));
    }

    #[test]
    fn an_old_board_answers_new_commands_with_unknown_command_and_no_id() {
        let request = dict_status(7, 0);
        let answer = short_answer(cmd::DICT_STATUS, status::UNKNOWN_COMMAND, 0, 0);
        assert!(answers(&request, &answer));
    }

    #[test]
    fn events_and_board_reports_are_unasked() {
        for byte in [0x70, 0x71, 0x7F, 0x81, 0x82, 0x86, 0x8E] {
            let mut r = [0u8; REPORT_LEN];
            r[0] = byte;
            assert!(is_unasked(&r), "{byte:#x}");
        }
        for byte in [0x62, 0x80, 0x84, 0x88, 0x8D] {
            let mut r = [0u8; REPORT_LEN];
            r[0] = byte;
            assert!(!is_unasked(&r), "{byte:#x}");
        }
    }

    #[test]
    fn host_levels_are_laid_out_as_the_board_reads_them() {
        let r = host_levels(&HostLevels {
            levels: [Some((790, true)), None, Some((1000, false))],
        });
        // the firmware's own test (hands/tests/host_levels.rs) has the same bytes
        assert_eq!(
            &r[..9],
            &[cmd::HOST_LEVELS, 0b101, 0b001, 0x16, 0x03, 0, 0, 0xE8, 0x03]
        );
        assert!(r[9..].iter().all(|&b| b == 0));
    }

    #[test]
    fn caps_are_named() {
        assert_eq!(
            caps::describe(caps::KEYMUX),
            "steno-on-board, dict-overlay, board-keymap, stroke-handoff, settings-sync, stroke-echo, host-keys, host-levels, stroke-capture"
        );
        assert_eq!(caps::describe(0), "none");
        assert_eq!(caps::describe(caps::KEYS_MIRROR), "keys-mirror");
    }
}
