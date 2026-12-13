//! Changing the dictionaries while typing: an entry added is struck at once, and what a reload
//! does (reading files, learning a notation, freeing the old copy) never happens on the thread
//! that turns keys into strokes. Through a real engine over files in a temporary folder.

use super::unload_tests::Rig;
use super::*;
use crate::steno::journal;
use std::fmt::Write as _;
use std::fs;

/// A theory folder of about `entries` entries over `files` files, its keys partly spelled in a
/// notation file (`PH` written `M`) that says so, as a real theory's are: everything a reload
/// can be made to do by a change to one file.
fn theory(dir: &Path, files: usize, entries: usize) {
    let layout = Layout::plover();
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for file in 0..files {
        let mut json = String::from("{");
        for i in 0..entries / files {
            let strokes = 1 + (next() % 3) as usize;
            let outline: Vec<String> = (0..strokes)
                .map(|_| {
                    let bits = (next() as u32 & 0x7F_FFFF) | 1 << 9;
                    layout.render_stroke(bits).replacen("PH", "M", 1)
                })
                .collect();
            if i > 0 {
                json.push(',');
            }
            let _ = write!(json, "\"{}\": \"w{file}x{i}\"", outline.join("/"));
        }
        json.push('}');
        fs::write(dir.join(format!("{file:02}-part.json")), json).unwrap();
    }
    fs::write(
        dir.join(super::super::notation::FILE_NAME),
        r#"{"left": {"PH": "M"}, "spelled": "keys"}"#,
    )
    .unwrap();
}

fn engine(rig: &Rig) -> StenoEngine {
    let history = journal::new_shared(crate::steno::formatter::Formatter::default());
    StenoEngine::from_config(&rig.config(), true, &rig.config_dir, None, &history, "t").unwrap()
}

/// The next dictionary the hub sends this engine, within `within`.
fn arriving(engine: &StenoEngine, within: Duration) -> Option<Arc<Chain>> {
    engine.updates.as_ref()?.recv_timeout(within).ok()
}

/// Timing of what a stroke pays when a dictionary arrives, over a big synthetic theory (or a real
/// one copied from `KEYMUX_BENCH_DIR`):
/// `cargo test --release bench_swap -- --ignored --nocapture`
#[test]
#[ignore = "timing only"]
fn bench_swap_after_one_file_changes() {
    let rig = Rig::new("bench-swap");
    fs::remove_file(rig.dict_dir.join("01.json")).unwrap();
    match std::env::var_os("KEYMUX_BENCH_DIR") {
        Some(from) => {
            for entry in fs::read_dir(from).unwrap().flatten() {
                if entry.path().is_file() {
                    fs::copy(entry.path(), rig.dict_dir.join(entry.file_name())).unwrap();
                }
            }
        }
        None => theory(&rig.dict_dir, 15, 300_000),
    }
    let mut engine = engine(&rig);
    let started = Instant::now();
    engine.wait_until_loaded();
    println!("first load: {:?}", started.elapsed());
    // Whatever the first load sent after the first copy (a notation learned late) is taken
    while arriving(&engine, Duration::from_secs(3)).is_some() {}
    let define = Instant::now();
    engine.define("STKPWHR-FRPBLGTS".into(), "defined".into());
    println!("an entry added on the fly: {:?}", define.elapsed());
    for round in 0..3 {
        let added = rig.dict_dir.join("00-added.json");
        fs::write(&added, format!(r#"{{"STKPWHR-FRPBLG": "added{round}"}}"#)).unwrap();
        let changed = Instant::now();
        let dict = arriving(&engine, Duration::from_secs(30)).expect("a reload");
        println!(
            "round {round}: reload arrived after {:?}",
            changed.elapsed()
        );
        let swap = Instant::now();
        engine.use_dictionary(dict);
        println!(
            "round {round}: the stroke thread spent {:?} on the swap",
            swap.elapsed()
        );
        while let Some(dict) = arriving(&engine, Duration::from_secs(3)) {
            let swap = Instant::now();
            engine.use_dictionary(dict);
            println!("round {round}: and {:?} on a later update", swap.elapsed());
        }
    }
}

/// What `outline` types with the dictionary the engine has now.
fn means(engine: &StenoEngine, outline: &str) -> Option<String> {
    let strokes = Layout::plover().parse_strokes(outline).unwrap();
    engine.translator.chain().lookup(&strokes)
}

/// Tick the engine, taking in whatever dictionaries arrive, until `done` or ten seconds.
fn pump(engine: &mut StenoEngine, done: impl Fn(&StenoEngine) -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done(engine) {
        assert!(Instant::now() < end, "never got there");
        engine.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn loaded(rig: &Rig) -> StenoEngine {
    let mut engine = engine(rig);
    engine.wait_until_loaded();
    // Nothing more to come from the first load before a test changes anything
    pump(&mut engine, |e| e.translator.chain().notation().is_some());
    engine
}

#[test]
fn an_entry_added_is_struck_by_the_next_stroke_with_no_reload() {
    let rig = Rig::new("swap-define");
    let mut engine = loaded(&rig);
    assert_eq!(means(&engine, "TKPW").as_deref(), Some("good"));
    engine.define("TKPW".into(), "glad".into());
    // No dictionary came in between: the very next stroke sees it
    assert!(matches!(
        engine.updates.as_ref().unwrap().try_recv(),
        Err(TryRecvError::Empty)
    ));
    assert_eq!(means(&engine, "TKPW").as_deref(), Some("glad"));
    let out = engine.translate(Layout::plover().parse_stroke("TKPW").unwrap(), false);
    assert!(format!("{out:?}").contains("glad"), "{out:?}");
}

#[test]
fn strokes_during_a_slow_reload_are_not_held_up() {
    let rig = Rig::new("swap-slow");
    let mut engine = loaded(&rig);
    fs::write(rig.dict_dir.join(".slow-reload"), "800").unwrap();
    let text = fs::read_to_string(rig.dict_dir.join("01.json")).unwrap();
    fs::write(
        rig.dict_dir.join("01.json"),
        text.replacen('{', r#"{"TPOBGS": "fox","#, 1),
    )
    .unwrap();
    let kat = Layout::plover().parse_stroke("KAT").unwrap();
    let mut slowest = Duration::ZERO;
    let started = Instant::now();
    // Typing on through the reload and the swap that ends it
    while means(&engine, "TPOBGS").is_none() {
        assert!(started.elapsed() < Duration::from_secs(10), "no reload");
        let stroke = Instant::now();
        engine.tick(Instant::now());
        let out = engine.translate(kat, false);
        slowest = slowest.max(stroke.elapsed());
        assert!(format!("{out:?}").contains("cat"), "{out:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        started.elapsed() >= Duration::from_millis(700),
        "the reload was slow"
    );
    assert!(
        slowest < Duration::from_millis(50),
        "a stroke took {slowest:?} during a reload"
    );
}

#[test]
fn the_stroke_thread_learns_no_notation_when_dictionaries_arrive() {
    let rig = Rig::new("swap-notation");
    theory(&rig.dict_dir, 5, 30_000);
    let mut engine = loaded(&rig);
    // The theory's notation, learned on the loader thread, came with the dictionaries
    assert!(engine.notation.spells_keys());
    fs::write(rig.dict_dir.join("00-added.json"), r#"{"STKPW": "added"}"#).unwrap();
    let mut swaps = 0;
    let end = Instant::now() + Duration::from_secs(20);
    // The new dictionaries, and then the same with their notation learned again
    while swaps < 2 && Instant::now() < end {
        let Some(dict) = arriving(&engine, Duration::from_millis(100)) else {
            continue;
        };
        let swap = Instant::now();
        engine.use_dictionary(dict);
        let took = swap.elapsed();
        assert!(took < Duration::from_millis(20), "a swap took {took:?}");
        swaps += 1;
    }
    assert_eq!(swaps, 2, "the dictionaries, then their notation");
    assert_eq!(means(&engine, "STKPW").as_deref(), Some("added"));
}

#[test]
fn a_reload_keeps_every_entry_and_the_order_of_the_files() {
    let rig = Rig::new("swap-order");
    fs::write(rig.dict_dir.join("00-user.json"), r#"{"KAT": "kitten"}"#).unwrap();
    let mut engine = loaded(&rig);
    assert_eq!(means(&engine, "KAT").as_deref(), Some("kitten"));
    // A later file changes: the earlier one still wins where both have an outline
    let text = fs::read_to_string(rig.dict_dir.join("01.json")).unwrap();
    fs::write(
        rig.dict_dir.join("01.json"),
        text.replacen('{', r#"{"TPOBGS": "fox","#, 1)
            .replace("\"dog\"", "\"hound\""),
    )
    .unwrap();
    pump(&mut engine, |e| means(e, "TPOBGS").is_some());
    assert_eq!(means(&engine, "KAT").as_deref(), Some("kitten"));
    assert_eq!(means(&engine, "TKOG").as_deref(), Some("hound"));
    assert_eq!(means(&engine, "TKPW").as_deref(), Some("good"));
    // The earlier file changes: it wins over the later one at once
    fs::write(
        rig.dict_dir.join("00-user.json"),
        r#"{"KAT": "kitten", "TKPW": "great"}"#,
    )
    .unwrap();
    pump(&mut engine, |e| {
        means(e, "TKPW").as_deref() == Some("great")
    });
    assert_eq!(means(&engine, "KAT").as_deref(), Some("kitten"));
    assert_eq!(means(&engine, "TPOBGS").as_deref(), Some("fox"));
}

#[test]
fn a_file_written_again_as_it_was_sends_no_dictionary() {
    let rig = Rig::new("swap-same");
    let engine = loaded(&rig);
    let file = rig.dict_dir.join("01.json");
    let text = fs::read(&file).unwrap();
    // As a tool saving what the file already holds does: new time, same bytes
    std::thread::sleep(Duration::from_millis(20));
    fs::write(&file, &text).unwrap();
    assert!(
        arriving(&engine, Duration::from_millis(1500)).is_none(),
        "a file saved unchanged reloaded the dictionaries"
    );
}

#[test]
fn an_entry_added_during_a_reload_is_not_lost() {
    let rig = Rig::new("swap-race");
    let mut engine = loaded(&rig);
    fs::write(rig.dict_dir.join(".slow-reload"), "500").unwrap();
    // A reload starts that knows nothing of the entry added while it runs
    let text = fs::read_to_string(rig.dict_dir.join("01.json")).unwrap();
    fs::write(
        rig.dict_dir.join("01.json"),
        text.replacen('{', r#"{"TPOBGS": "fox","#, 1),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    engine.define("TKOG".into(), "hound".into());
    assert_eq!(means(&engine, "TKOG").as_deref(), Some("hound"));
    pump(&mut engine, |e| means(e, "TPOBGS").is_some());
    assert_eq!(
        means(&engine, "TKOG").as_deref(),
        Some("hound"),
        "the reload dropped the entry added while it ran"
    );
    assert_eq!(engine.defined.len(), 1);
    // Its file is saved and read: the file holds it now, and nothing is kept on the side
    fs::remove_file(rig.dict_dir.join(".slow-reload")).unwrap();
    fs::write(rig.dict_dir.join("00-added.json"), r#"{"TKOG": "hound"}"#).unwrap();
    pump(&mut engine, |e| e.defined.is_empty());
    assert_eq!(means(&engine, "TKOG").as_deref(), Some("hound"));
}
