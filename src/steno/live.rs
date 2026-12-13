//! Dictionaries that follow their files. Edit, add, move or remove a dictionary file and the
//! running steno layers pick it up, with nothing to restart and no reload command.
//!
//! One copy of each set of dictionaries is shared by every keyboard that uses it. A layer
//! subscribes to its set and is sent the dictionary: first when it is loaded, then again each
//! time the files change. Typing is never held up: loading happens on a worker thread running
//! at low priority, and the layer swaps the new dictionary in between two strokes.
//!
//! Waiting costs nothing. The worker sleeps on a channel until the watcher has something for
//! it, and the watcher is the kernel's inotify, which wakes only when a watched file changes.
//! An edit is acted on after things have been quiet for [`QUIET`], so an editor saving in
//! several steps, or a download writing a big file, is one reload.
//!
//! A reload that finds a file it can't read, such as one saved half-finished, keeps the
//! dictionary already in use and tries again on the next change.
//!
//! Everything a reload costs is paid here, never by a stroke: the theory's notation is worked
//! out on the worker and sent with the dictionary (a notation that spells keys reads every
//! dictionary file, half a second on a full theory), and a layer hands the copy it lets go of
//! back to the worker to free ([`retire`]). The new dictionary is sent first, with the notation
//! it had, and again with its new notation once that is learned.

use super::dict_notice::{deliver, Candidate, Notices};
use super::layout::Layout;
use super::notation::Notation;
use super::parts::Parts;
use super::plugin::Chain;
use super::run_control::Trust;
use super::source::expand;
use crate::lock;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// How long the files must stay unchanged before they are read again
const QUIET: Duration = Duration::from_millis(50);

/// Niceness of the worker thread: loading a big dictionary mustn't compete with typing
const WORKER_NICE: libc::c_int = 10;

/// What a layer's dictionaries are made of: files and folders in priority order, the folder
/// holding cached copies of the parsed result, and the steno [`Layout`] to parse them against -
/// two layers with the same files but different theories (different `extra_keys`) must never
/// share a parsed copy, since the same text can parse to different outlines under each.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    roots: Vec<PathBuf>,
    cache_dir: PathBuf,
    layout: Layout,
    /// Which files may run inline shell commands: two layers with different trust must not
    /// share a layered dictionary
    trust: Trust,
}

#[derive(Default)]
struct Entry {
    /// The dictionary built from `parts` as they were at generation `built_from`
    latest: Option<Arc<Chain>>,
    built_from: u64,
    /// Every file parsed on its own, kept between reloads: only a changed file is read again
    parts: Parts,
    /// The theory notation file beside the dictionaries as last seen (see [`NotationStamp`])
    notation: Option<NotationStamp>,
    subscribers: Vec<Sender<Arc<Chain>>>,
    /// What was last said to the user about these files, so a flapping save is not a stream of
    /// notifications
    notices: Notices,
    /// The files whose ignored inline shell commands have been logged, with the count logged
    shells_logged: HashMap<PathBuf, usize>,
    /// Unloaded (`{:engine:unload}`): nothing is held and nothing is read again, not even when
    /// the files change, until a layer subscribes to it again
    unloaded: bool,
}

/// What the watcher needs to judge an event, shared with its callback.
#[derive(Default)]
struct Interest {
    roots: Vec<PathBuf>,
    cache_dirs: Vec<PathBuf>,
}

impl Interest {
    /// Whether a change at `path` could change a dictionary: it is in or is one of the roots,
    /// and is not a cached copy being written.
    fn matches(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path.starts_with(root))
            && !self.cache_dirs.iter().any(|dir| path.starts_with(dir))
    }
}

#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    watcher: Option<RecommendedWatcher>,
    /// Folders the watcher already has, and whether it takes their sub-folders too
    watched: HashSet<(PathBuf, bool)>,
}

enum Job {
    /// Bring this set up to date now: a layer has just subscribed to it. Boxed: a `Key` now
    /// carries a whole steno [`Layout`], making it much bigger than `Changed`'s no data at all.
    Check(Box<Key>),
    /// Something under a watched path changed: wait for quiet, then check every set
    Changed,
    /// Drop everything held for the sets cached in this folder, give the memory back, and say
    /// when that is done
    Unload(PathBuf, Sender<()>),
    /// Something a layer let go of (a dictionary, a notation), to be freed here: freeing a big
    /// one is not done between two strokes
    Retire(Box<dyn Send>),
}

/// Whether the dictionaries cached in one folder are unloaded, shared by every layer that uses
/// that folder: one layer unloading unloads them all, and a config reload that rebuilds the
/// layers leaves them unloaded until a stroke needs them.
#[derive(Debug, Default)]
struct ScopeState {
    /// Counts unloads, so a layer can tell that one happened while it was not looking
    epoch: AtomicU64,
    unloaded: AtomicBool,
}

/// A layer's handle on its folder's [`ScopeState`].
#[derive(Debug, Clone, Default)]
pub struct Scope(Arc<ScopeState>);

impl Scope {
    /// How many times the dictionaries have been unloaded.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.0.epoch.load(Ordering::Acquire)
    }

    /// Whether the dictionaries are unloaded right now (and nothing has asked for them since).
    #[must_use]
    pub fn is_unloaded(&self) -> bool {
        self.0.unloaded.load(Ordering::Acquire)
    }
}

/// The [`Scope`] of the dictionaries cached in `cache_dir`.
#[must_use]
pub fn scope(cache_dir: &Path) -> Scope {
    static SCOPES: OnceLock<Mutex<HashMap<PathBuf, Scope>>> = OnceLock::new();
    lock(SCOPES.get_or_init(Mutex::default))
        .entry(cache_dir.to_path_buf())
        .or_default()
        .clone()
}

/// Unload the dictionaries cached in `cache_dir`.
///
/// What the hub holds is dropped on the worker thread, the memory given back to the system, and
/// the receiver is sent a message when that is done. Layers drop their own copy themselves (they see the scope's epoch change), so the memory
/// is only freed once they have; call this after the calling layer has dropped its own.
pub fn unload(cache_dir: &Path) -> Receiver<()> {
    let scope = scope(cache_dir);
    scope.0.unloaded.store(true, Ordering::Release);
    scope.0.epoch.fetch_add(1, Ordering::AcqRel);
    let (done, wait) = mpsc::channel();
    let _ = hub().jobs.send(Job::Unload(cache_dir.to_path_buf(), done));
    wait
}

/// Free `value` on the dictionary thread instead of this one.
///
/// A layer swapping in a new dictionary hands over the old one, whose last copy may be its own:
/// freeing a whole theory's tables, or a notation's, must not delay the stroke that follows.
pub fn retire<T: Send + 'static>(value: T) {
    // With the thread gone (never, while the process runs) it is freed here after all
    let _ = hub().jobs.send(Job::Retire(Box::new(value)));
}

/// Whether the hub holds a loaded dictionary or parsed files for the sets cached in `dir`.
#[cfg(test)]
pub(crate) fn holds(dir: &Path) -> bool {
    lock(&hub().state).entries.iter().any(|(key, entry)| {
        key.cache_dir == dir && (entry.latest.is_some() || !entry.parts.is_empty())
    })
}

/// The resident memory of this process in kilobytes, or 0 where `/proc` can't say.
#[must_use]
pub fn resident_kb() -> u64 {
    std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|statm| statm.split_whitespace().nth(1)?.parse::<u64>().ok())
        .map_or(0, |pages| pages * 4)
}

/// Hand freed heap back to the system. Dictionaries are packed arrays that are freed in a few
/// large blocks, but the allocator keeps what it freed from the top of its arenas unless asked.
pub fn trim_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: plain call into glibc's allocator, which is what this process allocates with.
    unsafe {
        libc::malloc_trim(0);
    }
}

fn drop_held(dir: &Path, done: &Sender<()>) {
    let before = resident_kb();
    let scope = scope(dir);
    let held: Vec<_> = {
        let mut state = lock(&hub().state);
        // Asked for again since the unload was queued (`subscribe` clears the flag before it
        // takes this lock): the dictionaries are in use, so nothing is dropped
        if !scope.is_unloaded() {
            drop(state);
            let _ = done.send(());
            return;
        }
        state
            .entries
            .iter_mut()
            .filter(|(key, _)| key.cache_dir == dir)
            .map(|(_, entry)| {
                entry.unloaded = true;
                entry.built_from = 0;
                (entry.latest.take(), std::mem::take(&mut entry.parts))
            })
            .collect()
    };
    // Freed with nothing locked
    drop(held);
    trim_memory();
    let freed = before.saturating_sub(resident_kb());
    info!("steno engine unloaded, {} MB freed", freed / 1024);
    let _ = done.send(());
}

struct Hub {
    state: Mutex<State>,
    interest: Arc<Mutex<Interest>>,
    jobs: Sender<Job>,
}

fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(|| {
        let (jobs, queue) = mpsc::channel();
        std::thread::Builder::new()
            .name("steno-dictionaries".into())
            .spawn(move || worker(&queue))
            .expect("starting the steno dictionary thread");
        Hub {
            state: Mutex::new(State::default()),
            interest: Arc::new(Mutex::new(Interest::default())),
            jobs,
        }
    })
}

/// Receive the dictionary made of `roots`, and every later version of it.
///
/// `roots` are files and folders, highest priority first (see [`expand`]). The dictionary comes
/// now if it is loaded, otherwise as soon as it is, and again whenever any of its files change.
/// Layers with the same `roots` share one copy.
#[must_use]
pub fn subscribe(roots: Vec<PathBuf>, cache_dir: PathBuf, layout: Layout) -> Receiver<Arc<Chain>> {
    subscribe_trusting(roots, cache_dir, layout, Trust::default())
}

/// Like [`subscribe`], with the files `trust` names allowed to run inline shell commands.
#[must_use]
pub fn subscribe_trusting(
    roots: Vec<PathBuf>,
    cache_dir: PathBuf,
    layout: Layout,
    trust: Trust,
) -> Receiver<Arc<Chain>> {
    let hub = hub();
    let key = Key {
        roots,
        cache_dir,
        layout,
        trust,
    };
    let (sender, receiver) = mpsc::channel();
    // Asking for the dictionaries again is what loads them again
    scope(&key.cache_dir)
        .0
        .unloaded
        .store(false, Ordering::Release);
    {
        let mut interest = lock(&hub.interest);
        for root in &key.roots {
            if !interest.roots.contains(root) {
                interest.roots.push(root.clone());
            }
        }
        if !interest.cache_dirs.contains(&key.cache_dir) {
            interest.cache_dirs.push(key.cache_dir.clone());
        }
    }
    {
        let mut state = lock(&hub.state);
        let entry = state.entries.entry(key.clone()).or_default();
        entry.unloaded = false;
        if let Some(latest) = &entry.latest {
            let _ = sender.send(Arc::clone(latest));
        }
        entry.subscribers.push(sender);
        drop(state);
    }
    // Even a set that is loaded is checked, so a layer starting up never has stale entries
    let _ = hub.jobs.send(Job::Check(Box::new(key)));
    receiver
}

fn worker(queue: &Receiver<Job>) {
    lower_priority();
    while let Ok(job) = queue.recv() {
        match job {
            Job::Check(key) => refresh(&key),
            Job::Unload(dir, done) => drop_held(&dir, &done),
            Job::Retire(value) => drop(value),
            Job::Changed => {
                // Wait until the files have been quiet, still serving new subscribers
                loop {
                    match queue.recv_timeout(QUIET) {
                        Ok(Job::Check(key)) => refresh(&key),
                        Ok(Job::Unload(dir, done)) => drop_held(&dir, &done),
                        Ok(Job::Retire(value)) => drop(value),
                        Ok(Job::Changed) => {}
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                let keys: Vec<Key> = lock(&hub().state).entries.keys().cloned().collect();
                for key in keys {
                    refresh(&key);
                }
            }
        }
    }
}

fn lower_priority() {
    // SAFETY: plain system call. On Linux, `who` 0 with PRIO_PROCESS means the calling
    // thread, so only this thread is slowed down.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, WORKER_NICE);
    }
}

/// Work out `key`'s notation again, here on the worker, and send its dictionaries again with it
/// when it changed (the same dictionaries, shared: only the notation is new). `stamp` is the
/// notation file as it was seen before reading it.
fn learn_notation(key: &Key, stamp: Option<NotationStamp>) {
    let notation = Notation::load(key.layout.clone(), &key.roots, &key.cache_dir);
    let mut state = lock(&hub().state);
    let Some(entry) = state.entries.get_mut(key) else {
        return;
    };
    if entry.unloaded {
        return;
    }
    entry.notation = stamp;
    let Some(latest) = &entry.latest else {
        return;
    };
    if latest.notation() == Some(&notation) {
        return;
    }
    let dict = Arc::new(latest.with_notation(notation));
    let old = entry.latest.replace(Arc::clone(&dict));
    entry
        .subscribers
        .retain(|subscriber| subscriber.send(Arc::clone(&dict)).is_ok());
    drop(state);
    drop(old);
}

/// Where a layer's theory notation file is and what it looked like (its path, size and time
/// changed), so a change to it alone is noticed: the notation is worked out again and the
/// dictionaries sent again with it (see [`super::notation`]).
type NotationStamp = (PathBuf, u64, Option<std::time::SystemTime>);

fn notation_stamp(key: &Key) -> Option<NotationStamp> {
    let path =
        super::source::find_in_folders(&key.roots, &key.cache_dir, super::notation::FILE_NAME)?;
    let meta = std::fs::metadata(&path).ok()?;
    Some((path, meta.len(), meta.modified().ok()))
}

/// Read `key`'s files again if they changed, and send the result to everyone subscribed.
///
/// Only the files that changed are read and parsed: a `stat` per file says which (see
/// [`Parts`]), the others keep the parse they already have, and the new dictionary is those
/// parts layered again.
fn refresh(key: &Key) {
    let started = Instant::now();
    let files = expand(&key.roots, &key.cache_dir);
    let notation = notation_stamp(key);
    let hub = hub();
    let (mut parts, built_from, first_time, previous) = {
        let mut state = lock(&hub.state);
        if !state.entries.contains_key(key) {
            return;
        }
        watch_roots(&mut state, key, &hub.jobs, &hub.interest);
        let Some(entry) = state.entries.get_mut(key) else {
            return;
        };
        if entry.unloaded {
            return;
        }
        let first_time = entry.latest.is_none();
        if !first_time
            && entry.parts.is_current(&files)
            && entry.built_from == entry.parts.generation()
        {
            let changed = entry.notation != notation;
            drop(state);
            if changed {
                learn_notation(key, notation);
            }
            return;
        }
        let taken = (
            std::mem::take(&mut entry.parts),
            entry.built_from,
            first_time,
            entry.latest.clone(),
        );
        drop(state);
        taken
    };

    #[cfg(test)]
    slow_reload_for_tests(key);
    // Parsing a changed dictionary file takes a moment, so it happens with nothing locked
    let report = parts.refresh(&files, &key.cache_dir, &key.layout);
    let up_to_date = !first_time && built_from == parts.generation();
    let keep_old = !first_time && !report.problems.is_empty();
    if keep_old {
        warn!(
            "steno dictionaries not reloaded, keeping the ones in use: {}",
            report.problems.join("; ")
        );
    }
    // What a changed file says for itself is checked here, on the worker, never on a stroke's
    // path. The first load reports only files that do not parse
    let rules = super::validate::Rules {
        trust: key.trust.clone(),
        commands: None,
    };
    let findings: Vec<_> = if first_time || !report.problems.is_empty() {
        Vec::new()
    } else {
        report
            .new_files
            .iter()
            .flat_map(|file| super::validate::check_file(file, &key.layout, &rules))
            // Ignored inline commands are logged once per file below, not notified
            .filter(|finding| {
                !matches!(
                    finding.kind,
                    super::validate::Kind::UntrustedShell
                        | super::validate::Kind::ShellCommand
                        | super::validate::Kind::LegacyAlias
                        | super::validate::Kind::LegacyNoEffect
                )
            })
            .collect()
    };
    let ignored = parts.ignored_shells(&files, &key.trust);
    let candidate = Candidate::from_reload(&report.problems, &findings, keep_old);
    // The notation the new dictionaries are sent with: on the first load it is worked out
    // before they go, after that they go at once with the one they had (a new entry is in use
    // sooner) and the new one follows
    let had = previous
        .as_ref()
        .and_then(|chain| chain.notation().cloned());
    let relearn = !first_time && had.as_ref().is_some_and(Notation::spells_keys);
    let dict = (!up_to_date && !keep_old).then(|| {
        let chain = Chain::from_parts_keeping(
            &files,
            &parts,
            &key.cache_dir,
            &key.layout,
            &key.trust,
            previous.as_deref(),
        );
        let notation = had
            .clone()
            .unwrap_or_else(|| Notation::load(key.layout.clone(), &key.roots, &key.cache_dir));
        Arc::new(chain.with_notation(notation))
    });
    if let Some(dict) = &dict {
        info!(
            "steno dictionaries {}: {} entries from {} files in {:?}",
            if first_time { "loaded" } else { "reloaded" },
            dict.stored(),
            files.len(),
            started.elapsed()
        );
    }
    let generation = parts.generation();
    let mut state = lock(&hub.state);
    let Some(entry) = state.entries.get_mut(key) else {
        return;
    };
    // Unloaded while this was being read: what was read is dropped, not kept
    if entry.unloaded {
        return;
    }
    entry.parts = parts;
    // One line per file, again only when its count changes
    for (file, count) in &ignored {
        if entry.shells_logged.insert(file.clone(), *count) != Some(*count) {
            warn!(
                "steno dictionary {} is not trusted: {count} entries with inline shell commands are ignored (trusted: {})",
                file.display(),
                key.trust.describe()
            );
        }
    }
    entry
        .shells_logged
        .retain(|file, _| ignored.iter().any(|(f, _)| f == file));
    let notice = entry.notices.admit(candidate, Instant::now());
    let Some(dict) = dict else {
        let changed = !keep_old && entry.notation != notation;
        drop(state);
        if let Some(notice) = notice {
            deliver(&key.roots, &notice);
        }
        if changed {
            learn_notation(key, notation);
        }
        return;
    };
    let old = entry.latest.replace(Arc::clone(&dict));
    entry.built_from = generation;
    // A notation that came with the dictionaries as they were is learned again below
    let stale = !first_time && (relearn || entry.notation != notation);
    if !stale {
        entry.notation.clone_from(&notation);
    }
    entry
        .subscribers
        .retain(|subscriber| subscriber.send(Arc::clone(&dict)).is_ok());
    drop(state);
    drop(old);
    if let Some(notice) = notice {
        deliver(&key.roots, &notice);
    }
    if stale {
        learn_notation(key, notation);
    }
}

/// A reload as slow as the milliseconds written in a `.slow-reload` file in the first root say:
/// for tests of what typing does while one runs. Only this set's reload waits.
#[cfg(test)]
fn slow_reload_for_tests(key: &Key) {
    let wait = key
        .roots
        .first()
        .and_then(|root| std::fs::read_to_string(root.join(".slow-reload")).ok())
        .and_then(|text| text.trim().parse().ok());
    if let Some(ms) = wait {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Make sure the watcher covers every folder `key`'s files can appear in.
fn watch_roots(state: &mut State, key: &Key, jobs: &Sender<Job>, interest: &Arc<Mutex<Interest>>) {
    if state.watcher.is_none() {
        let jobs = jobs.clone();
        let interest = Arc::clone(interest);
        let made = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let interest = lock(&interest);
            if event.paths.iter().any(|path| interest.matches(path)) {
                let _ = jobs.send(Job::Changed);
            }
        });
        match made {
            Ok(watcher) => state.watcher = Some(watcher),
            Err(e) => {
                warn!("steno dictionaries won't follow file changes: {e}");
                return;
            }
        }
    }
    for root in &key.roots {
        // A folder is watched with everything under it. A file is watched through the folder it
        // is in, since editors save by replacing the file, which a watch on the file would lose.
        let (path, recursive) = if root.is_dir() {
            (root.clone(), true)
        } else if let Some(parent) = root.parent().filter(|parent| parent.is_dir()) {
            (parent.to_path_buf(), false)
        } else {
            continue;
        };
        if state.watched.contains(&(path.clone(), recursive)) {
            continue;
        }
        let mode = if recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        let Some(watcher) = state.watcher.as_mut() else {
            return;
        };
        match watcher.watch(&path, mode) {
            Ok(()) => {
                state.watched.insert((path, recursive));
            }
            Err(e) => warn!("steno dictionaries: can't watch {}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use std::fs;
    use std::time::Instant;

    fn folder(name: &str) -> TestDir {
        TestDir::new(&format!("keymux-live-{name}"))
    }

    fn next(updates: &Receiver<Arc<Chain>>) -> Arc<Chain> {
        updates
            .recv_timeout(Duration::from_secs(10))
            .expect("a dictionary within 10 seconds")
    }

    fn says(dict: &Chain, text: &str) -> bool {
        !dict.as_dictionary().strokes_for(text).is_empty()
    }

    /// Keep receiving until a dictionary that satisfies `done` arrives.
    fn until(updates: &Receiver<Arc<Chain>>, done: impl Fn(&Chain) -> bool) -> Arc<Chain> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let dict = next(updates);
            if done(&dict) {
                return dict;
            }
            assert!(
                Instant::now() < end,
                "never got the dictionary we waited for"
            );
        }
    }

    #[test]
    fn a_layer_gets_its_dictionary_and_then_every_change_to_the_files() {
        let dir = folder("changes");
        fs::write(dir.join("a.json"), r#"{"KAT": "cat"}"#).unwrap();
        let updates = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        assert!(says(&until(&updates, |d| says(d, "cat")), "cat"));

        // Edited in place
        fs::write(dir.join("a.json"), r#"{"KAT": "dog"}"#).unwrap();
        let dict = until(&updates, |d| says(d, "dog"));
        assert!(!says(&dict, "cat"));

        // A new file, in a folder that didn't exist, is picked up too
        fs::create_dir_all(dir.join("more/deeper")).unwrap();
        fs::write(dir.join("more/deeper/b.json"), r#"{"TKOG": "hound"}"#).unwrap();
        until(&updates, |d| says(d, "hound"));

        // A file switched off by renaming it goes away, and comes back when renamed back
        fs::rename(dir.join("more"), dir.join("disabled_more")).unwrap();
        until(&updates, |d| !says(d, "hound"));
        fs::rename(dir.join("disabled_more"), dir.join("more")).unwrap();
        until(&updates, |d| says(d, "hound"));
    }

    #[test]
    fn a_change_to_the_notation_file_alone_sends_the_dictionaries_again() {
        let dir = folder("notation");
        fs::write(dir.join("a.json"), r#"{"KAT": "cat"}"#).unwrap();
        let file = dir.join(super::super::notation::FILE_NAME);
        fs::write(&file, r#"{"left": {"TPH": "N"}}"#).unwrap();
        let updates = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        let first = until(&updates, |d| says(d, "cat"));
        let stroke = Layout::plover().parse_stroke("TP").unwrap();
        let written = |d: &Chain| d.notation().unwrap().render_stroke(stroke);
        assert_eq!(
            written(&first),
            "TP",
            "the notation came with the dictionaries"
        );
        // Its own size changes, so the stamp does whatever the clock's resolution
        fs::write(&file, r#"{"left": {"TPH": "N", "TP": "F"}}"#).unwrap();
        let again = next(&updates);
        assert!(
            Arc::ptr_eq(&first.dictionary(), &again.dictionary()),
            "the same dictionaries, not rebuilt"
        );
        assert_eq!(written(&again), "F", "with the notation as it is now");
    }

    #[test]
    fn layers_with_the_same_files_share_one_dictionary() {
        let dir = folder("shared");
        fs::write(dir.join("a.json"), r#"{"KAT": "cat"}"#).unwrap();
        let first = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        let second = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        let one = until(&first, |d| says(d, "cat"));
        let two = until(&second, |d| says(d, "cat"));
        assert!(Arc::ptr_eq(&one, &two), "one copy in memory, not one each");
    }

    #[test]
    fn a_file_saved_half_finished_leaves_the_working_dictionary_in_place() {
        let dir = folder("broken");
        fs::write(dir.join("a.json"), r#"{"KAT": "cat"}"#).unwrap();
        let updates = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        until(&updates, |d| says(d, "cat"));

        fs::write(dir.join("a.json"), r#"{"KAT": "ca"#).unwrap();
        assert!(
            updates.recv_timeout(Duration::from_secs(2)).is_err(),
            "a broken file must not replace a good dictionary"
        );
        fs::write(dir.join("a.json"), r#"{"KAT": "kitten"}"#).unwrap();
        until(&updates, |d| says(d, "kitten"));
    }

    #[test]
    fn writing_the_cache_does_not_trigger_a_reload() {
        let dir = folder("cache");
        fs::write(dir.join("a.json"), r#"{"KAT": "cat"}"#).unwrap();
        let updates = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        until(&updates, |d| says(d, "cat"));
        // The first load wrote a cache file inside the watched folder. Nothing more comes.
        assert!(updates.recv_timeout(Duration::from_secs(2)).is_err());
    }

    /// How many threads this module runs, and the CPU time in clock ticks they have used so far.
    fn our_threads() -> (usize, u64) {
        let (mut threads, mut ticks) = (0, 0);
        for task in fs::read_dir("/proc/self/task").unwrap().flatten() {
            let Ok(stat) = fs::read_to_string(task.path().join("stat")) else {
                continue;
            };
            // "pid (name) state ..." with the name possibly holding spaces and parentheses
            let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else {
                continue;
            };
            let name = &stat[open + 1..close];
            if name.starts_with("steno-dic") || name.starts_with("notify-rs") {
                threads += 1;
                let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
                // utime and stime are the 14th and 15th fields, which start here at the 3rd
                ticks += fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
            }
        }
        (threads, ticks)
    }

    #[test]
    #[ignore = "counts CPU on threads other tests share; run alone: cargo test uses_no_cpu -- --ignored"]
    fn watching_an_idle_dictionary_folder_uses_no_cpu() {
        let dir = folder("idle");
        fs::write(dir.join("a.json"), r#"{"KAT": "cat"}"#).unwrap();
        let updates = subscribe(vec![dir.to_path_buf()], dir.join("cache"), Layout::plover());
        until(&updates, |d| says(d, "cat"));
        // Let the load and the cache write finish, then count what five idle seconds cost
        std::thread::sleep(Duration::from_secs(1));
        let (threads, before) = our_threads();
        assert_eq!(
            threads, 2,
            "the worker and the inotify thread are both running"
        );
        std::thread::sleep(Duration::from_secs(5));
        let used = our_threads().1 - before;
        assert_eq!(
            used, 0,
            "{used} ticks (1/100 s each) of CPU while nothing changed"
        );
    }

    #[test]
    fn what_is_in_a_root_matters_and_the_cache_does_not() {
        let interest = Interest {
            roots: vec![PathBuf::from("/steno")],
            cache_dirs: vec![PathBuf::from("/steno/cache")],
        };
        assert!(interest.matches(Path::new("/steno/a.json")));
        assert!(interest.matches(Path::new("/steno/lapwing/b.json")));
        assert!(!interest.matches(Path::new("/steno/cache/x.bin")));
        assert!(!interest.matches(Path::new("/elsewhere/a.json")));
    }
}
