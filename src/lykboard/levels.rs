//! The PC's volume, microphone and display brightness, for the board's knob meters (tag-team
//! `0x91 HostLevels`, [`super::wire::host_levels`]).
//!
//! The board's volume knob (the microphone with Shift) and display brightness knob send key
//! presses; the desktop changes the level. The board cannot see the result, so keymux reads it
//! and each session sends it when it changes and every second ([`super::session`]); the board
//! shows a level for 3 s after it came, so a level keymux cannot read is never shown.
//!
//! - Volume and microphone: PipeWire's default sink and source through `wpctl get-volume`
//!   (volume and `[MUTED]`), run as the user (the daemon is root; PipeWire is the user's). Read
//!   again on every `pactl subscribe` event about a sink, a source or the server, and every
//!   5 s (every second when `pactl` is missing).
//! - Display brightness: the first device in `/sys/class/backlight` (`brightness` of
//!   `max_brightness`), read every 200 ms. A desktop with an external monitor has none.
//!
//! One watcher for the daemon, started by the first board that agrees to the levels.

use super::tools::RunAs;
use super::wire::HostLevels;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Volume, microphone, display: their places in [`HostLevels::levels`].
pub const VOLUME: usize = 0;
pub const MIC: usize = 1;
pub const DISPLAY: usize = 2;

/// `wpctl get-volume`'s answer as permille and muted: `Volume: 0.79 [MUTED]` is `(790, true)`.
/// A volume over 100 % stays over 1000 (the board shows it full).
#[must_use]
pub fn parse_wpctl(out: &str) -> Option<(u16, bool)> {
    let rest = out.trim().strip_prefix("Volume:")?.trim_start();
    let number = rest.split_whitespace().next()?;
    let value: f64 = number.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let permille = (value * 1000.0).round().min(f64::from(u16::MAX)) as u16;
    Some((permille, rest.contains("[MUTED]")))
}

/// The display brightness in permille from the first backlight device under `dir`
/// (`/sys/class/backlight`), by name.
#[must_use]
pub fn backlight_in(dir: &Path) -> Option<u16> {
    let mut devices: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    devices.sort();
    devices.into_iter().find_map(|d| {
        let read = |name: &str| -> Option<u64> {
            std::fs::read_to_string(d.join(name))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        let (now, max) = (read("brightness")?, read("max_brightness")?);
        (max > 0).then(|| (now.min(max) * 1000 / max) as u16)
    })
}

/// The levels as last read, and a number that changes with them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub levels: HostLevels,
    pub generation: u64,
}

/// The daemon's watcher of the PC's levels.
pub struct Watch {
    shared: Arc<Mutex<Reading>>,
}

impl Watch {
    /// The levels now (the first call for the daemon starts the watcher, as `user`).
    pub fn shared(user: &RunAs) -> &'static Self {
        static WATCH: OnceLock<Watch> = OnceLock::new();
        WATCH.get_or_init(|| Self::start(user.clone()))
    }

    fn start(user: RunAs) -> Self {
        let shared = Arc::new(Mutex::new(Reading::default()));
        let out = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("board-levels".into())
            .spawn(move || watch(&user, &out));
        if let Err(e) = spawned {
            tracing::warn!("lykboard: cannot watch the PC's volume and brightness: {e}");
        }
        Self { shared }
    }

    #[must_use]
    pub fn current(&self) -> Reading {
        *crate::lock(&self.shared)
    }
}

/// Run `tool args` as `user` and give back what it printed, if it ran.
fn output_of(tool: &Path, args: &[&str], user: &RunAs) -> Option<String> {
    let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    let child = super::tools::start(tool, &args, user).ok()?;
    let out = child.wait_with_output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `pactl subscribe` as `user` (as [`super::tools::start`] runs a tool), ended by the kernel
/// when the watcher's thread (which never returns) goes with the daemon: no `pactl` is left
/// behind.
fn start_subscribe(pactl: &Path, user: &RunAs) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut command = Command::new(pactl);
    command
        .arg("subscribe")
        .env_clear()
        .env("HOME", &user.home)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", user.uid))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: plain system call with no arguments
    let root = unsafe { libc::geteuid() } == 0;
    if root && user.uid != 0 {
        command.uid(user.uid).gid(user.gid);
    }
    // SAFETY: prctl is async-signal-safe; it runs after the uid change, which would clear it
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    command.spawn()
}

/// The audio changed (`pactl subscribe` said so), for the watcher's next round.
fn subscribe(pactl: &Path, user: &RunAs, dirty: Arc<AtomicBool>) -> bool {
    let Ok(mut child) = start_subscribe(pactl, user) else {
        return false;
    };
    let Some(stdout) = child.stdout.take() else {
        return false;
    };
    std::thread::Builder::new()
        .name("board-levels-audio".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line.contains("sink") || line.contains("source") || line.contains("server") {
                    dirty.store(true, Ordering::Relaxed);
                }
            }
            // pactl ended (PipeWire restarted, the session ended): the timed reads go on
            let _ = child.wait();
        })
        .is_ok()
}

fn watch(user: &RunAs, out: &Mutex<Reading>) {
    let wpctl = super::tools::find("wpctl", None, &user.home);
    let dirty = Arc::new(AtomicBool::new(true));
    let events = super::tools::find("pactl", None, &user.home)
        .is_some_and(|pactl| subscribe(&pactl, user, Arc::clone(&dirty)));
    let every = if events {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(1)
    };
    let backlight = Path::new("/sys/class/backlight");
    let mut levels = HostLevels::default();
    let mut audio_read = Instant::now();
    loop {
        let mut next = levels;
        if dirty.swap(false, Ordering::Relaxed) || audio_read.elapsed() >= every {
            audio_read = Instant::now();
            for (i, target) in [
                (VOLUME, "@DEFAULT_AUDIO_SINK@"),
                (MIC, "@DEFAULT_AUDIO_SOURCE@"),
            ] {
                next.levels[i] = wpctl
                    .as_deref()
                    .and_then(|w| output_of(w, &["get-volume", target], user))
                    .and_then(|o| parse_wpctl(&o));
            }
        }
        next.levels[DISPLAY] = backlight_in(backlight).map(|p| (p, false));
        if next != levels {
            levels = next;
            let mut r = crate::lock(out);
            r.levels = levels;
            r.generation += 1;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn wpctl_answers_are_read() {
        assert_eq!(parse_wpctl("Volume: 0.79 [MUTED]\n"), Some((790, true)));
        assert_eq!(parse_wpctl("Volume: 1.00"), Some((1000, false)));
        assert_eq!(parse_wpctl("Volume: 1.53\n"), Some((1530, false)));
        assert_eq!(parse_wpctl("Volume: 0.00 [MUTED]"), Some((0, true)));
        assert_eq!(parse_wpctl("Translate ID error"), None);
        assert_eq!(parse_wpctl("Volume: nan"), None);
        assert_eq!(parse_wpctl(""), None);
    }

    #[test]
    fn the_first_backlight_is_read() {
        let dir = TestDir::new("keymux-board-levels");
        assert_eq!(backlight_in(&dir), None, "a desktop: none");
        for (name, now, max) in [
            ("intel_backlight", "480\n", "960\n"),
            ("acpi_video0", "3", "0"),
        ] {
            let d = dir.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("brightness"), now).unwrap();
            std::fs::write(d.join("max_brightness"), max).unwrap();
        }
        // `acpi_video0` comes first by name but has no range: the next one
        assert_eq!(backlight_in(&dir), Some(500));
        assert_eq!(backlight_in(Path::new("/nonexistent/backlight")), None);
    }
}
