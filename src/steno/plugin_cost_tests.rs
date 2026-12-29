//! What lyk's solver plugin costs keymux on the real theory: compiling and loading it, the memory
//! an instance holds, and a reading per stroke asked the way the translator asks it. The sample
//! is lykboard's `solver-bench`'s (every Nth backup no other file shadows, whose strokes the
//! solver parses), so the two compare: the same decoder, native there and WebAssembly here.
//!
//! ```sh
//! KEYMUX_COST_THEORY=~/code/noahlyk/lyk-steno-theory/out/lyk \
//!   cargo test --release --lib cost_tests -- --ignored --nocapture
//! ```
//!
//! `KEYMUX_COST_STEP` (default 100) picks every Nth backup. Prints aggregates only, never an
//! outline or a word.

use super::{compiled, Plugin};
use crate::steno::dict::Dictionary;
use crate::steno::layout::Layout;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wasmtime::{Engine, Module};

/// This process's resident memory, in MB.
fn rss_mb() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok())
        })
        .unwrap_or(0.0)
        / 1024.0
}

/// `"outline": "word",` lines of a Plover JSON file lyk writes, as `solver-bench` reads them.
fn rows(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim().trim_end_matches(',').strip_prefix('"')?;
            let at = l.find("\": \"")?;
            Some((
                l[..at].to_string(),
                l[at + 4..].strip_suffix('"')?.to_lowercase(),
            ))
        })
        .collect()
}

/// Whether lyk's solver reads `text` as one stroke: its `parse_stroke`, which `solver-bench`
/// keeps a backup by.
fn parses(text: &str) -> bool {
    const KEYS: &[u8; 23] = b"#STKPWHRAO*EUFRPBLGTSDZ";
    const RIGHT_START: usize = 13;
    // The join key `+` or the spelling key `~` first, or neither
    let (join, spell, text) = text
        .strip_prefix('+')
        .map(|rest| (true, false, rest))
        .or_else(|| text.strip_prefix('~').map(|rest| (false, true, rest)))
        .unwrap_or((false, false, text));
    let (mut keys, mut weak, mut cursor) = (0u32, false, 0usize);
    for c in text.chars() {
        if c == 'ə' || c == '\'' {
            if weak || cursor > 1 {
                return false;
            }
            weak = true;
            continue;
        }
        if c == '-' {
            cursor = cursor.max(RIGHT_START);
            continue;
        }
        let Ok(c) = u8::try_from(c) else {
            return false;
        };
        let Some(at) = KEYS[cursor..].iter().position(|&k| k == c) else {
            return false;
        };
        keys += 1;
        cursor += at + 1;
    }
    keys > 0 || (join && !weak) || (weak && !join && !spell && text == "ə")
}

struct Times(Vec<Duration>);

impl Times {
    fn line(&mut self) -> String {
        self.0.sort();
        let n = self.0.len().max(1);
        let at = |p: usize| self.0.get((n - 1) * p / 100).copied().unwrap_or_default();
        let mean = self.0.iter().sum::<Duration>() / u32::try_from(n).unwrap_or(u32::MAX);
        format!(
            "mean {:>7.0?}  p50 {:>7.0?}  p95 {:>7.0?}  p99 {:>7.0?}  max {:>7.0?}",
            mean,
            at(50),
            at(95),
            at(99),
            self.0.last().copied().unwrap_or_default()
        )
    }
}

#[test]
#[ignore = "needs a built theory folder in KEYMUX_COST_THEORY"]
#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn solver_plugin_cost() {
    let Some(dir) = std::env::var_os("KEYMUX_COST_THEORY").map(PathBuf::from) else {
        eprintln!("KEYMUX_COST_THEORY is not set: skipped");
        return;
    };
    let step: usize = std::env::var("KEYMUX_COST_STEP")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(100);
    let cache = std::env::temp_dir().join(format!("keymux-cost-{}", std::process::id()));
    let source = dir.join("05-lyk-solver.rs");

    let t = Instant::now();
    let wasm = compiled(&source, &cache).expect("the plugin compiles");
    println!("rustc to wasm, empty cache: {:?}", t.elapsed());
    let t = Instant::now();
    let _ = compiled(&source, &cache).expect("the plugin is cached");
    println!("the same, cached: {:?}", t.elapsed());

    let t = Instant::now();
    let _ = super::module_of(&wasm).expect("the module compiles");
    let first = t.elapsed();
    let t = Instant::now();
    let _ = super::module_of(&wasm).expect("the module is shared");
    println!(
        "module for a load: {first:?}, for a second engine's load: {:?}",
        t.elapsed()
    );
    let before = rss_mb();
    let t = Instant::now();
    let module = Module::from_file(&Engine::default(), &wasm).expect("the module compiles");
    println!(
        "wasmtime compile (Module::from_file, every load): {:?}, RSS +{:.0} MB",
        t.elapsed(),
        rss_mb() - before
    );
    let before = rss_mb();
    let t = Instant::now();
    let mut plugin = Plugin::instantiate("05-lyk-solver".into(), module).unwrap();
    println!(
        "instance: {:?}, RSS +{:.0} MB",
        t.elapsed(),
        rss_mb() - before
    );
    let before = rss_mb();
    let t = Instant::now();
    plugin.init().expect("init runs");
    println!(
        "init (the model decoded into the instance's heap): {:?}, RSS +{:.0} MB",
        t.elapsed(),
        rss_mb() - before
    );
    if let Some(memory) = plugin.memory {
        println!(
            "instance memory after init: {:.0} MB",
            memory.data_size(&plugin.store) as f64 / 1e6
        );
    }

    // The misses: backups no other file shadows, as solver-bench takes them
    let mut shadowed = HashSet::new();
    for entry in std::fs::read_dir(&dir).expect("the theory folder") {
        let path = entry.expect("an entry").path();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            && (name.starts_with("02-") || name.starts_with("03-"))
            && !name.contains("backups")
        {
            let text = std::fs::read_to_string(&path).expect("a dictionary file");
            shadowed.extend(rows(&text).into_iter().map(|(o, _)| o));
        }
    }
    let backups =
        std::fs::read_to_string(dir.join("02-lyk-backups.json")).expect("02-lyk-backups.json");
    let sample: Vec<(String, String)> = rows(&backups)
        .into_iter()
        .step_by(step.max(1))
        .filter(|(outline, _)| !shadowed.contains(outline) && outline.split('/').all(parses))
        .collect();
    drop(backups);
    let strokes: usize = sample.iter().map(|(o, _)| o.split('/').count()).sum();
    println!(
        "misses: {} (every {step}th backup), {strokes} strokes",
        sample.len()
    );

    // Stroke by stroke, as the translator asks: after each stroke, the run so far
    let (mut per_stroke, mut per_miss, mut right) = (Times(Vec::new()), Times(Vec::new()), 0);
    for (outline, word) in &sample {
        let parts: Vec<&str> = outline.split('/').collect();
        let mut total = Duration::ZERO;
        let mut last = None;
        for k in 1..=parts.len() {
            let so_far = parts[..k].join("/");
            let t = Instant::now();
            last = plugin.fallback(&so_far);
            let took = t.elapsed();
            per_stroke.0.push(took);
            total += took;
        }
        per_miss.0.push(total);
        right += usize::from(last.map(|text| text.to_lowercase()).as_deref() == Some(word));
    }
    // The whole run at once, right after another run
    let mut whole = Times(Vec::new());
    for (outline, _) in &sample {
        let t = Instant::now();
        let _ = plugin.fallback(outline);
        whole.0.push(t.elapsed());
    }
    println!(
        "answer right {:.1}%",
        100.0 * right as f64 / sample.len().max(1) as f64
    );
    println!("  per stroke:           {}", per_stroke.line());
    println!("  per miss, by strokes: {}", per_miss.line());
    println!("  whole run at once:    {}", whole.line());
    if let Some(memory) = plugin.memory {
        println!(
            "instance memory after the sample: {:.0} MB",
            memory.data_size(&plugin.store) as f64 / 1e6
        );
    }

    // Through the chain, as the translator gets it: the reading thread asked and waited on
    let chain =
        crate::steno::plugin::Chain::test_with_plugin(Dictionary::default(), &source, &cache);
    let layout = Layout::plover();
    let firsts: Vec<(u32, String)> = sample
        .iter()
        .filter_map(|(outline, _)| {
            let first = outline.split('/').next()?;
            layout
                .parse_stroke(first)
                .map(|bits| (bits, first.to_string()))
        })
        .collect();
    let _ = chain.lookup(&[firsts.first().map_or(1, |f| f.0)]);
    let (mut direct, mut through) = (Times(Vec::new()), Times(Vec::new()));
    for (bits, first) in &firsts {
        let t = Instant::now();
        let _ = chain.lookup(&[*bits]);
        through.0.push(t.elapsed());
        let t = Instant::now();
        let _ = plugin.fallback(first);
        direct.0.push(t.elapsed());
    }
    println!("one stroke, {} of them:", firsts.len());
    println!("  in place:             {}", direct.line());
    println!("  through the chain:    {}", through.line());

    // What the hop to the reading thread costs by itself: a reader that answers at once
    let idle = crate::steno::plugin::Chain::test_with_reader(
        Dictionary::default(),
        Layout::plover(),
        Box::new(|_: &str, _: &str, _: Option<&crate::steno::strokes::Window>| None),
    );
    let mut hop = Times(Vec::new());
    for (bits, _) in &firsts {
        let t = Instant::now();
        let _ = idle.lookup(&[*bits]);
        hop.0.push(t.elapsed());
    }
    println!("  the hop alone:        {}", hop.line());
    let _ = std::fs::remove_dir_all(&cache);
}

/// How long a steno engine takes to load the real theory folder, cold (nothing cached: the
/// dictionaries parsed, the plugin compiled) and warm (the daemon's usual start), and the memory
/// it holds. Same variable as above; the folder is copied without its backups file.
#[test]
#[ignore = "needs a built theory folder in KEYMUX_COST_THEORY"]
#[allow(clippy::cast_precision_loss)]
fn theory_load_cost() {
    use crate::steno::formatter::Formatter;
    use crate::steno::journal::new_shared;
    use crate::steno::StenoEngine;
    let Some(theory) = std::env::var_os("KEYMUX_COST_THEORY").map(PathBuf::from) else {
        eprintln!("KEYMUX_COST_THEORY is not set: skipped");
        return;
    };
    // KEYMUX_COST_ROOT keeps the copy and its caches for the next run: a warm start in a new
    // process, as the daemon's
    let kept = std::env::var_os("KEYMUX_COST_ROOT").map(PathBuf::from);
    let root = kept.clone().unwrap_or_else(|| {
        std::env::temp_dir().join(format!("keymux-load-{}", std::process::id()))
    });
    let dir = root.join("lyk");
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = 0;
    for entry in std::fs::read_dir(&theory).expect("the theory folder") {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_file() && !name.contains("backups") {
            bytes += std::fs::copy(&path, dir.join(&name)).unwrap();
        }
    }
    println!(
        "theory folder: {:.1} MB without its backups",
        bytes as f64 / 1e6
    );
    let config: crate::config::StenoConfig = ron::from_str(&format!(
        "(dictionaries: [{:?}], extra_keys: ['+', 'ə'])",
        dir.display()
    ))
    .unwrap();
    let mut engines = Vec::new();
    for run in ["cold", "warm", "warm again"] {
        let before = rss_mb();
        let t = Instant::now();
        let history = new_shared(Formatter::default());
        let mut engine =
            StenoEngine::from_config(&config, false, &root, None, &history, "cost").unwrap();
        while engine.dictionary_handle().is_none() {
            engine.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
        println!(
            "{run}: ready in {:?}, {} outlines, RSS +{:.0} MB",
            t.elapsed(),
            engine.dictionary_handle().map_or(0, |d| d.len()),
            rss_mb() - before
        );
        engines.push(engine);
    }
    drop(engines);
    if kept.is_none() {
        let _ = std::fs::remove_dir_all(&root);
    }
}
