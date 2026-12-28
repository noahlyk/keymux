//! The board's own host tools, run for the settings apply and the full dictionary push.
//!
//! `lykboard-calib` (settings `config apply` / `config dump`, `dict push`) and `steno-dict-pack`
//! (the brain's dictionary image). Both come with the lykboard's firmware repo.
//!
//! They run as the user keymux serves, never as root: the board's udev rule lets the logged-in
//! user open its hidraw node. They open the same node keymux has open; each side skips the
//! answers to the other's requests, so keymux keeps its heartbeat going meanwhile.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// `~/x` under `home`; anything else as it is.
#[must_use]
pub fn expand_home(raw: &str, home: &Path) -> PathBuf {
    raw.strip_prefix("~/")
        .map_or_else(|| PathBuf::from(raw), |rest| home.join(rest))
}

pub const CALIB: &str = "lykboard-calib";
pub const PACK: &str = "steno-dict-pack";

/// Where a tool is: the block's `keymux.tools` folder first, then the daemon's `PATH`, the
/// system folders and the user's `~/.cargo/bin` and `~/.local/bin`.
#[must_use]
pub fn find(name: &str, tools_dir: Option<&Path>, home: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::from_iter(tools_dir.map(Path::to_path_buf));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.extend([
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        home.join(".cargo/bin"),
        home.join(".local/bin"),
    ]);
    dirs.into_iter()
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

/// Who a tool runs as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunAs {
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

impl RunAs {
    /// The owner of `home`.
    #[must_use]
    pub fn owner_of(home: &Path) -> Self {
        use std::os::unix::fs::MetadataExt;
        let (uid, gid) = std::fs::metadata(home).map_or((0, 0), |m| (m.uid(), m.gid()));
        Self {
            uid,
            gid,
            home: home.to_path_buf(),
        }
    }
}

/// Start `tool` with `args` as `user`, its output captured.
pub fn start(tool: &Path, args: &[OsString], user: &RunAs) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(tool);
    command
        .args(args)
        .env_clear()
        .env("HOME", &user.home)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: plain system call with no arguments
    let root = unsafe { libc::geteuid() } == 0;
    if root && user.uid != 0 {
        command.uid(user.uid).gid(user.gid);
    }
    command.spawn()
}

/// What a finished tool said: its exit status and its output (stdout, then stderr).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub output: String,
}

/// Wait for `child` without blocking: `Some` once it has ended.
pub fn poll(child: &mut Child) -> Option<Outcome> {
    use std::io::Read;
    match child.try_wait() {
        Ok(None) => None,
        Ok(Some(status)) => {
            let mut output = String::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = out.read_to_string(&mut output);
            }
            if let Some(mut err) = child.stderr.take() {
                let _ = err.read_to_string(&mut output);
            }
            Some(Outcome {
                ok: status.success(),
                output,
            })
        }
        Err(e) => Some(Outcome {
            ok: false,
            output: e.to_string(),
        }),
    }
}

/// A private scratch folder for the files handed to the tools, the user's.
#[must_use]
pub fn scratch_dir(home: &Path) -> PathBuf {
    home.join(".cache/keymux/lykboard")
}

/// Write `text` to a private file (mode 0600) in `dir`, owned by `user`.
pub fn write_private(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    user: &RunAs,
) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    crate::steno::setup::create_dir_owned(dir)?;
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(bytes)?;
    // SAFETY: plain system call with no arguments
    if unsafe { libc::geteuid() } == 0 {
        let _ = std::os::unix::fs::chown(&path, Some(user.uid), Some(user.gid));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn the_tools_folder_comes_first() {
        let dir = TestDir::new("keymux-lykboard-tools");
        std::fs::write(dir.join(CALIB), "").unwrap();
        assert_eq!(
            find(CALIB, Some(&dir), Path::new("/nonexistent")),
            Some(dir.join(CALIB))
        );
        assert_eq!(
            find(
                "no-such-tool-anywhere",
                Some(&dir),
                Path::new("/nonexistent")
            ),
            None
        );
        assert_eq!(
            expand_home("~/bin", Path::new("/home/u")),
            PathBuf::from("/home/u/bin")
        );
        assert_eq!(
            expand_home("/opt/x", Path::new("/home/u")),
            PathBuf::from("/opt/x")
        );
    }

    #[test]
    fn a_tool_runs_and_its_output_is_read() {
        let user = RunAs::owner_of(&std::env::temp_dir());
        let mut child = start(
            Path::new("/bin/sh"),
            &["-c".into(), "echo out; echo err >&2; exit 3".into()],
            &user,
        )
        .unwrap();
        let outcome = loop {
            if let Some(outcome) = poll(&mut child) {
                break outcome;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(!outcome.ok);
        assert_eq!(outcome.output, "out\nerr\n");
    }
}
