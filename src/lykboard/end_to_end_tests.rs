//! A session against a fake board: the board's tag-team handler as the spec has it (hello,
//! heartbeat, brain status, the overlay with its seq, the fingerprint), and its tools as
//! functions. Connect, back-off, settings sync, a full push with strokes handed over, live
//! edits, a board-origin entry pulled, a lapse and a reconnect, a change made on the board.

use super::link::fake::FakePort;
use super::session::{
    Control, DictSource, Hooks, Inputs, Job, Jobs, Play, Session, Setup, Status, Timing,
};
use super::state::{self, State};
use super::tools::Outcome;
use super::wire::{self, cmd, status, Op, Origin, Report};
use crate::steno::dict::Dictionary;
use crate::steno::layout::Layout;
use crate::steno::plugin::Chain;
use crate::test_dir::TestDir;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One overlay entry of the fake brain: op, text, origin, seq, time.
type Entry = (Op, String, Origin, u32, u32);

/// The board, as the spec has it.
#[derive(Default)]
struct Board {
    answers: bool,
    caps: u32,
    fingerprint: u32,
    main_crc: u32,
    main_version: u32,
    main_loaded: bool,
    brain_version: u32,
    overlay: BTreeMap<Vec<u32>, Entry>,
    seq: u32,
    generation: u32,
    batch: Vec<u8>,
    write_reports: usize,
    hellos: usize,
    /// The active profile slot (0 gaming, 1 typing, 2 steno, 3 raw)
    slot: u8,
    /// No `ActivateProfile` in the firmware
    no_profiles: bool,
    /// An on-board profile key holds the override
    overridden: bool,
    /// The override an on-board key took, which a focus switch ends
    key_held: bool,
    /// The game mode flag
    game: bool,
    /// No `GameMode` command in the firmware
    no_game_flag: bool,
    /// The flags asked for with `GameMode` (not the queries)
    flags: Vec<bool>,
    /// Answers to `ActivateProfile` still Busy
    busy: usize,
    activations: Vec<u8>,
    /// The caps of keymux's last hello
    last_hello_caps: u32,
    /// What keymux passed on with `HostKeys`
    host_keys: Vec<String>,
    /// The `HostLevels` reports keymux sent, as they came
    host_levels: Vec<Report>,
    /// The `Capture` states keymux asked for
    captures: Vec<u8>,
}

fn u32_at(r: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]])
}

impl Board {
    fn new() -> Self {
        Self {
            answers: true,
            caps: 0xFFF,
            main_crc: 111,
            main_version: 1,
            main_loaded: true,
            brain_version: 1,
            slot: 1,
            ..Self::default()
        }
    }

    fn answer(&mut self, r: &Report) -> Vec<Report> {
        if !self.answers {
            return Vec::new();
        }
        let id = r[1];
        let mut out = [0u8; wire::REPORT_LEN];
        out[0] = r[0];
        match r[0] {
            cmd::HELLO => {
                self.hellos += 1;
                self.last_hello_caps = u32_at(r, 2);
                return vec![wire::Hello {
                    version: 3,
                    caps: self.caps,
                    blob_id: 0,
                    dict_version: self.brain_version,
                    board_fw: "0.9.1".into(),
                    // As the board: the brain's version only while it is up
                    brain_fw: if self.caps & wire::caps::STENO_ON_BOARD != 0 {
                        "b1".into()
                    } else {
                        String::new()
                    },
                }
                .encode()];
            }
            cmd::HEARTBEAT => {
                out[2] = self.slot;
                out[3] = u8::from(self.key_held);
            }
            cmd::HOST_LEVELS => self.host_levels.push(*r),
            cmd::CAPTURE => self.captures.push(r[1]),
            cmd::HOST_KEYS => {
                let n = usize::from(r[1]);
                self.host_keys
                    .push(String::from_utf8_lossy(&r[2..2 + n]).into_owned());
            }
            cmd::ACTIVATE_PROFILE => {
                if self.no_profiles {
                    out[1] = status::UNKNOWN_COMMAND;
                } else if self.busy > 0 {
                    self.busy -= 1;
                    out[1] = status::BUSY;
                } else if self.overridden {
                    out[1] = status::OVERRIDDEN;
                } else {
                    assert_eq!(r[2], 1, "host switches say so");
                    self.slot = r[1];
                    self.key_held = false;
                    self.activations.push(r[1]);
                    if r[1] <= 1 {
                        self.game = r[1] == 0;
                    }
                }
            }
            cmd::GAME_MODE => {
                if self.no_game_flag {
                    out[1] = status::UNKNOWN_COMMAND;
                } else {
                    if r[1] < 2 {
                        self.game = r[1] == 1;
                        self.flags.push(self.game);
                        if self.slot <= 1 {
                            self.slot = u8::from(!self.game);
                        }
                    }
                    out[2] = u8::from(self.game);
                }
            }
            cmd::BRAIN_STATUS => {
                out[2] = 0b11;
                out[19..23].copy_from_slice(&self.brain_version.to_le_bytes());
            }
            cmd::DICT_STATUS => {
                let high = self
                    .overlay
                    .values()
                    .filter(|e| e.2 == Origin::Board)
                    .map(|e| e.3)
                    .max()
                    .unwrap_or(0);
                let loaded = if self.main_loaded {
                    wire::DictStatus::MAIN_LOADED
                } else {
                    0
                };
                return vec![wire::DictStatus {
                    format: 1,
                    flags: wire::DictStatus::REGION | loaded,
                    seq: self.seq,
                    live_puts: 0,
                    live_deletes: 0,
                    bytes_used: 0,
                    bytes_free: 20_000,
                    main_version: self.main_version,
                    main_crc: self.main_crc,
                    main_length: 1000,
                    main_entries: 2,
                    generation: self.generation,
                    board_high_water: high,
                }
                .encode(id)];
            }
            cmd::DICT_WRITE => {
                self.write_reports += 1;
                if r[2] & 1 != 0 {
                    self.batch.clear();
                }
                let len = r[3] as usize;
                self.batch.extend_from_slice(&r[4..4 + len]);
                out[3] = id;
                if r[2] & 2 != 0 {
                    let (time, items) = wire::decode_batch(&self.batch).unwrap();
                    for item in &items {
                        self.seq += 1;
                        if item.op == Op::Revert {
                            self.overlay.remove(&item.strokes);
                        } else {
                            self.overlay.insert(
                                item.strokes.clone(),
                                (item.op, item.text.clone(), item.origin, self.seq, time),
                            );
                        }
                    }
                    out[6..10].copy_from_slice(&self.seq.to_le_bytes());
                    out[10..12].copy_from_slice(&(items.len() as u16).to_le_bytes());
                }
            }
            cmd::DICT_GET => {
                let n = r[4] as usize;
                let strokes: Vec<u32> = (0..n).map(|i| u32_at(r, 5 + 4 * i)).collect();
                let offset = u16::from_le_bytes([r[2], r[3]]) as usize;
                out[3] = id;
                if let Some((op, text, origin, seq, _)) = self.overlay.get(&strokes) {
                    out[4] = if *op == Op::Put { 1 } else { 2 };
                    out[5] = *origin as u8;
                    out[6..10].copy_from_slice(&seq.to_le_bytes());
                    out[10..12].copy_from_slice(&(text.len() as u16).to_le_bytes());
                    let piece = &text.as_bytes()[offset.min(text.len())..];
                    let piece = &piece[..piece.len().min(49)];
                    out[12..14].copy_from_slice(&(offset as u16).to_le_bytes());
                    out[14] = piece.len() as u8;
                    out[15..15 + piece.len()].copy_from_slice(piece);
                }
            }
            cmd::DICT_LIST => {
                let after = u32_at(r, 2);
                let next = self
                    .overlay
                    .iter()
                    .filter(|(_, e)| e.3 > after)
                    .min_by_key(|(_, e)| e.3);
                out[3] = id;
                return vec![
                    next.map_or(out, |(strokes, (op, text, origin, seq, time))| {
                        let room = 64 - 19 - 4 * strokes.len();
                        wire::Listed {
                            op: *op,
                            origin: *origin,
                            seq: *seq,
                            time: *time,
                            strokes: strokes.clone(),
                            text_len: text.len() as u16,
                            text_start: text.as_bytes()[..text.len().min(room)].to_vec(),
                        }
                        .encode(id)
                    }),
                ];
            }
            cmd::DICT_CLEAR => {
                let if_seq = u32_at(r, 2);
                if if_seq != 0 && if_seq != self.seq {
                    return vec![wire::short_answer(
                        cmd::DICT_CLEAR,
                        status::BRAIN,
                        wire::brain_code::CONFLICT,
                        id,
                    )];
                }
                self.overlay.clear();
                self.seq += 1;
                self.generation += 1;
                out[3] = id;
                out[4..8].copy_from_slice(&self.seq.to_le_bytes());
            }
            cmd::SETTINGS_FINGERPRINT => {
                return vec![wire::Fingerprint {
                    fingerprint: self.fingerprint,
                    image_seq: 1,
                    stored: true,
                }
                .encode(id)];
            }
            _ => out[1] = status::UNKNOWN_COMMAND,
        }
        vec![out]
    }

    /// An entry made on the board.
    fn board_put(&mut self, strokes: Vec<u32>, text: &str, time: u32) {
        self.seq += 1;
        self.overlay.insert(
            strokes,
            (Op::Put, text.into(), Origin::Board, self.seq, time),
        );
    }
}

/// A tool run that ends after `polls` polls.
struct Later(usize, Outcome);

impl Job for Later {
    fn poll(&mut self) -> Option<Outcome> {
        if self.0 == 0 {
            return Some(self.1.clone());
        }
        self.0 -= 1;
        None
    }
    fn kill(&mut self) {}
}

fn done(output: &str) -> Box<dyn Job> {
    Box::new(Later(
        0,
        Outcome {
            ok: true,
            output: output.into(),
        },
    ))
}

#[derive(Default)]
struct Calls {
    applied: Vec<String>,
    dumps: usize,
    packs: usize,
    pushes: usize,
}

struct FakeJobs {
    board: Arc<Mutex<Board>>,
    calls: Arc<Mutex<Calls>>,
    /// The CRC the packer's image has
    pack_crc: Arc<Mutex<u32>>,
    scratch: PathBuf,
    /// Polls a push takes
    push_polls: usize,
}

impl Jobs for FakeJobs {
    fn have(&self) -> (bool, bool) {
        (true, true)
    }

    fn apply_settings(&mut self, text: &str) -> std::io::Result<Box<dyn Job>> {
        crate::lock(&self.calls).applied.push(text.to_string());
        crate::lock(&self.board).fingerprint = wire::crc32(text.as_bytes());
        Ok(done("2 changes written (RAM only)\n"))
    }

    fn dump_settings(&mut self, to: &Path) -> std::io::Result<Box<dyn Job>> {
        crate::lock(&self.calls).dumps += 1;
        std::fs::write(to, "(format_version: 1)").unwrap();
        Ok(done(""))
    }

    fn pack(
        &mut self,
        _source: &DictSource,
        version: u32,
    ) -> std::io::Result<(Box<dyn Job>, PathBuf)> {
        crate::lock(&self.calls).packs += 1;
        let mut head = vec![0u8; 72];
        head[..4].copy_from_slice(b"SDCT");
        head[8..12].copy_from_slice(&version.to_le_bytes());
        head[64..68].copy_from_slice(&1000u32.to_le_bytes());
        head[68..72].copy_from_slice(&crate::lock(&self.pack_crc).to_le_bytes());
        let path = self.scratch.join("dict.bin");
        std::fs::write(&path, head).unwrap();
        Ok((done(""), path))
    }

    fn push(&mut self, image: &Path, version: u32) -> std::io::Result<Box<dyn Job>> {
        crate::lock(&self.calls).pushes += 1;
        let head = std::fs::read(image).unwrap();
        let crc = u32_at(&head, 68);
        {
            let mut board = crate::lock(&self.board);
            board.main_crc = crc;
            board.main_version = version;
            board.main_loaded = true;
            board.brain_version = version;
        }
        Ok(Box::new(Later(
            self.push_polls,
            Outcome {
                ok: true,
                output: String::new(),
            },
        )))
    }
}

#[derive(Default)]
struct Seen {
    backed_off: Vec<String>,
    not_a_board: usize,
    strokes: Vec<u32>,
    game_left: Vec<bool>,
    echoes: Vec<wire::Echo>,
    steno_shown: Vec<bool>,
    commands: Vec<String>,
    /// What `mirror_ready` answers
    mirror_ready: bool,
    /// What `window_open` answers
    window_open: bool,
    mirror_agreed: Vec<bool>,
    host_context: Vec<bool>,
    /// What `host_levels` answers
    levels: Option<(wire::HostLevels, u64)>,
}

struct FakeHooks(Arc<Mutex<Seen>>);

impl Hooks for FakeHooks {
    fn backed_off(&mut self, serial: &str) {
        crate::lock(&self.0).backed_off.push(serial.into());
    }
    fn game_left(&mut self, left: bool) {
        crate::lock(&self.0).game_left.push(left);
    }
    fn not_a_board(&mut self) {
        crate::lock(&self.0).not_a_board += 1;
    }
    fn stroke(&mut self, stroke: wire::Stroke) {
        crate::lock(&self.0).strokes.push(stroke.bits);
    }
    fn echo(&mut self, echo: wire::Echo) {
        crate::lock(&self.0).echoes.push(echo);
    }
    fn steno_shown(&mut self, on: bool) {
        crate::lock(&self.0).steno_shown.push(on);
    }
    fn host_context(&mut self, fenced: bool) {
        crate::lock(&self.0).host_context.push(fenced);
    }
    fn command(&mut self, text: &str) {
        crate::lock(&self.0).commands.push(text.into());
    }
    fn mirror_ready(&mut self) -> bool {
        crate::lock(&self.0).mirror_ready
    }
    fn window_open(&mut self) -> bool {
        crate::lock(&self.0).window_open
    }
    fn mirror_agreed(&mut self, on: bool) {
        crate::lock(&self.0).mirror_agreed.push(on);
    }
    fn host_levels(&mut self) -> Option<(wire::HostLevels, u64)> {
        crate::lock(&self.0).levels
    }
}

/// Everything one test needs.
struct Rig {
    dir: TestDir,
    board: Arc<Mutex<Board>>,
    calls: Arc<Mutex<Calls>>,
    seen: Arc<Mutex<Seen>>,
    pack_crc: Arc<Mutex<u32>>,
    inbox: Arc<Mutex<VecDeque<Report>>>,
    control: mpsc::Sender<Control>,
    chains: mpsc::Sender<Arc<Chain>>,
    status: Arc<Mutex<Status>>,
    session: Session<FakePort>,
}

const SETTINGS: &str = "(format_version: 1, slots: { \"typing\": ( tapping_term_ms: 140 ) })";
const MAIN: &str = "{\"TKOG\": \"dog\", \"KAT\": \"kat\"}";

fn steno_dir(dir: &Path) -> PathBuf {
    dir.join("steno")
}

fn write_dicts(dir: &Path, user: &str, main: &str) {
    let steno = steno_dir(dir);
    std::fs::create_dir_all(&steno).unwrap();
    std::fs::write(steno.join("00-user.json"), user).unwrap();
    std::fs::write(steno.join("01-main.json"), main).unwrap();
}

/// The dictionary of the steno folder, as keymux would load it.
fn chain(dir: &Path) -> Arc<Chain> {
    let layout = Layout::plover();
    let parts: Vec<Dictionary> =
        crate::steno::source::expand(&[steno_dir(dir)], Path::new("/none"))
            .iter()
            .map(|file| {
                let mut dict = Dictionary::default();
                dict.merge_file(file, &layout).unwrap();
                dict
            })
            .collect();
    Arc::new(Chain::from(Dictionary::layered(parts.iter())))
}

fn source(dir: &Path) -> DictSource {
    DictSource {
        roots: vec![steno_dir(dir)],
        layout: Layout::plover(),
        pack_layout: "plover",
        options: (false, true, false),
    }
}

fn rig(name: &str, state: Option<&State>, push_polls: usize) -> Rig {
    let dir = TestDir::new(name);
    let state_dir = dir.join("state");
    if let Some(state) = state {
        state
            .save(&state_dir, &super::tools::RunAs::owner_of(&dir))
            .unwrap();
    }
    write_dicts(&dir, "{\n  \"KAT\": \"cat\"\n}\n", MAIN);
    let board = Arc::new(Mutex::new(Board::new()));
    let answering = Arc::clone(&board);
    let port = FakePort::new(move |r| crate::lock(&answering).answer(r));
    let inbox = Arc::clone(&port.inbox);
    let calls = Arc::new(Mutex::new(Calls::default()));
    let seen = Arc::new(Mutex::new(Seen::default()));
    let pack_crc = Arc::new(Mutex::new(222));
    let (control, controlled) = mpsc::channel();
    let status = Arc::new(Mutex::new(Status::default()));
    let jobs = FakeJobs {
        board: Arc::clone(&board),
        calls: Arc::clone(&calls),
        pack_crc: Arc::clone(&pack_crc),
        scratch: dir.to_path_buf(),
        push_polls,
    };
    let mut session = Session::new(
        port,
        Setup {
            serial: "0.9.1".into(),
            node: PathBuf::from("/dev/hidraw4"),
            state_dir,
            keymux_version: "1.27.0+test".into(),
            owner: super::tools::RunAs::owner_of(&dir),
        },
        Box::new(FakeHooks(Arc::clone(&seen))),
        Box::new(jobs),
        controlled,
        Arc::clone(&status),
    );
    session.timing = Timing {
        beat: Duration::from_millis(30),
        lapse: Duration::from_millis(150),
        hello: Duration::from_millis(40),
        probe: Duration::from_millis(100),
        status: Duration::from_secs(60),
        retry: Duration::from_secs(60),
        caps: Duration::from_millis(100),
        caps_waiting: Duration::from_millis(40),
        levels: Duration::from_millis(200),
    };
    let (chains, feed) = mpsc::channel();
    chains.send(chain(&dir)).unwrap();
    control
        .send(Control::Inputs(Box::new(Inputs {
            settings: Some(Ok(SETTINGS.into())),
            dict: Some((source(&dir), feed)),
            jobs: None,
        })))
        .unwrap();
    Rig {
        dir,
        board,
        calls,
        seen,
        pack_crc,
        inbox,
        control,
        chains,
        status,
        session,
    }
}

impl Rig {
    /// Step until `done` holds (or fail after a while).
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(
                self.session.step(Duration::from_millis(5)),
                "the session ended"
            );
            assert!(start.elapsed() < Duration::from_secs(15), "never: {what}");
        }
    }

    fn steps(&mut self, n: usize) {
        for _ in 0..n {
            assert!(self.session.step(Duration::from_millis(5)));
        }
    }

    fn run_for(&mut self, time: Duration) {
        let start = Instant::now();
        while start.elapsed() < time {
            self.steps(1);
        }
    }

    fn reload(&self) {
        self.chains.send(chain(&self.dir)).unwrap();
    }

    fn state(&self) -> State {
        State::load(&self.dir.join("state"))
    }

    fn base_crc(&self) -> Option<u32> {
        self.state()
            .boards
            .get("0.9.1")
            .and_then(|b| b.dict.as_ref())
            .map(|d| d.base.crc)
    }

    fn overlay(&self, outline: &str) -> Option<(Op, String, Origin)> {
        crate::lock(&self.board)
            .overlay
            .get(&bits(outline))
            .map(|e| (e.0, e.1.clone(), e.2))
    }

    fn writes(&self) -> usize {
        crate::lock(&self.board).write_reports
    }
}

fn bits(outline: &str) -> Vec<u32> {
    Layout::plover().parse_strokes(outline).unwrap()
}

#[test]
fn connect_back_off_settings_full_push_live_edits_pull_lapse_and_reconnect() {
    let mut rig = rig("keymux-lykboard-e2e", None, 5);

    // Hello: backed off, the daemon told once
    rig.until("backed off", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
    assert_eq!(crate::lock(&rig.seen).backed_off, ["0.9.1"]);
    assert!(rig.state().boards["0.9.1"].backed_off);
    // A board from before `HOST_KEYS` (bits 0-11): everything else keymux asks for
    assert_eq!(
        crate::lock(&rig.status).agreed,
        wire::caps::KEYMUX
            & !(wire::caps::HOST_KEYS | wire::caps::HOST_LEVELS | wire::caps::STROKE_CAPTURE)
    );

    // Settings: applied once, the pair kept
    rig.until("settings applied", |r| {
        r.state().boards["0.9.1"].settings.is_some()
    });
    assert_eq!(crate::lock(&rig.calls).applied, [SETTINGS]);
    let pair = rig.state().boards["0.9.1"].settings.clone().unwrap();
    assert_eq!(pair.fingerprint, wire::crc32(SETTINGS.as_bytes()));

    // Dictionary: the board's is unknown (CRC 111, keymux packs 222): a full push. A stroke
    // the board hands over meanwhile is typed by keymux
    rig.until("push started", |r| crate::lock(&r.calls).pushes == 1);
    crate::lock(&rig.inbox).push_back(
        wire::Stroke {
            bits: 0b101,
            repeat: 0,
            board_ms: 5,
        }
        .encode(),
    );
    rig.until("pushed", |r| r.base_crc() == Some(222));
    assert_eq!(crate::lock(&rig.seen).strokes, [0b101]);
    let snapshot = state::load_snapshot(&rig.dir.join("state"), "0.9.1").unwrap();
    assert_eq!(snapshot.len(), 2);
    rig.steps(5);
    assert!(crate::lock(&rig.board).overlay.is_empty());

    // A live edit: one report, the overlay holds it
    let writes = rig.writes();
    write_dicts(&rig.dir, "{\n  \"KAT\": \"kitty\"\n}\n", MAIN);
    rig.reload();
    rig.until("put", |r| r.overlay("KAT").is_some());
    assert_eq!(
        rig.overlay("KAT"),
        Some((Op::Put, "kitty".into(), Origin::Host))
    );
    assert_eq!(rig.writes(), writes + 1);

    // A removal: a tombstone; putting it back: a revert
    write_dicts(
        &rig.dir,
        "{\n  \"KAT\": \"kitty\"\n}\n",
        "{\"KAT\": \"kat\"}",
    );
    rig.reload();
    rig.until("delete", |r| r.overlay("TKOG").is_some());
    assert_eq!(rig.overlay("TKOG").unwrap().0, Op::Delete);
    write_dicts(&rig.dir, "{\n  \"KAT\": \"kitty\"\n}\n", MAIN);
    rig.reload();
    rig.until("revert", |r| r.overlay("TKOG").is_none());

    // An entry made on the board: pulled into 00-user.json, backed up first, logged
    crate::lock(&rig.board).board_put(bits("PWEURD"), "bird", 0);
    rig.control.send(Control::SyncNow).unwrap();
    let user = steno_dir(&rig.dir).join("00-user.json");
    rig.until("pulled", |_| {
        std::fs::read_to_string(&user).unwrap().contains("PWEURD")
    });
    assert_eq!(
        std::fs::read_to_string(&user).unwrap(),
        "{\n  \"KAT\": \"kitty\",\n  \"PWEURD\": \"bird\"\n}\n"
    );
    let backups = std::fs::read_dir(steno_dir(&rig.dir))
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("00-user.json.bak-")
        })
        .count();
    assert_eq!(backups, 1);
    let log = std::fs::read_to_string(rig.dir.join("state/board-sync.log")).unwrap();
    assert!(
        log.contains("PWEURD: board \"bird\"") && log.contains("board wins"),
        "{log}"
    );
    // Before and after the files are read again: the board's entry is not written over itself
    rig.steps(10);
    let writes = rig.writes();
    rig.reload();
    rig.steps(10);
    assert_eq!(rig.writes(), writes);
    assert_eq!(rig.overlay("PWEURD").unwrap().2, Origin::Board);

    // A lapse: the board stops answering; it stays backed off, hellos go out
    crate::lock(&rig.board).answers = false;
    rig.until("lapsed", |r| !crate::lock(&r.status).connected);
    crate::lock(&rig.board).answers = true;
    let hellos = crate::lock(&rig.board).hellos;
    rig.until("reconnected", |r| crate::lock(&r.status).connected);
    assert!(crate::lock(&rig.board).hellos > hellos);
    rig.steps(10);
    // Nothing changed meanwhile: no apply, no push
    assert_eq!(crate::lock(&rig.calls).applied.len(), 1);
    assert_eq!(crate::lock(&rig.calls).pushes, 1);
    assert_eq!(crate::lock(&rig.seen).backed_off.len(), 1);

    // A change made on the board: dumped to the state folder, then keymux's block wins
    crate::lock(&rig.board).fingerprint = 999;
    rig.control.send(Control::SyncNow).unwrap();
    rig.until("re-applied", |r| crate::lock(&r.calls).applied.len() == 2);
    assert_eq!(crate::lock(&rig.calls).dumps, 1);
    let dumped = std::fs::read_dir(rig.dir.join("state"))
        .unwrap()
        .flatten()
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("board-settings-0.9.1-")
        });
    assert!(dumped);

    // A config save that changes the block: applied at once
    let (_keep, feed) = mpsc::channel();
    rig.control
        .send(Control::Inputs(Box::new(Inputs {
            settings: Some(Ok(SETTINGS.replace("140", "150"))),
            dict: Some((source(&rig.dir), feed)),
            jobs: None,
        })))
        .unwrap();
    rig.until("new block applied", |r| {
        crate::lock(&r.calls).applied.len() == 3
    });
}

#[test]
fn a_board_that_answered_once_stays_backed_off_and_one_that_never_did_is_handed_back() {
    let mut known = State::default();
    known.boards.insert(
        "0.9.1".into(),
        state::BoardState {
            backed_off: true,
            ..state::BoardState::default()
        },
    );
    let mut quiet = rig("keymux-lykboard-known", Some(&known), 0);
    crate::lock(&quiet.board).answers = false;
    quiet.run_for(Duration::from_millis(1600));
    assert_eq!(crate::lock(&quiet.seen).not_a_board, 0);
    assert!(quiet.state().boards["0.9.1"].backed_off);

    let mut unknown = rig("keymux-lykboard-unknown", None, 0);
    crate::lock(&unknown.board).answers = false;
    unknown.run_for(Duration::from_millis(1600));
    assert_eq!(crate::lock(&unknown.seen).not_a_board, 1);
    // It answers later after all: backed off then
    crate::lock(&unknown.board).answers = true;
    unknown.until("late hello", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
}

#[test]
fn a_board_with_the_dictionary_keymux_would_push_is_taken_as_it_is() {
    let mut rig = rig("keymux-lykboard-adopt", None, 0);
    *crate::lock(&rig.pack_crc) = 111;
    rig.until("adopted", |r| r.base_crc() == Some(111));
    rig.steps(10);
    assert_eq!(crate::lock(&rig.calls).packs, 1);
    assert_eq!(crate::lock(&rig.calls).pushes, 0);
    // The overlay then says how keymux's files differ from that base: nothing
    assert!(crate::lock(&rig.board).overlay.is_empty());
}

#[test]
fn an_outline_changed_on_both_sides_goes_to_the_later_and_offline_edits_go_out_at_connect() {
    let mut rig = rig("keymux-lykboard-conflict", None, 0);
    rig.until("pushed", |r| r.base_crc() == Some(222));
    rig.steps(5);
    // keymux's file changes KAT (now), the board changed KAT long ago: keymux wins
    write_dicts(&rig.dir, "{\n  \"KAT\": \"kitten\"\n}\n", MAIN);
    crate::lock(&rig.board).board_put(bits("KAT"), "cot", 1_000);
    rig.reload();
    rig.until("keymux's kept", |r| {
        r.overlay("KAT").is_some_and(|e| e.1 == "kitten")
    });
    let user = std::fs::read_to_string(steno_dir(&rig.dir).join("00-user.json")).unwrap();
    assert!(user.contains("kitten") && !user.contains("cot"));
    let log = std::fs::read_to_string(rig.dir.join("state/board-sync.log")).unwrap();
    assert!(
        log.contains("changed on both sides") && log.contains("keymux wins"),
        "{log}"
    );

    // Offline: the board goes away, the file changes, it comes back: the edit goes out
    crate::lock(&rig.board).answers = false;
    rig.until("lapsed", |r| !crate::lock(&r.status).connected);
    write_dicts(
        &rig.dir,
        "{\n  \"KAT\": \"kitten\",\n  \"HOEPL\": \"home\"\n}\n",
        MAIN,
    );
    rig.reload();
    rig.steps(5);
    assert!(rig.overlay("HOEPL").is_none());
    crate::lock(&rig.board).answers = true;
    rig.until("offline edit out", |r| r.overlay("HOEPL").is_some());
}

#[test]
fn many_changes_make_a_full_push_instead_of_overlay_writes() {
    let mut rig = rig("keymux-lykboard-big", None, 0);
    rig.until("pushed", |r| r.base_crc() == Some(222));
    rig.steps(5);
    // 400 different one-stroke outlines, none of them in the base
    let many: Vec<String> = (1..=400u32)
        .map(|i| format!("\"{}\": \"t{i}\"", Layout::plover().render_stroke(i << 2)))
        .collect();
    write_dicts(&rig.dir, &format!("{{{}}}", many.join(",")), MAIN);
    *crate::lock(&rig.pack_crc) = 333;
    let writes = rig.writes();
    rig.reload();
    rig.until("base 333", |r| r.base_crc() == Some(333));
    assert_eq!(crate::lock(&rig.calls).pushes, 2);
    assert_eq!(rig.writes(), writes);
}

#[test]
fn without_a_block_the_settings_are_left_alone_and_an_old_board_is_not_asked() {
    let mut rig = rig("keymux-lykboard-noblock", None, 0);
    rig.control
        .send(Control::Inputs(Box::new(Inputs {
            settings: None,
            dict: None,
            jobs: None,
        })))
        .unwrap();
    // A version-2 board: no overlay, no fingerprint
    crate::lock(&rig.board).caps = 0x7F;
    rig.until("connected", |r| crate::lock(&r.status).connected);
    rig.steps(20);
    let calls = crate::lock(&rig.calls);
    assert_eq!((calls.applied.len(), calls.packs), (0, 0));
    drop(calls);
    assert!(crate::lock(&rig.status)
        .settings
        .contains("no lykboard block"));
}

fn game_rig(name: &str) -> Rig {
    let mut rig = rig(name, None, 0);
    rig.until("backed off", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
    rig
}

fn slot(rig: &Rig) -> u8 {
    crate::lock(&rig.board).slot
}

#[test]
fn game_mode_switches_to_gaming_and_back_to_the_slot_it_was_in() {
    // Steno only with a firmware that cannot set the flag alone
    for (before, name) in [(1u8, "typing"), (2, "steno")] {
        let mut rig = game_rig(&format!("keymux-lykboard-game-{name}"));
        crate::lock(&rig.board).slot = before;
        crate::lock(&rig.board).no_game_flag = true;
        rig.control.send(Control::GameMode(Play::On)).unwrap();
        rig.until("gaming", |r| slot(r) == 0);
        rig.control.send(Control::GameMode(Play::Off)).unwrap();
        rig.until("back", |r| slot(r) == before);
        assert_eq!(crate::lock(&rig.board).activations, [0, before]);
        // And no more after that
        rig.run_for(Duration::from_millis(150));
        assert_eq!(crate::lock(&rig.board).activations.len(), 2);
    }
}

#[test]
fn game_mode_leaves_a_board_chosen_slot_and_one_already_gaming() {
    let mut rig = game_rig("keymux-lykboard-game-chosen");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    // The owner picks steno on the board while the game runs: not undone
    crate::lock(&rig.board).slot = 2;
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.run_for(Duration::from_millis(200));
    assert_eq!(slot(&rig), 2);
    assert_eq!(crate::lock(&rig.board).activations, [0]);

    // Already gaming: nothing is sent, nothing restored
    crate::lock(&rig.board).slot = 0;
    crate::lock(&rig.board).activations.clear();
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.run_for(Duration::from_millis(150));
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.run_for(Duration::from_millis(150));
    assert_eq!(crate::lock(&rig.board).activations.len(), 0);
}

#[test]
fn game_mode_waits_out_busy_and_gives_up_on_old_firmware_and_overrides() {
    let mut rig = game_rig("keymux-lykboard-game-busy");
    crate::lock(&rig.board).busy = 2;
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming after busy", |r| slot(r) == 0);

    let mut rig = game_rig("keymux-lykboard-game-old");
    crate::lock(&rig.board).no_profiles = true;
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.run_for(Duration::from_millis(200));
    assert_eq!(slot(&rig), 1);
    assert!(crate::lock(&rig.status).game.contains("no profile switch"));

    let mut rig = game_rig("keymux-lykboard-game-raw");
    crate::lock(&rig.board).overridden = true;
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.run_for(Duration::from_millis(200));
    assert_eq!(slot(&rig), 1);
    assert_eq!(crate::lock(&rig.board).activations.len(), 0);
    // Leaving the override: the next game mode works
    crate::lock(&rig.board).overridden = false;
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
}

/// Fn+top-left on the fake board: it goes to `slot` and holds it.
fn board_game_key(rig: &Rig, slot: u8) {
    let mut board = crate::lock(&rig.board);
    board.slot = slot;
    board.key_held = true;
}

#[test]
fn the_boards_game_key_leaves_a_running_game_until_it_is_pressed_again() {
    let mut rig = game_rig("keymux-lykboard-game-left");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    board_game_key(&rig, 1);
    rig.until("noticed", |r| crate::lock(&r.seen).game_left == [true]);
    assert!(crate::lock(&rig.status).game.contains("left on the board"));
    // Not put back: not by itself, not by the game losing and regaining the focus
    rig.run_for(Duration::from_millis(150));
    for play in [Play::Off, Play::Left, Play::Off, Play::Left] {
        rig.control.send(Control::GameMode(play)).unwrap();
        rig.run_for(Duration::from_millis(100));
        assert_eq!(slot(&rig), 1, "{play:?}");
    }
    assert_eq!(crate::lock(&rig.board).activations, [0]);
    // Pressed again: back in, and the switch away from the game restores typing as before
    board_game_key(&rig, 0);
    rig.until("back in", |r| {
        crate::lock(&r.seen).game_left == [true, false]
    });
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("typing", |r| slot(r) == 1);
}

/// Fn+top-left is the board's own switch: with no game in front keymux sends nothing after it, so one press is one
/// game mode change in all (the board's), whichever way and however often it goes.
#[test]
fn the_boards_game_key_without_a_game_is_the_only_switch() {
    let mut rig = game_rig("keymux-lykboard-game-own");
    for to in [0u8, 1, 0, 1] {
        board_game_key(&rig, to);
        rig.run_for(Duration::from_millis(150));
        assert_eq!(slot(&rig), to);
    }
    assert!(
        crate::lock(&rig.board).activations.is_empty(),
        "keymux switched nothing"
    );
    assert!(
        crate::lock(&rig.seen).game_left.is_empty(),
        "nothing to leave or go back to"
    );
}

/// With a game in front: one Fn+top-left is one change (the board's), keymux follows it and sends no switch of its
/// own, also when the game's window takes the focus again.
#[test]
fn one_game_key_press_with_a_game_in_front_is_one_change() {
    let mut rig = game_rig("keymux-lykboard-game-once");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    crate::lock(&rig.board).activations.clear();
    board_game_key(&rig, 1);
    rig.until("noticed", |r| crate::lock(&r.seen).game_left == [true]);
    rig.control.send(Control::GameMode(Play::Left)).unwrap();
    rig.run_for(Duration::from_millis(300));
    assert_eq!(slot(&rig), 1);
    assert!(
        crate::lock(&rig.board).activations.is_empty(),
        "keymux switched nothing"
    );
    assert_eq!(crate::lock(&rig.seen).game_left, [true]);
}

#[test]
fn a_game_key_press_just_before_the_focus_leaves_is_still_heard() {
    let mut rig = game_rig("keymux-lykboard-game-left-late");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    board_game_key(&rig, 1);
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("noticed", |r| crate::lock(&r.seen).game_left == [true]);
    assert_eq!(slot(&rig), 1);
}

#[test]
fn another_game_is_played_after_one_was_left_and_the_left_one_stays_out() {
    let mut rig = game_rig("keymux-lykboard-game-other");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    board_game_key(&rig, 1);
    rig.until("noticed", |r| !crate::lock(&r.seen).game_left.is_empty());
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("the other game", |r| slot(r) == 0);
    rig.control.send(Control::GameMode(Play::Left)).unwrap();
    rig.until("back to the left one", |r| slot(r) == 1);
}

/// What the daemon sends around the overview: `Off` while it is open, `On` again when it closes.
#[test]
fn the_overview_over_a_game_leaves_and_returns_also_quickly() {
    let mut rig = game_rig("keymux-lykboard-game-overview");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("the overview", |r| slot(r) == 1);
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("closed", |r| slot(r) == 0);
    for _ in 0..20 {
        rig.control.send(Control::GameMode(Play::Off)).unwrap();
        rig.control.send(Control::GameMode(Play::On)).unwrap();
    }
    rig.run_for(Duration::from_millis(300));
    assert_eq!(slot(&rig), 0);
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("open again", |r| slot(r) == 1);
    assert_eq!(crate::lock(&rig.seen).game_left, [] as [bool; 0]);
}

#[test]
fn game_mode_is_applied_again_after_a_reconnect() {
    let mut rig = game_rig("keymux-lykboard-game-reconnect");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    // The board goes quiet, restarts into typing, answers again
    crate::lock(&rig.board).answers = false;
    rig.until("lapsed", |r| !crate::lock(&r.status).connected);
    {
        let mut board = crate::lock(&rig.board);
        board.slot = 1;
        board.answers = true;
    }
    rig.until("gaming again", |r| slot(r) == 0);
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("typing again", |r| slot(r) == 1);
}

/// The game loses focus while the board is away: it comes back in its boot profile and stays.
#[test]
fn a_game_left_while_the_board_was_away_is_not_applied_again() {
    let mut rig = game_rig("keymux-lykboard-game-stale");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    crate::lock(&rig.board).answers = false;
    rig.until("lapsed", |r| !crate::lock(&r.status).connected);
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    {
        let mut board = crate::lock(&rig.board);
        board.slot = 1;
        board.game = false;
        board.answers = true;
    }
    rig.until("back", |r| crate::lock(&r.status).connected);
    for _ in 0..20 {
        rig.session.step(Duration::from_millis(5));
    }
    assert_eq!(slot(&rig), 1);
    assert!(!flag(&rig));
}

/// Fn+top-left in steno: the flag changes, the profile stays.
fn board_flag_key(rig: &Rig) {
    let mut board = crate::lock(&rig.board);
    board.game = !board.game;
}

fn flag(rig: &Rig) -> bool {
    crate::lock(&rig.board).game
}

/// A game in front of a board in steno (or raw): the flag follows the game, the profile never moves.
#[test]
fn game_mode_in_steno_and_raw_only_sets_the_flag() {
    for (profile, name, held) in [(2u8, "steno", false), (2, "steno", true), (3, "raw", true)] {
        let mut rig = game_rig(&format!("keymux-lykboard-flag-{name}-{held}"));
        {
            let mut board = crate::lock(&rig.board);
            board.slot = profile;
            board.overridden = held;
            board.key_held = held;
        }
        for _ in 0..3 {
            rig.control.send(Control::GameMode(Play::On)).unwrap();
            rig.until("flag on", flag);
            rig.run_for(Duration::from_millis(100));
            assert_eq!(
                crate::lock(&rig.status).game,
                format!("on (background, profile {name})")
            );
            rig.control.send(Control::GameMode(Play::Off)).unwrap();
            rig.until("flag off", |r| !flag(r));
            rig.run_for(Duration::from_millis(100));
            assert_eq!(crate::lock(&rig.status).game, "");
        }
        assert_eq!(slot(&rig), profile);
        let board = crate::lock(&rig.board);
        assert_eq!(board.activations, [] as [u8; 0], "no profile switch at all");
        assert_eq!(board.flags, [true, false, true, false, true, false]);
        assert_eq!(crate::lock(&rig.seen).game_left, [] as [bool; 0]);
    }
}

#[test]
fn switching_to_steno_during_a_game_stays_in_steno_after_it() {
    let mut rig = game_rig("keymux-lykboard-flag-mid-game");
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("gaming", |r| slot(r) == 0);
    board_game_key(&rig, 2);
    rig.run_for(Duration::from_millis(150));
    assert_eq!(
        crate::lock(&rig.status).game,
        "on (background, profile steno)"
    );
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("flag off", |r| !flag(r));
    rig.run_for(Duration::from_millis(150));
    assert_eq!(slot(&rig), 2);
    assert_eq!(crate::lock(&rig.board).activations, [0]);
    assert_eq!(crate::lock(&rig.seen).game_left, [] as [bool; 0]);
}

/// Steno when the game starts, the top-left key during it (gaming, the flag being on): the end of the game
/// leaves the base profile as typing.
#[test]
fn going_to_base_from_steno_during_a_game_ends_in_typing() {
    let mut rig = game_rig("keymux-lykboard-flag-to-base");
    crate::lock(&rig.board).slot = 2;
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("flag on", flag);
    board_game_key(&rig, 0);
    rig.run_for(Duration::from_millis(150));
    assert_eq!(crate::lock(&rig.status).game, "gaming profile (game mode)");
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("typing", |r| slot(r) == 1);
    assert!(!flag(&rig));
    assert_eq!(crate::lock(&rig.board).activations, [] as [u8; 0]);
}

#[test]
fn the_boards_game_key_in_steno_leaves_the_game_until_it_is_pressed_again() {
    let mut rig = game_rig("keymux-lykboard-flag-left");
    crate::lock(&rig.board).slot = 2;
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("flag on", flag);
    board_flag_key(&rig);
    rig.until("noticed", |r| crate::lock(&r.seen).game_left == [true]);
    assert!(crate::lock(&rig.status).game.contains("left on the board"));
    for play in [Play::Left, Play::Off, Play::Left] {
        rig.control.send(Control::GameMode(play)).unwrap();
        rig.run_for(Duration::from_millis(100));
        assert!(!flag(&rig), "{play:?}");
    }
    assert_eq!(crate::lock(&rig.board).flags, [true]);
    board_flag_key(&rig);
    rig.until("back in", |r| {
        crate::lock(&r.seen).game_left == [true, false]
    });
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("flag off", |r| !flag(r));
    assert_eq!(slot(&rig), 2);
    assert_eq!(crate::lock(&rig.board).activations, [] as [u8; 0]);
}

#[test]
fn a_game_key_press_in_steno_just_before_the_focus_leaves_is_still_heard() {
    let mut rig = game_rig("keymux-lykboard-flag-left-late");
    crate::lock(&rig.board).slot = 2;
    rig.control.send(Control::GameMode(Play::On)).unwrap();
    rig.until("flag on", flag);
    board_flag_key(&rig);
    rig.control.send(Control::GameMode(Play::Off)).unwrap();
    rig.until("noticed", |r| crate::lock(&r.seen).game_left == [true]);
    assert_eq!(slot(&rig), 2);
}

/// The brain is up seconds after the board: keymux's first hello finds no steno on the board,
/// and it must not stay that way, in either direction.
#[test]
fn the_caps_follow_the_brain_coming_up_and_resetting() {
    use wire::caps;
    let down = 0x7FF & !(caps::STENO_ON_BOARD | caps::DICT_OVERLAY | caps::SOLVER_OFFLOAD);
    let mut rig = rig("lykboard-brain-late", None, 0);
    crate::lock(&rig.board).caps = down;
    rig.until("connected", |r| crate::lock(&r.status).connected);
    let agreed = |r: &Rig| crate::lock(&r.status).agreed;
    assert_eq!(agreed(&rig) & caps::STENO_ON_BOARD, 0);
    // A handed-off stroke reaches the typer meanwhile
    let stroke = wire::Stroke {
        bits: bits("KAT")[0],
        repeat: 0,
        board_ms: 1,
    };
    crate::lock(&rig.inbox).push_back(stroke.encode());
    rig.until("the stroke", |r| !crate::lock(&r.seen).strokes.is_empty());
    crate::lock(&rig.board).caps = 0x7FF;
    rig.until("steno on the board", |r| {
        agreed(r) & caps::STENO_ON_BOARD != 0
    });
    assert_eq!(crate::lock(&rig.status).brain_fw, "b1");
    assert_ne!(agreed(&rig) & caps::DICT_OVERLAY, 0);
    rig.until("the dictionary synced", |r| {
        crate::lock(&r.status).dictionary == "in sync"
    });
    // The brain resets under a running session, and comes back
    crate::lock(&rig.board).caps = down;
    rig.until("the brain gone", |r| agreed(r) & caps::STENO_ON_BOARD == 0);
    assert_eq!(crate::lock(&rig.status).brain_fw, "");
    crate::lock(&rig.board).caps = 0x7FF;
    rig.until("the brain back", |r| agreed(r) & caps::STENO_ON_BOARD != 0);
    assert_eq!(crate::lock(&rig.seen).backed_off.len(), 1, "one session");
}

#[test]
fn the_boards_strokes_and_steno_profile_reach_the_overlay_hooks() {
    let mut rig = rig("lykboard-echo", None, 0);
    rig.until("connected", |r| crate::lock(&r.status).connected);
    crate::lock(&rig.board).slot = wire::slot::STENO;
    rig.until("the layer shown", |r| {
        crate::lock(&r.seen).steno_shown == [true]
    });
    let echo = wire::Echo {
        more: false,
        combo: false,
        bits: bits("KAT")[0],
        backspaces: 4,
        text: " cat".into(),
    };
    crate::lock(&rig.inbox).push_back(echo.encode());
    rig.until("the echo", |r| {
        crate::lock(&r.seen).echoes == [echo.clone()]
    });
    let text = b"overlay_control:tape:clear";
    let mut command = [0u8; wire::REPORT_LEN];
    command[0] = cmd::STENO_COMMAND;
    command[3] = text.len() as u8;
    command[4..4 + text.len()].copy_from_slice(text);
    crate::lock(&rig.inbox).push_back(command);
    rig.until("the command", |r| !crate::lock(&r.seen).commands.is_empty());
    crate::lock(&rig.board).slot = wire::slot::TYPING;
    rig.until("the layer gone", |r| {
        crate::lock(&r.seen).steno_shown == [true, false]
    });
}

#[test]
fn keymux_asks_for_the_keys_mirror_only_while_it_reads_it_and_says_goodbye() {
    let mut rig = rig("keymux-lykboard-keys-mirror", None, 5);
    crate::lock(&rig.board).caps = 0x1FFF;
    rig.until("backed off", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
    let hello_caps = |rig: &Rig| crate::lock(&rig.board).last_hello_caps;
    assert_eq!(
        hello_caps(&rig) & wire::caps::KEYS_MIRROR,
        0,
        "not reading it yet"
    );
    assert!(!crate::lock(&rig.status).keys_mirror);
    // The reader is ready: a hello at once, not at the next caps round (100 ms here)
    let hellos = crate::lock(&rig.board).hellos;
    crate::lock(&rig.seen).mirror_ready = true;
    rig.steps(2);
    assert_eq!(crate::lock(&rig.board).hellos, hellos + 1);
    assert_ne!(hello_caps(&rig) & wire::caps::KEYS_MIRROR, 0);
    assert_eq!(crate::lock(&rig.seen).mirror_agreed, [true]);
    assert!(crate::lock(&rig.status).keys_mirror);
    // The reader stops: the board is told at once
    crate::lock(&rig.seen).mirror_ready = false;
    rig.steps(2);
    assert_eq!(hello_caps(&rig) & wire::caps::KEYS_MIRROR, 0);
    assert_eq!(crate::lock(&rig.seen).mirror_agreed, [true, false]);
    // Ready again, then the session ends: a goodbye without the bit
    crate::lock(&rig.seen).mirror_ready = true;
    rig.steps(2);
    assert_eq!(crate::lock(&rig.seen).mirror_agreed, [true, false, true]);
    let board = Arc::clone(&rig.board);
    rig.control.send(Control::Shutdown).unwrap();
    rig.session.run();
    assert_eq!(
        crate::lock(&board).last_hello_caps & wire::caps::KEYS_MIRROR,
        0
    );
}

#[test]
fn a_board_without_the_mirror_agrees_to_none_however_keymux_asks() {
    let mut rig = rig("keymux-lykboard-mirror-old-board", None, 5);
    crate::lock(&rig.seen).mirror_ready = true;
    rig.until("backed off", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
    rig.steps(4);
    assert_eq!(crate::lock(&rig.seen).mirror_agreed, Vec::<bool>::new());
    // A board from before `HOST_KEYS` (bits 0-11): everything else keymux asks for
    assert_eq!(
        crate::lock(&rig.status).agreed,
        wire::caps::KEYMUX
            & !(wire::caps::HOST_KEYS | wire::caps::HOST_LEVELS | wire::caps::STROKE_CAPTURE)
    );
}

#[test]
fn a_device_that_never_answers_is_never_asked_for_the_mirror() {
    let mut rig = rig("keymux-lykboard-mirror-no-hello", None, 5);
    crate::lock(&rig.board).answers = false;
    crate::lock(&rig.seen).mirror_ready = true;
    rig.until("not a board", |r| crate::lock(&r.seen).not_a_board > 0);
    assert_eq!(
        crate::lock(&rig.board).last_hello_caps & wire::caps::KEYS_MIRROR,
        0
    );
    assert_eq!(crate::lock(&rig.seen).mirror_agreed, Vec::<bool>::new());
    assert_eq!(crate::lock(&rig.seen).backed_off, Vec::<String>::new());
}

#[test]
fn losing_the_handshake_turns_the_mirror_off_and_a_new_one_turns_it_on_again() {
    let mut rig = rig("keymux-lykboard-mirror-lapse", None, 5);
    crate::lock(&rig.board).caps = 0x1FFF;
    crate::lock(&rig.seen).mirror_ready = true;
    rig.until("mirror on", |r| {
        crate::lock(&r.seen).mirror_agreed == [true]
    });
    assert!(crate::lock(&rig.status).keys_mirror);
    // The board stops answering: a lapse, the mirror off
    crate::lock(&rig.board).answers = false;
    rig.until("mirror off", |r| {
        crate::lock(&r.seen).mirror_agreed == [true, false]
    });
    assert!(!crate::lock(&rig.status).keys_mirror);
    // It answers again: a new hello asks for it, and it is on
    crate::lock(&rig.board).answers = true;
    rig.until("mirror on again", |r| {
        crate::lock(&r.seen).mirror_agreed == [true, false, true]
    });
}

#[test]
fn the_boards_profile_switch_shows_and_hides_the_steno_layer_at_once() {
    let mut rig = rig("keymux-lykboard-profile-event", None, 5);
    // Heartbeats far apart: only the event can show it in time
    rig.session.timing.beat = Duration::from_secs(60);
    rig.until("backed off", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
    let event = |slot: u8| {
        let mut r = [0u8; wire::REPORT_LEN];
        r[0] = cmd::EVENT_PROFILE;
        r[2] = slot;
        r
    };
    crate::lock(&rig.inbox).push_back(event(wire::slot::STENO));
    rig.steps(1);
    assert_eq!(crate::lock(&rig.seen).steno_shown, [true]);
    crate::lock(&rig.inbox).push_back(event(wire::slot::TYPING));
    rig.steps(1);
    assert_eq!(crate::lock(&rig.seen).steno_shown, [true, false]);
}

#[test]
fn a_focus_change_and_a_click_reach_a_board_that_runs_steno() {
    // keymux's history forgets what is on screen when the focus moves and distrusts it after a
    // click: the board's brain keeps its own and is told the same (`HOST_KEYS`)
    let mut rig = rig("keymux-lykboard-host-keys", None, 5);
    crate::lock(&rig.board).caps = 0xFFF | wire::caps::HOST_KEYS;
    rig.until("backed off", |r| {
        crate::lock(&r.status).agreed & wire::caps::HOST_KEYS != 0
    });
    crate::steno::journal::fence_all();
    rig.until("fence passed on", |r| {
        crate::lock(&r.board)
            .host_keys
            .contains(&wire::HOST_FENCE.to_string())
    });
    crate::steno::journal::distrust_all();
    rig.until("distrust passed on", |r| {
        crate::lock(&r.board)
            .host_keys
            .contains(&wire::HOST_DISTRUST.to_string())
    });
    // What follows the board's strokes hears it too, to do as the board does (other tests
    // may move the focus as well: the marks are the process's)
    rig.until("shadow told", |r| {
        let told = &crate::lock(&r.seen).host_context;
        told.contains(&true) && told.contains(&false)
    });
}

#[test]
fn the_pcs_levels_reach_a_board_that_shows_them_and_go_again_while_unchanged() {
    // The board's volume and display knobs show the PC's level on their meter (`HOST_LEVELS`):
    // keymux sends it when it changes and every `Timing::levels`, so the board (which drops a
    // level after 3 s) never shows one keymux stopped sending
    let mut rig = rig("keymux-lykboard-host-levels", None, 5);
    let first = wire::HostLevels {
        levels: [Some((790, false)), Some((1000, true)), None],
    };
    crate::lock(&rig.seen).levels = Some((first, 1));
    crate::lock(&rig.board).caps = 0xFFF | wire::caps::HOST_LEVELS;
    rig.until("agreed", |r| {
        crate::lock(&r.status).agreed & wire::caps::HOST_LEVELS != 0
    });
    rig.until("levels sent", |r| {
        !crate::lock(&r.board).host_levels.is_empty()
    });
    assert_eq!(
        crate::lock(&rig.board).host_levels[0],
        wire::host_levels(&first)
    );
    // a change goes at once
    let louder = wire::HostLevels {
        levels: [Some((850, false)), Some((1000, true)), None],
    };
    crate::lock(&rig.seen).levels = Some((louder, 2));
    rig.steps(2);
    assert_eq!(
        crate::lock(&rig.board).host_levels.last(),
        Some(&wire::host_levels(&louder))
    );
    // unchanged: again after a while, not every round
    let sent = crate::lock(&rig.board).host_levels.len();
    rig.steps(2);
    assert_eq!(crate::lock(&rig.board).host_levels.len(), sent);
    rig.until("sent again", |r| {
        crate::lock(&r.board).host_levels.len() > sent
    });
}

#[test]
fn a_board_without_the_levels_gets_none() {
    let mut rig = rig("keymux-lykboard-no-levels", None, 5);
    crate::lock(&rig.seen).levels = Some((wire::HostLevels::default(), 1));
    rig.until("backed off", |r| {
        !crate::lock(&r.seen).backed_off.is_empty()
    });
    rig.steps(20);
    assert_eq!(crate::lock(&rig.board).host_levels, Vec::<Report>::new());
}

#[test]
fn an_open_window_takes_the_boards_strokes_and_gives_them_back_when_it_closes() {
    let mut rig = rig("keymux-lykboard-capture", None, 5);
    crate::lock(&rig.board).caps = 0xFFF | wire::caps::STENO_ON_BOARD | wire::caps::STROKE_CAPTURE;
    rig.until("agreed", |r| {
        crate::lock(&r.status).agreed & wire::caps::STROKE_CAPTURE != 0
    });
    rig.steps(2);
    assert_eq!(
        crate::lock(&rig.board).captures,
        [0],
        "told once on connect"
    );
    crate::lock(&rig.seen).window_open = true;
    rig.steps(3);
    assert_eq!(crate::lock(&rig.board).captures, [0, 1]);
    crate::lock(&rig.seen).window_open = false;
    rig.steps(3);
    assert_eq!(crate::lock(&rig.board).captures, [0, 1, 0]);
}
