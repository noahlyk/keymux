//! Whose the files are.
//!
//! The daemon runs as root, but everything it writes for a user (the
//! state folder, the scratch files the board's tools read, `00-user.json`) must be that
//! user's, or the tools (which run as the user) cannot read it and the user cannot edit it.
//!
//! The owner is the owner of the user's `config.ron`. A folder made here is given to them, and
//! so is the folder it lands in when that is ours (inside their home); a file is written to a
//! temporary name, given to them with its mode, and renamed into place.

use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// A user the daemon acts for: who files are given to and who the tools run as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunAs {
    pub uid: u32,
    pub gid: u32,
    /// Their home: `~/` in their config, and the folders they own
    pub home: PathBuf,
}

impl RunAs {
    /// The owner of `path` (a home folder), at home in `path`.
    #[must_use]
    pub fn owner_of(path: &Path) -> Self {
        let (uid, gid) = std::fs::metadata(path).map_or((0, 0), |m| (m.uid(), m.gid()));
        Self {
            uid,
            gid,
            home: path.to_path_buf(),
        }
    }

    /// The owner of the config file `config_path`, at home in `home` (the home's owner when the
    /// config cannot be looked at).
    #[must_use]
    pub fn of_config(config_path: &Path, home: &Path) -> Self {
        std::fs::metadata(config_path).map_or_else(
            |_| Self::owner_of(home),
            |meta| Self {
                uid: meta.uid(),
                gid: meta.gid(),
                home: home.to_path_buf(),
            },
        )
    }
}

/// The home of the user whose config is `config_path`: their passwd entry, else the folder
/// three up from `~/.config/keymux/config.ron`. Never the daemon's own `$HOME`.
#[must_use]
pub fn home_of(uid: u32, config_path: &Path) -> PathBuf {
    crate::get_user_home_dir(uid).unwrap_or_else(|_| {
        config_path
            .ancestors()
            .nth(3)
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
    })
}

#[cfg(test)]
thread_local! {
    /// In a test: what this thread did on a user's behalf (`as UID:GID`, `give PATH UID:GID`),
    /// instead of doing it (a test does not run as root). `None`: nothing is recorded.
    pub static DONE: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn record(event: impl FnOnce() -> String) -> bool {
    DONE.with(|done| done.borrow_mut().as_mut().map(|list| list.push(event())))
        .is_some()
}

/// Whether the daemon acts for someone else: it runs as root and `user` is not root.
fn acting_for(user_uid: u32) -> bool {
    // SAFETY: plain system call with no arguments
    let root = unsafe { libc::geteuid() } == 0;
    root && user_uid != 0
}

/// Run `f` with this thread's file system identity set to `uid`:`gid`.
///
/// What it creates is theirs, and what they could not touch fails. Linux keeps the file system ids per thread, and
/// the daemon has `CAP_SETUID`/`CAP_SETGID` (not `CAP_CHOWN`, so files cannot be given away
/// after the fact).
pub fn as_id<T>(uid: u32, gid: u32, f: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    if record(|| format!("as {uid}:{gid}")) {
        return f();
    }
    if !acting_for(uid) {
        return f();
    }
    // SAFETY: setfsgid/setfsuid only change this thread's file system ids; they are put back
    // before returning
    unsafe {
        let old_gid = libc::setfsgid(gid);
        let old_uid = libc::setfsuid(uid);
        let out = f();
        libc::setfsuid(old_uid as libc::uid_t);
        libc::setfsgid(old_gid as libc::gid_t);
        out
    }
}

/// [`as_id`] the user.
pub fn as_user<T>(user: &RunAs, f: impl FnOnce() -> T) -> T {
    as_id(user.uid, user.gid, f)
}

/// Give `path` to `uid`:`gid` if it is not theirs (needs `CAP_CHOWN` when it is root's). Only
/// root can; anyone else's files are already their own.
pub fn give_to(path: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if (meta.uid(), meta.gid()) == (uid, gid) {
        return Ok(());
    }
    #[cfg(test)]
    if record(|| format!("give {} {uid}:{gid}", path.display())) {
        return Ok(());
    }
    if !acting_for(uid) {
        return Ok(());
    }
    std::os::unix::fs::chown(path, Some(uid), Some(gid)).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!(
                "{} is root's and cannot be given to uid {uid} ({e}); `sudo chown -R {uid}:{gid} {}` fixes it",
                path.display(),
                path.display()
            ),
        )
    })
}

/// [`give_to`] the user.
pub fn give(path: &Path, user: &RunAs) -> std::io::Result<()> {
    give_to(path, user.uid, user.gid)
}

/// Make `dir` and the folders above it that are missing, as `user` (so they are theirs); a
/// folder of the path inside their home that is someone else's is given to them.
pub fn make_dir(dir: &Path, user: &RunAs) -> std::io::Result<()> {
    if let Err(e) = as_user(user, || std::fs::create_dir_all(dir)) {
        if e.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(e);
        }
        // A folder on the way is not theirs (made by root earlier): made as root, given below
        std::fs::create_dir_all(dir)?;
    }
    let mut inside: Vec<&Path> = dir
        .ancestors()
        .take_while(|path| path.starts_with(&user.home) && *path != user.home)
        .collect();
    inside.reverse();
    for path in inside {
        give(path, user)?;
    }
    Ok(())
}

/// Write `bytes` to `path` as `user`'s, with `mode`: to a temporary name first (made as them),
/// then renamed into place, so nobody ever reads half of it or a file that is not theirs.
pub fn write_file(path: &Path, bytes: &[u8], mode: u32, user: &RunAs) -> std::io::Result<()> {
    write_file_as(path, bytes, mode, user.uid, user.gid)
}

fn write_new(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    // The umask may have taken bits off
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// [`write_file`] for `uid`:`gid`.
pub fn write_file_as(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map_or_else(|| "file".to_string(), |n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(".{name}.keymux-tmp"));
    if let Err(e) = as_id(uid, gid, || write_new(&tmp, bytes, mode)) {
        if e.kind() != std::io::ErrorKind::PermissionDenied {
            return Err(e);
        }
        // The folder is not theirs: written as root and given
        write_new(&tmp, bytes, mode)?;
    }
    if let Err(e) = give_to(&tmp, uid, gid) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, path)
}

/// Append `text` to `path`, made as `user` when it is new.
pub fn append(path: &Path, text: &str, user: &RunAs) -> std::io::Result<()> {
    let open = || {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o644)
            .open(path)
    };
    let mut file = match as_user(user, open) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => open()?,
        Err(e) => return Err(e),
    };
    file.write_all(text.as_bytes())?;
    drop(file);
    give(path, user)
}

#[cfg(test)]
pub mod testing {
    //! Recording what a test's code did on a user's behalf.

    use super::DONE;

    /// Run `f`, and what it did as someone else on this thread.
    pub fn done<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
        DONE.with(|done| *done.borrow_mut() = Some(Vec::new()));
        let out = f();
        let list = DONE
            .with(|done| done.borrow_mut().take())
            .unwrap_or_default();
        (out, list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    /// Another user, as the root daemon sees the owner of the config.
    fn someone(home: &Path) -> RunAs {
        RunAs {
            uid: 4242,
            gid: 4343,
            home: home.to_path_buf(),
        }
    }

    #[test]
    fn folders_are_made_as_the_user_and_ones_inside_the_home_given_to_them() {
        let dir = TestDir::new("keymux-owner-dirs");
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let user = someone(&home);
        let state = home.join(".local/state/keymux/lykboard");
        let ((), done) = testing::done(|| make_dir(&state, &user).unwrap());
        assert!(state.is_dir());
        assert_eq!(done[0], "as 4242:4343");
        // Every folder from the home down is theirs (here: made by the test user, so given)
        for path in [
            ".local",
            ".local/state",
            ".local/state/keymux",
            ".local/state/keymux/lykboard",
        ] {
            let want = format!("give {} 4242:4343", home.join(path).display());
            assert!(done.contains(&want), "{want} in {done:?}");
        }
        assert!(!done
            .iter()
            .any(|d| d == &format!("give {} 4242:4343", home.display())));
        // Outside the home nothing changes hands
        let ((), done) = testing::done(|| make_dir(&dir.join("elsewhere/x"), &user).unwrap());
        assert!(done.iter().all(|d| !d.starts_with("give")), "{done:?}");
    }

    #[test]
    fn a_file_is_made_as_the_user_whole_with_its_mode() {
        let dir = TestDir::new("keymux-owner-file");
        let user = someone(&dir);
        let path = dir.join("settings.ron");
        let ((), done) = testing::done(|| write_file(&path, b"(a: 1)", 0o600, &user).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"(a: 1)");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(done[0], "as 4242:4343");
        // Given (when not theirs already) while still under its temporary name
        assert!(
            done[1].starts_with("give ") && done[1].contains(".settings.ron.keymux-tmp"),
            "{done:?}"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[test]
    fn a_file_already_the_users_is_not_given() {
        let dir = TestDir::new("keymux-owner-same");
        let me = RunAs::owner_of(&dir);
        let path = dir.join("f");
        let ((), done) = testing::done(|| write_file(&path, b"x", 0o644, &me).unwrap());
        assert!(done.iter().all(|d| !d.starts_with("give")), "{done:?}");
        let ((), done) = testing::done(|| append(&dir.join("log"), "a\n", &me).unwrap());
        assert!(done.iter().all(|d| !d.starts_with("give")), "{done:?}");
    }

    #[test]
    fn outside_a_test_and_not_root_nothing_changes_identity() {
        // Not root: as_id just runs it, and a file stays its maker's
        let dir = TestDir::new("keymux-owner-plain");
        let user = someone(&dir);
        write_file(&dir.join("f"), b"x", 0o640, &user).unwrap();
        let meta = std::fs::metadata(dir.join("f")).unwrap();
        assert_eq!(meta.uid(), unsafe { libc::geteuid() });
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn the_home_is_the_users_not_the_daemons() {
        let config = Path::new("/home/someone/.config/keymux/config.ron");
        // A uid with no passwd entry: the folder the config is in says
        assert_eq!(
            home_of(4_000_000_000, config),
            PathBuf::from("/home/someone")
        );
        let dir = TestDir::new("keymux-owner-config");
        std::fs::write(dir.join("config.ron"), "()").unwrap();
        let me = RunAs::of_config(&dir.join("config.ron"), Path::new("/home/x"));
        assert_eq!(me.home, PathBuf::from("/home/x"));
        assert_eq!(me.uid, unsafe { libc::geteuid() });
    }

    /// The real thing, as the daemon runs: root without `CAP_CHOWN`, acting for the user named
    /// by `KEYMUX_TEST_AS_UID` in a folder of theirs named by `KEYMUX_TEST_AS_DIR`. Run by hand:
    /// `sudo setpriv --bounding-set -chown env KEYMUX_TEST_AS_UID=1000 KEYMUX_TEST_AS_DIR=DIR
    /// TESTBINARY --ignored as_root_`.
    #[test]
    #[ignore = "needs root: run by hand as the comment says"]
    fn as_root_without_cap_chown_files_are_made_as_the_user() {
        let uid: u32 = std::env::var("KEYMUX_TEST_AS_UID")
            .unwrap()
            .parse()
            .unwrap();
        let home = PathBuf::from(std::env::var("KEYMUX_TEST_AS_DIR").unwrap());
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let user = RunAs::owner_of(&home);
        assert_eq!(user.uid, uid);
        let state = home.join(".local/state/keymux/lykboard");
        make_dir(&state, &user).unwrap();
        write_file(&state.join("boards.json"), b"{}", 0o644, &user).unwrap();
        append(&state.join("board-sync.log"), "a\n", &user).unwrap();
        let scratch = home.join(".cache/keymux/lykboard");
        crate::lykboard::tools::write_private(&scratch, "settings.ron", b"()", &user).unwrap();
        for path in [
            home.join(".local"),
            state.clone(),
            state.join("boards.json"),
            state.join("board-sync.log"),
            scratch.join("settings.ron"),
        ] {
            let meta = std::fs::metadata(&path).unwrap();
            assert_eq!(
                (meta.uid(), meta.gid()),
                (user.uid, user.gid),
                "{}",
                path.display()
            );
        }
        // Back to root afterwards: root's own file is root's
        std::fs::write(home.join("root-file"), "x").unwrap();
        assert_eq!(std::fs::metadata(home.join("root-file")).unwrap().uid(), 0);
        std::fs::remove_file(home.join("root-file")).unwrap();
    }
}
