//! The steno tape: one line per stroke, showing what each stroke typed. This is
//! how a learner sees what a stroke was, and which strokes matched nothing.
//!
//! Strokes are written in the layer's notation: the layout's, or the theory's own once its
//! dictionaries have loaded with a notation file (see [`super::notation`]).
//!
//! Each tape file has a thread of its own that does the writing, so a stroke never waits on
//! the disk: the typing path hands the line over and carries on.

use super::dict::Dictionary;
use super::erasure::{self, Ink, Screen};
use super::layout::{render_stroke, Layout};
use super::notation::Notation;
use super::translate::{OutputOp, StenoOutput};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;

/// Where the tape lives for a user, under their home directory.
#[must_use]
pub fn default_path(home: &Path) -> PathBuf {
    home.join(".local/state/keymux/steno-tape.txt")
}

/// One tape line's description of what a stroke did.
///
/// A stroke that matched nothing is typed as its keys, and marked `?` first: `? "KAT"`. What
/// follows the `?` is what it typed, so a reader of the tape (the overlay, `keymux steno tape`)
/// can tell which characters a later undo took back (see [`super::erasure`]).
#[must_use]
pub fn describe(output: Option<&StenoOutput>, unmatched: bool) -> String {
    if unmatched {
        let typed = describe(output, false);
        return if typed.is_empty() {
            "?".to_string()
        } else {
            format!("? {typed}")
        };
    }
    match output {
        Some(StenoOutput::Type(text)) => format!("{text:?}"),
        Some(StenoOutput::Retype { backspaces, text }) => {
            format!("-{backspaces} {text:?}")
        }
        Some(StenoOutput::Ops(ops)) => ops
            .iter()
            .map(|op| match op {
                OutputOp::Backspaces(count) => format!("-{count}"),
                OutputOp::Text(text) => format!("{text:?}"),
                // The keys pressed, not the modifiers held while they are
                OutputOp::Keys(events) => events
                    .iter()
                    .filter(|(key, down)| *down && !key.is_modifier())
                    .map(|(key, _)| format!("{key:?}"))
                    .collect::<Vec<_>>()
                    .join(" "),
                // Native names; a shell command's line is not for the tape file: it may hold a secret
                OutputOp::Command(command) => super::meta::display_command(command),
            })
            .collect::<Vec<_>>()
            .join(" "),
        None => String::new(),
    }
}

/// A line's description, marked with the plugin and reading that typed it, if a plugin did.
///
/// The mark (`plugin:NAME "text"`) goes after the description, so a theory can count how often
/// its fallback was what typed a word, and what it read.
#[must_use]
pub fn mark_plugin(description: &str, plugin: Option<(&str, &str)>) -> String {
    match plugin {
        Some((name, text)) => format!("{description}  plugin:{name} {text:?}"),
        None => description.to_owned(),
    }
}

/// One tape line. A stroke that was repeated shows how many times, as `x3`, after the stroke.
fn format_line(clock: &str, shown: &str, description: &str, count: u32) -> String {
    let times = if count > 1 {
        format!("x{count} ")
    } else {
        String::new()
    };
    format!("{clock}  {shown:<12} {times}{description}\n")
}

/// The tape file. A stroke repeated by holding its keys goes on the line it started, as a count,
/// instead of a new line for each repeat.
#[derive(Debug)]
pub struct Tape {
    path: PathBuf,
    writer: Sender<Entry>,
    /// What strokes are written in: the layer's own layout, extra keys (a join key) included
    layout: Option<Layout>,
    /// The theory's notation, when it ships one: strokes are written in it (`NAEM`), ahead of
    /// `layout`
    notation: Option<Notation>,
}

/// One thing to put on the tape, done in the order asked.
enum Entry {
    Stroke {
        stroke: u32,
        shown: String,
        description: String,
        secs: u64,
    },
    Repeat {
        stroke: u32,
        shown: String,
        description: String,
        secs: u64,
    },
    Note {
        kind: String,
        description: String,
        secs: u64,
    },
    /// Answered once everything before it is on disk
    Flush(Sender<()>),
}

impl Tape {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        let writer = writer_for(&path);
        Self {
            path,
            writer,
            layout: None,
            notation: None,
        }
    }

    /// A tape that writes strokes in `layout`, so a key it adds (a theory's join key, say) is
    /// on the line too: `+-G`, and a stroke of the join key alone as `+`.
    #[must_use]
    pub fn with_layout(path: PathBuf, layout: Layout) -> Self {
        Self {
            layout: Some(layout),
            ..Self::new(path)
        }
    }

    /// Write strokes in `notation` from now on (see [`super::notation`]); the lines already
    /// written stay as they are.
    pub fn set_notation(&mut self, notation: Notation) {
        self.notation = Some(notation);
    }

    /// `stroke` written as an outline of its own: its known split in the notation, if any.
    fn shown(&self, stroke: u32) -> String {
        if let Some(notation) = &self.notation {
            return notation.render_stroke(stroke);
        }
        self.plain(stroke)
    }

    /// `stroke` written with the split the engine decided for it (see
    /// `StenoEngine::display_splits`); `None` is no split, as the overlay draws it.
    fn shown_split(&self, stroke: u32, split: Option<&[u32]>) -> String {
        self.notation.as_ref().map_or_else(
            || self.plain(stroke),
            |notation| {
                notation
                    .render_stroke_pieces_split(stroke, split)
                    .into_iter()
                    .map(|piece| piece.text)
                    .collect()
            },
        )
    }

    /// `stroke` in the layout's notation.
    fn plain(&self, stroke: u32) -> String {
        self.layout.as_ref().map_or_else(
            || render_stroke(stroke),
            |layout| layout.render_stroke(stroke),
        )
    }

    /// Add a line for `stroke`. Failures are logged, never fatal: a broken tape shouldn't stop
    /// typing.
    pub fn stroke(&mut self, stroke: u32, description: &str) {
        self.send(Entry::Stroke {
            stroke,
            shown: self.shown(stroke),
            description: description.to_owned(),
            secs: now_secs(),
        });
    }

    /// `stroke` was typed again by holding it. It counts on the line of the stroke before it, if
    /// that is still the last thing on the tape.
    pub fn repeat(&mut self, stroke: u32, description: &str) {
        self.send(Entry::Repeat {
            stroke,
            shown: self.shown(stroke),
            description: description.to_owned(),
            secs: now_secs(),
        });
    }

    /// [`Self::stroke`] or, `repeated`, [`Self::repeat`], the stroke written with its hands
    /// split as `split` says (the engine's one decision, see `StenoEngine::display_splits`: the
    /// outline's own entry in the notation file, or a plugin's report; see
    /// [`super::notation::Split`]). `None` is no split, written as the overlay's tape draws it,
    /// so the file and the overlay read alike.
    pub fn stroke_with(
        &mut self,
        stroke: u32,
        description: &str,
        repeated: bool,
        split: Option<&[u32]>,
    ) {
        self.stroke_as(stroke, description, repeated, split, false);
    }

    /// [`Self::stroke_with`], and with `keys` the stroke written in the layout's own keys, the
    /// theory's notation left out (an outline mode that writes keys).
    pub fn stroke_as(
        &mut self,
        stroke: u32,
        description: &str,
        repeated: bool,
        split: Option<&[u32]>,
        keys: bool,
    ) {
        let shown = if keys {
            self.plain(stroke)
        } else {
            self.shown_split(stroke, split)
        };
        let description = description.to_owned();
        let secs = now_secs();
        self.send(if repeated {
            Entry::Repeat {
                stroke,
                shown,
                description,
                secs,
            }
        } else {
            Entry::Stroke {
                stroke,
                shown,
                description,
                secs,
            }
        });
    }

    /// Add a line that isn't a stroke, in order with the strokes: `kind` takes the stroke's place.
    pub fn note(&mut self, kind: &str, description: &str) {
        self.send(Entry::Note {
            kind: kind.to_owned(),
            description: description.to_owned(),
            secs: now_secs(),
        });
    }

    /// Wait until everything asked for so far is on disk.
    pub fn flush(&self) {
        let (done, written) = mpsc::channel();
        if self.writer.send(Entry::Flush(done)).is_ok() {
            let _ = written.recv();
        }
    }

    fn send(&self, entry: Entry) {
        if self.writer.send(entry).is_err() {
            warn!("steno tape {}: nothing is writing it", self.path.display());
        }
    }
}

/// Add a line that isn't a stroke, such as a word typed by hand: `kind` takes the stroke's place.
pub fn append_note(path: &Path, kind: &str, description: &str) {
    let entry = Entry::Note {
        kind: kind.to_owned(),
        description: description.to_owned(),
        secs: now_secs(),
    };
    if writer_for(path).send(entry).is_err() {
        warn!("steno tape {}: nothing is writing it", path.display());
    }
}

/// The writer of a tape file, started the first time the file is asked for. One per file, so
/// every line to it goes through one place and a repeat always knows what the last line was.
fn writer_for(path: &Path) -> Sender<Entry> {
    static WRITERS: OnceLock<Mutex<HashMap<PathBuf, Sender<Entry>>>> = OnceLock::new();
    let mut writers = WRITERS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    writers
        .entry(path.to_path_buf())
        .or_insert_with(|| {
            let (sender, entries) = mpsc::channel();
            let mut writer = Writer {
                path: path.to_path_buf(),
                end: 0,
                last: None,
            };
            let spawned = std::thread::Builder::new()
                .name("steno-tape".into())
                .spawn(move || {
                    for entry in entries {
                        writer.write(entry);
                    }
                });
            if let Err(e) = spawned {
                warn!("steno tape {}: no thread to write it: {e}", path.display());
            }
            sender
        })
        .clone()
}

struct Writer {
    path: PathBuf,
    /// Where the file ended after the last line this writer put there
    end: u64,
    last: Option<Written>,
}

/// The last stroke line written, so a repeat can rewrite it.
struct Written {
    stroke: u32,
    shown: String,
    /// Where the line starts in the file
    start: u64,
    clock: String,
    description: String,
    count: u32,
}

impl Writer {
    fn write(&mut self, entry: Entry) {
        let result = match entry {
            Entry::Stroke {
                stroke,
                shown,
                description,
                secs,
            } => self.stroke(stroke, shown, description, clock(secs)),
            Entry::Repeat {
                stroke,
                shown,
                description,
                secs,
            } => self.repeat(stroke, shown, description, secs),
            Entry::Note {
                kind,
                description,
                secs,
            } => {
                self.last = None;
                self.append(&format!("{}  {:<12} {}\n", clock(secs), kind, description))
                    .map(|_| ())
            }
            Entry::Flush(done) => {
                let _ = done.send(());
                Ok(())
            }
        };
        if let Err(e) = result {
            self.last = None;
            warn!("steno tape {}: {e}", self.path.display());
        }
    }

    fn stroke(
        &mut self,
        stroke: u32,
        shown: String,
        description: String,
        clock: String,
    ) -> std::io::Result<()> {
        let line = format_line(&clock, &shown, &description, 1);
        let start = self.append(&line)?;
        self.last = Some(Written {
            stroke,
            shown,
            start,
            clock,
            description,
            count: 1,
        });
        Ok(())
    }

    fn repeat(
        &mut self,
        stroke: u32,
        shown: String,
        description: String,
        secs: u64,
    ) -> std::io::Result<()> {
        if let Some(last) = self.last.as_ref().filter(|last| last.stroke == stroke) {
            let line = format_line(&last.clock, &last.shown, &last.description, last.count + 1);
            if self.rewrite_tail(last.start, &line)? {
                if let Some(last) = &mut self.last {
                    last.count += 1;
                }
                return Ok(());
            }
            // Something else wrote after it: this repeat starts a line of its own
        }
        self.stroke(stroke, shown, description, clock(secs))
    }

    /// Append `line`, and say where it starts. The file is opened each time, so a tape that
    /// was deleted or edited meanwhile is simply carried on from where it is now.
    fn append(&mut self, line: &str) -> std::io::Result<u64> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let start = file.metadata()?.len();
        file.write_all(line.as_bytes())?;
        self.end = start + line.len() as u64;
        Ok(start)
    }

    /// Replace the end of the file, from `start`, with `line`, unless something else wrote to
    /// the file since this writer last did.
    fn rewrite_tail(&mut self, start: u64, line: &str) -> std::io::Result<bool> {
        let mut file = OpenOptions::new().append(true).open(&self.path)?;
        if file.metadata()?.len() != self.end {
            return Ok(false);
        }
        file.set_len(start)?;
        // Opened for appending, so this lands at the new end: `start`
        file.write_all(line.as_bytes())?;
        self.end = start + line.len() as u64;
        Ok(true)
    }
}

/// Put a word typed by hand on the tape, with the outline that would have typed it.
///
/// Looking that up in `dict` takes a moment, so one thread does it for every word, in order,
/// and the key that finished the word never waits.
pub fn note_typed(path: &Path, dict: Option<Arc<Dictionary>>, word: String) {
    type Note = (PathBuf, Option<Arc<Dictionary>>, String);
    static NOTES: OnceLock<Sender<Note>> = OnceLock::new();
    let notes = NOTES.get_or_init(|| {
        let (sender, notes) = mpsc::channel::<Note>();
        let spawned = std::thread::Builder::new()
            .name("steno-tape-notes".into())
            .spawn(move || {
                for (path, dict, word) in notes {
                    let line = dict
                        .map_or_else(|| format!("{word:?}"), |dict| describe_typed(&dict, &word));
                    append_note(&path, "typed", &line);
                }
            });
        if let Err(e) = spawned {
            warn!("steno tape: no thread to note typed words: {e}");
        }
        sender
    });
    if notes.send((path.to_path_buf(), dict, word)).is_err() {
        warn!(
            "steno tape {}: nothing is noting typed words",
            path.display()
        );
    }
}

/// The longest outline worth suggesting for a word typed by hand.
const MAX_SUGGESTED_STROKES: usize = 3;

/// What to write on the tape for a word typed by hand.
///
/// The word, and the strokes that would have typed it if the dictionary has them. Looking through
/// a big dictionary takes a moment, so callers do this off the typing path.
#[must_use]
pub fn describe_typed(dict: &Dictionary, word: &str) -> String {
    let shown = format!("{word:?}");
    let bare = word.trim();
    if !bare.chars().any(char::is_alphanumeric) {
        return shown;
    }
    match super::shortest::shortest_outline(dict, bare) {
        Some(outline) if outline.len() <= MAX_SUGGESTED_STROKES => {
            let strokes: Vec<String> = outline
                .iter()
                .map(|&stroke| render_stroke(stroke))
                .collect();
            format!("{shown}  >{}", strokes.join("/"))
        }
        _ => shown,
    }
}

/// The kind a note line has in place of a stroke when it is a word typed by hand.
const TYPED_NOTE: &str = "typed";

/// Tape lines as `keymux steno tape` prints them.
///
/// With `color`, each `-N` count and every character a later line took back (an undo, a correction, a plugin's reading of a run, a late
/// reading) dimmed, so what is in full colour is what is on screen. Without, the lines as they
/// are. The lines are replayed in order (see [`super::erasure`]), so give a few lines before the
/// ones to show for a backspace near the top to land on.
#[must_use]
pub fn paint(lines: &[&str], color: bool) -> Vec<String> {
    if !color {
        return lines.iter().map(|line| (*line).to_owned()).collect();
    }
    let read: Vec<Option<Read<'_>>> = lines.iter().map(|line| Read::of(line)).collect();
    let mut screen = Screen::default();
    for (id, line) in read.iter().enumerate() {
        let Some(line) = line else { continue };
        if line.shown == TYPED_NOTE || (line.unmatched && line.pieces.is_empty()) {
            // Typed by hand, or a miss from before the tape said what it typed: the tape can't
            // say what is on screen past this
            screen.seal();
            continue;
        }
        screen.line(id as u64);
        for _ in 0..line.times {
            screen.apply(&line.pieces);
        }
    }
    lines
        .iter()
        .zip(&read)
        .enumerate()
        .map(|(id, (raw, line))| {
            line.as_ref().map_or_else(
                || (*raw).to_owned(),
                |line| line.paint(raw, screen.alive(id as u64)),
            )
        })
        .collect()
}

/// A tape line taken apart: `CLOCK  SHOWN  [xN ][~ ][? ]DESCRIPTION[  MARK]`.
struct Read<'a> {
    /// Up to where the description starts: the clock and the stroke, or a note's kind
    head: &'a str,
    shown: &'a str,
    /// The `xN `, `~ ` and `? ` before the description
    marks: &'a str,
    times: usize,
    unmatched: bool,
    pieces: Vec<erasure::Piece>,
    /// A plugin's mark or a suggestion after the description
    tail: &'a str,
}

impl<'a> Read<'a> {
    fn of(line: &'a str) -> Option<Self> {
        let after_clock = line.find("  ")?;
        let rest = &line[after_clock..];
        let shown_start = after_clock + (rest.len() - rest.trim_start().len());
        let shown_len = line[shown_start..]
            .find(' ')
            .unwrap_or(line.len() - shown_start);
        let shown = &line[shown_start..shown_start + shown_len];
        let after_shown = shown_start + shown_len;
        let description_start = line[after_shown..]
            .find(|c: char| c != ' ')
            .map_or(line.len(), |i| after_shown + i);
        let head = &line[..description_start];
        let marks_start = &line[description_start..];
        let mut body = marks_start;
        let mut times = 1;
        let mut unmatched = false;
        loop {
            let (word, after) = body.split_once(' ').unwrap_or((body, ""));
            if let Some(count) = word
                .strip_prefix('x')
                .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            {
                times = count.parse().unwrap_or(1);
            } else if word == "?" {
                unmatched = true;
            } else if word != "~" {
                break;
            }
            body = after;
        }
        let marks = &marks_start[..marks_start.len() - body.len()];
        let (pieces, tail) = erasure::split(body);
        Some(Self {
            head,
            shown,
            marks,
            times,
            unmatched,
            pieces,
            tail,
        })
    }

    /// The line again, with the counts and what `alive` says was taken back dimmed.
    fn paint(&self, raw: &str, alive: &[bool]) -> String {
        let dim = |text: &str| console::style(text).dim().force_styling(true).to_string();
        let runs = erasure::runs(&self.pieces, alive, true);
        let plain: String = runs.iter().map(|(text, _)| text.as_str()).collect();
        // Only a line read back exactly is painted; anything else is shown as it is
        if format!("{}{}{plain}{}", self.head, self.marks, self.tail) != raw {
            return raw.to_owned();
        }
        let typed = erasure::typed_len(&self.pieces);
        let undone =
            typed > 0 && alive.len() >= typed && alive.iter().rev().take(typed).all(|alive| !alive);
        let mut out = self.head.to_owned();
        if self.unmatched && undone {
            out.push_str(&dim(self.marks));
        } else {
            out.push_str(self.marks);
        }
        for (text, ink) in runs {
            match ink {
                Ink::Normal => out.push_str(&text),
                Ink::Gone => out.push_str(&dim(&text)),
                Ink::Hint | Ink::Resolved => out.push_str(&text),
            }
        }
        out.push_str(self.tail);
        out
    }
}

/// Seconds since the epoch, taken when a line is asked for rather than when it is written.
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Time of day in UTC as `HH:MM:SS`.
fn clock(secs: u64) -> String {
    let day = secs % 86_400;
    format!("{:02}:{:02}:{:02}", day / 3600, (day % 3600) / 60, day % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steno::layout::Layout;

    #[test]
    #[allow(clippy::literal_string_with_formatting_args)] // commands, not formats
    fn commands_are_written_with_their_native_names() {
        let tape = |command: &str| {
            describe(
                Some(&StenoOutput::Ops(vec![OutputOp::Command(command.into())])),
                false,
            )
        };
        for (command, shown) in [
            ("toggle", "{:engine:toggle}"),
            ("SUSPEND", "{:engine:suspend}"),
            ("lookup", "{:lookup}"),
            ("run:password", "{:run:password}"),
            ("engine_control:engine:unload", "{:engine:unload}"),
            ("overlay_control:tape:clear", "{:tape:clear}"),
            ("overlay_control:lookup:toggle", "{:lookup:toggle}"),
            ("outline_control:outline:last", "{:outline:last}"),
            ("outline_control:outline:next", "{:outline:next}"),
            ("outline_control:outline:explain", "{:outline:explain}"),
            ("focus", "{:command:focus}"),
        ] {
            assert_eq!(tape(command), shown, "{command}");
        }
        // A shell command's line may hold a secret
        assert_eq!(tape("shell:echo secret"), "{:shell}");
        assert_eq!(tape("SHELL:x"), "{:shell}");
    }

    #[test]
    fn describes_each_kind_of_output() {
        assert_eq!(
            describe(Some(&StenoOutput::Type(" cat".into())), false),
            "\" cat\""
        );
        assert_eq!(
            describe(
                Some(&StenoOutput::Retype {
                    backspaces: 2,
                    text: "ies".into(),
                }),
                false
            ),
            "-2 \"ies\""
        );
        assert_eq!(describe(None, true), "?");
        // A miss says what it typed after its mark, so an undo of it can be followed
        assert_eq!(
            describe(Some(&StenoOutput::Type(" KAT".into())), true),
            "? \" KAT\""
        );
        assert_eq!(describe(None, false), "");
    }

    #[test]
    fn describes_key_presses_by_key_name() {
        use crate::keycode::KeyCode;
        let events = vec![
            (KeyCode::KC_LSFT, true),
            (KeyCode::KC_LEFT, true),
            (KeyCode::KC_LEFT, false),
            (KeyCode::KC_LSFT, false),
            (KeyCode::KC_ENT, true),
            (KeyCode::KC_ENT, false),
        ];
        // The key name, not the modifier, is what the tape shows
        assert_eq!(
            describe(Some(&StenoOutput::Ops(vec![OutputOp::Keys(events)])), false),
            "KC_LEFT KC_ENT"
        );
    }

    #[test]
    fn describes_a_newline_as_its_escaped_text() {
        // Debug formatting keeps a newline visible on one tape line
        assert_eq!(
            describe(Some(&StenoOutput::Type("\n".into())), false),
            "\"\\n\""
        );
    }

    #[test]
    fn a_word_typed_by_hand_shows_the_stroke_that_would_have_typed_it() {
        let mut dict = crate::steno::dict::Dictionary::default();
        dict.merge_json(r#"{"KAT": "cat"}"#, &Layout::plover())
            .unwrap();
        assert_eq!(describe_typed(&dict, "cat "), "\"cat \"  >KAT");
        // No dictionary entry, and too long to fingerspell: nothing to suggest
        assert_eq!(describe_typed(&dict, "elephant"), "\"elephant\"");
        // Punctuation alone has nothing to look up
        assert_eq!(describe_typed(&dict, ". "), "\". \"");
    }

    #[test]
    fn append_writes_one_line_per_stroke() {
        let dir = crate::test_dir::TestDir::new("keymux-tape-test");
        let path = dir.join("tape.txt");
        let kat = crate::steno::layout::parse_stroke("KAT").unwrap();
        let mut tape = Tape::new(path.clone());
        tape.stroke(kat, "\" cat\"");
        tape.stroke(kat, "?");
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        let first = text.lines().next().unwrap();
        assert!(first.contains("KAT"));
        assert!(first.ends_with("\" cat\""));
    }

    #[test]
    fn a_stroke_is_written_with_the_layouts_extra_keys_a_join_key_alone_too() {
        let dir = crate::test_dir::TestDir::new("keymux-tape-extra");
        let path = dir.join("tape.txt");
        let layout = Layout::plover_with_joins(&['+'], &['+']).unwrap();
        let joined = layout.parse_stroke("+-G").unwrap();
        let alone = layout.parse_stroke("+").unwrap();
        let mut tape = Tape::with_layout(path.clone(), layout.clone());
        tape.stroke(layout.parse_stroke("KAT").unwrap(), "\" cat\"");
        tape.stroke(joined, "\"ing\"");
        tape.repeat(joined, "\"ing\"");
        tape.stroke(alone, "");
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[1].split_whitespace().nth(1), Some("+-G"), "{text}");
        assert!(lines[1].ends_with("x2 \"ing\""), "{text}");
        assert_eq!(lines[2].split_whitespace().nth(1), Some("+"), "{text}");
        // A note goes through the same writer, after the strokes before it
        tape.note("late", "\"x\"");
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.lines().nth(3).unwrap().contains("late"), "{text}");
    }

    #[test]
    fn a_stroke_is_written_in_the_theorys_notation_once_it_has_one() {
        let dir = crate::test_dir::TestDir::new("keymux-tape-notation");
        let path = dir.join("tape.txt");
        let layout = Layout::plover();
        let enemy = layout.parse_stroke("TPHAEPL").unwrap();
        let mut tape = Tape::with_layout(path.clone(), layout.clone());
        tape.stroke(enemy, "\" enemy\"");
        let notation =
            Notation::from_json(layout, r#"{"left": {"TPH": "N"}, "right": {"PL": "M"}}"#).unwrap();
        tape.set_notation(notation);
        tape.stroke(enemy, "\" enemy\"");
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let shown: Vec<&str> = text
            .lines()
            .filter_map(|line| line.split_whitespace().nth(1))
            .collect();
        assert_eq!(shown, ["TPHAEPL", "NAEM"], "{text}");
    }

    #[test]
    fn a_plugins_reading_is_marked_with_its_name_and_text() {
        assert_eq!(
            mark_plugin("\" lookup\"", Some(("05-solver", "lookup"))),
            "\" lookup\"  plugin:05-solver \"lookup\""
        );
        assert_eq!(mark_plugin("\" cat\"", None), "\" cat\"");
    }

    #[test]
    fn repeats_count_on_the_line_of_the_stroke_instead_of_adding_lines() {
        let dir = crate::test_dir::TestDir::new("keymux-tape-repeat");
        let path = dir.join("tape.txt");
        let kat = crate::steno::layout::parse_stroke("KAT").unwrap();
        let the = crate::steno::layout::parse_stroke("-T").unwrap();
        let mut tape = Tape::new(path.clone());
        tape.stroke(the, "\" the\"");
        tape.stroke(kat, "\" cat\"");
        for _ in 0..4 {
            tape.repeat(kat, "\" cat\"");
        }
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[1].contains("KAT") && lines[1].ends_with("x5 \" cat\""),
            "{text}"
        );
        // A line written by someone else after it is left alone, and the repeat starts a new line
        append_note(&path, "typed", "\"hi\"");
        tape.repeat(kat, "\" cat\"");
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 4, "{text}");
        assert!(text.lines().nth(1).unwrap().ends_with("x5 \" cat\""));
    }

    #[test]
    fn a_line_appended_by_hand_behind_the_writers_back_is_left_alone() {
        let dir = crate::test_dir::TestDir::new("keymux-tape-hand");
        let path = dir.join("tape.txt");
        let kat = crate::steno::layout::parse_stroke("KAT").unwrap();
        let mut tape = Tape::new(path.clone());
        tape.stroke(kat, "\" cat\"");
        tape.flush();
        // Not through the writer at all: the user, or another process
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"by hand\n").unwrap();
        drop(file);
        tape.repeat(kat, "\" cat\"");
        tape.flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[1], "by hand");
        assert!(
            lines[2].ends_with("\" cat\"") && !lines[2].contains("x2"),
            "{text}"
        );
    }

    /// `paint`ed lines with what is dimmed in `[...]`.
    fn painted(lines: &[&str]) -> Vec<String> {
        paint(lines, true)
            .into_iter()
            .map(|line| line.replace("\u{1b}[2m", "[").replace("\u{1b}[0m", "]"))
            .collect()
    }

    #[test]
    fn the_printed_tape_dims_what_later_lines_took_back_and_the_counts() {
        let lines = [
            r#"10:00:00  -T           " the""#,
            r#"10:00:01  KAT          " cat""#,
            r#"10:00:02  *            -4 """#,
            r#"10:00:03  STEU         " city""#,
            r#"10:00:04  -Z           -1 "ies"  plugin:05-solver "cities""#,
            r#"10:00:05  KAT          ? " KAT""#,
            r#"10:00:06  late         -4 " cat"  plugin:05-solver "cat""#,
        ];
        assert_eq!(
            painted(&lines),
            [
                r#"10:00:00  -T           " the""#,
                r#"10:00:01  KAT          "[ cat]""#,
                r#"10:00:02  *            [-4] """#,
                r#"10:00:03  STEU         " cit[y]""#,
                r#"10:00:04  -Z           [-1] "ies"  plugin:05-solver "cities""#,
                // A miss replaced whole by a late reading: its `?` is dim too
                r#"10:00:05  KAT          [? ]"[ KAT]""#,
                r#"10:00:06  late         [-4] " cat"  plugin:05-solver "cat""#,
            ]
        );
        // Without colour, or with it stripped, the lines are exactly the file's
        assert_eq!(paint(&lines, false), lines);
        let stripped: Vec<String> = paint(&lines, true)
            .iter()
            .map(|line| console::strip_ansi_codes(line).into_owned())
            .collect();
        assert_eq!(stripped, lines);
    }

    #[test]
    fn the_printed_tape_follows_a_run_back_over_several_lines_and_stops_at_typing() {
        let lines = [
            r#"10:00:00  -T           " the""#,
            r#"10:00:01  typed        " by""#,
            r#"10:00:02  APBT         " ant""#,
            r#"10:00:03  TAOE         x2 " tee""#,
            r#"10:00:04  +            -12 " antietam""#,
            r#"10:00:05  *            -20 """#,
        ];
        assert_eq!(
            painted(&lines),
            [
                r#"10:00:00  -T           " the""#,
                r#"10:00:01  typed        " by""#,
                r#"10:00:02  APBT         "[ ant]""#,
                // Held, it typed " tee" twice; drawn as the last time
                r#"10:00:03  TAOE         x2 "[ tee]""#,
                r#"10:00:04  +            [-12] "[ antietam]""#,
                // Past the word typed by hand, nothing is put down to the tape
                r#"10:00:05  *            [-20] """#,
            ]
        );
        // A miss from before the tape said what it typed is a wall as well
        let old = [
            r#"10:00:00  -T           " the""#,
            "10:00:01  KAT          ?",
            r#"10:00:02  *            -3 """#,
        ];
        assert_eq!(painted(&old)[0], old[0]);
    }
}
