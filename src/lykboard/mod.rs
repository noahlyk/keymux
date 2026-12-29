//! The lykboard: keymux and the board over the board's handshake (`docs/board-sync.md` in the
//! lykboard repo, tag-team version 3).
//!
//! A board that answers keymux's hello is never grabbed or remapped: it already runs the
//! owner's keymaps, home-row mods and steno itself. keymux keeps it in step instead: its
//! settings with the `lykboard` block of `config.ron` ([`block`]), its brain's dictionary with
//! the steno folder ([`dictsync`]), one session thread per board ([`session`]).
//!
//! - [`wire`]: the messages, byte for byte.
//! - [`link`]: requests and answers on the hidraw node.
//! - [`find`]: the boards in sysfs, and which USB device an event node is.
//! - [`grab`]: the board's keyboard, grabbed while a lookup or add window is open.
//! - [`state`]: what keymux remembers per board (back-off, the last apply, the dictionary
//!   base and overlay), in the user's state folder.
//! - [`tools`]: the board's host tools (`lykboard-calib`, `steno-dict-pack`), run as the user.
//! - [`userdict`]: entries made on the board, written into `00-user.json`.
//! - [`levels`]: the PC's volume, microphone and display brightness for the board's knob
//!   meters.

pub mod block;
pub mod dictsync;
pub mod divergence;
pub mod find;
pub mod grab;
pub mod levels;
pub mod link;
pub mod mirror;
pub mod owner;
pub mod ronscan;
pub mod session;
pub mod state;
pub mod tools;
pub mod userdict;
pub mod wire;

#[cfg(test)]
mod end_to_end_tests;

use session::{DictSource, Job, Jobs};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Child;
use tools::{Outcome, RunAs};

/// A tool run as a child process.
struct ChildJob(Child);

impl Job for ChildJob {
    fn poll(&mut self) -> Option<Outcome> {
        tools::poll(&mut self.0)
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The board's real tools, run as the user.
pub struct ToolJobs {
    pub calib: Option<PathBuf>,
    pub pack: Option<PathBuf>,
    pub user: RunAs,
    /// The user's private scratch folder for the files handed over
    pub scratch: PathBuf,
    /// A file name part, so two boards never share a scratch file
    pub tag: String,
}

impl ToolJobs {
    /// The tools found for `user`, the block's `keymux.tools` folder first.
    #[must_use]
    pub fn find(user: RunAs, tools_dir: Option<&Path>, tag: &str) -> Self {
        Self {
            calib: tools::find(tools::CALIB, tools_dir, &user.home),
            pack: tools::find(tools::PACK, tools_dir, &user.home),
            scratch: tools::scratch_dir(&user.home),
            user,
            tag: tag
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect(),
        }
    }

    fn calib(&self, args: Vec<OsString>) -> std::io::Result<Box<dyn Job>> {
        let tool = self
            .calib
            .as_ref()
            .ok_or_else(|| std::io::Error::other("lykboard-calib is not found"))?;
        Ok(Box::new(ChildJob(tools::start(tool, &args, &self.user)?)))
    }
}

impl Jobs for ToolJobs {
    fn have(&self) -> (bool, bool) {
        (self.calib.is_some(), self.pack.is_some())
    }

    fn apply_settings(&mut self, text: &str) -> std::io::Result<Box<dyn Job>> {
        let file = tools::write_private(
            &self.scratch,
            &format!("settings-{}.ron", self.tag),
            text.as_bytes(),
            &self.user,
        )?;
        self.calib(vec![
            "config".into(),
            "apply".into(),
            file.into_os_string(),
            "--save".into(),
        ])
    }

    fn dump_settings(&mut self, to: &Path) -> std::io::Result<Box<dyn Job>> {
        self.calib(vec![
            "config".into(),
            "dump".into(),
            to.as_os_str().to_owned(),
        ])
    }

    fn pack(
        &mut self,
        source: &DictSource,
        version: u32,
    ) -> std::io::Result<(Box<dyn Job>, PathBuf)> {
        let tool = self
            .pack
            .as_ref()
            .ok_or_else(|| std::io::Error::other("steno-dict-pack is not found"))?;
        owner::make_dir(&self.scratch, &self.user)?;
        let out = self.scratch.join(format!("dict-{}.bin", self.tag));
        let _ = std::fs::remove_file(&out);
        let mut args: Vec<OsString> = vec![
            "--layout".into(),
            source.pack_layout.into(),
            "--version".into(),
            version.to_string().into(),
        ];
        let (spaces_after, start_attached, start_capitalized) = source.options;
        if spaces_after {
            args.push("--spaces-after".into());
        }
        if start_capitalized {
            args.push("--start-capitalized".into());
        }
        if !start_attached {
            args.push("--space-first-word".into());
        }
        args.push("-o".into());
        args.push(out.clone().into_os_string());
        args.extend(source.roots.iter().map(|r| r.clone().into_os_string()));
        Ok((
            Box::new(ChildJob(tools::start(tool, &args, &self.user)?)),
            out,
        ))
    }

    fn push(&mut self, image: &Path, version: u32) -> std::io::Result<Box<dyn Job>> {
        self.calib(vec![
            "dict".into(),
            "push".into(),
            image.as_os_str().to_owned(),
            "--version".into(),
            version.to_string().into(),
        ])
    }
}

/// `steno-dict-pack --layout` for a steno layer's extra keys: the board knows Plover's layout
/// and lyk's (`+`, `ə`).
#[must_use]
pub const fn pack_layout(extra_keys: &[char]) -> Option<&'static str> {
    match extra_keys {
        [] => Some("plover"),
        ['+', 'ə'] => Some("lyk"),
        _ => None,
    }
}
