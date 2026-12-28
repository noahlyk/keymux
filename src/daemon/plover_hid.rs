//! The daemon's Plover HID machines: one thread per machine connected.
//!
//! A machine is read for the first active user whose config has `plover_hid.enabled` (the user
//! it already serves keeps it while they still want it). Machines are started and stopped on the
//! same resyncs as keyboards: hotplug (the hidraw subsystem), the session check, a config reload.

use crate::config::Config;
use crate::event_processor::control::{self, Control, Signal};
use crate::event_processor::machine;
use crate::plover_hid::Found;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// A thread that ends this soon after it started failed to start (no steno layer, a node it
/// cannot open): the machine is left alone for [`HOLD_OFF`] instead of being started again on
/// every resync, each one an error in the log.
const FAILED_START: Duration = Duration::from_secs(2);
const HOLD_OFF: Duration = Duration::from_secs(60);

/// A user who wants Plover HID machines: their uid, config and config file.
pub struct Wanting {
    pub uid: u32,
    pub config: Config,
    pub config_path: PathBuf,
}

/// One machine's thread.
struct Run {
    /// Which start of the thread this is (see `ended`)
    id: u64,
    uid: u32,
    started: Instant,
    control: Control,
    thread: Option<thread::JoinHandle<()>>,
}

/// Every machine being read, by hidraw node.
#[derive(Default)]
pub struct Machines {
    runs: HashMap<PathBuf, Run>,
    /// Machines whose thread failed to start, and until when they are left alone
    held_off: HashMap<PathBuf, Instant>,
}

/// Who a machine is read for: `current`, the user it is read for now, while they are still
/// among `users` (in priority order), else the first of them.
fn owner(current: Option<u32>, users: &[Wanting]) -> Option<&Wanting> {
    current
        .and_then(|uid| users.iter().find(|user| user.uid == uid))
        .or_else(|| users.first())
}

impl Machines {
    /// Read exactly the machines `found`, each for its user among `users` (in priority order):
    /// the one it is read for now if they are still in the list, else the first. Machines no
    /// longer found, or wanted by nobody, are stopped. A new thread is numbered by `run_id`,
    /// calls `ended(node, run)` when it ends, and starts with game mode `game_mode`.
    pub fn sync(
        &mut self,
        found: &[Found],
        users: &[Wanting],
        game_mode: bool,
        run_id: impl Fn() -> u64,
        ended: impl Fn(PathBuf, u64) + Clone + Send + 'static,
    ) {
        // Stop what is gone, unwanted, or moving to another user
        let stale: Vec<PathBuf> = self
            .runs
            .iter()
            .filter(|(node, run)| {
                !found.iter().any(|f| &f.node == *node)
                    || owner(Some(run.uid), users).map(|user| user.uid) != Some(run.uid)
            })
            .map(|(node, _)| node.clone())
            .collect();
        for node in stale {
            self.stop(&node);
        }
        let now = Instant::now();
        self.held_off.retain(|_, until| *until > now);
        for machine in found {
            if self.runs.contains_key(&machine.node) || self.held_off.contains_key(&machine.node) {
                continue;
            }
            let Some(user) = owner(None, users) else {
                continue;
            };
            let (control, controlled) = match control::channel() {
                Ok(pair) => pair,
                Err(e) => {
                    warn!(
                        "Plover HID {}: no control line: {e}",
                        machine.node.display()
                    );
                    continue;
                }
            };
            let run = run_id();
            let node = machine.node.clone();
            let name = machine.name.clone();
            let config = user.config.clone();
            let config_path = user.config_path.clone();
            let uid = user.uid;
            let ended = ended.clone();
            info!(
                "Plover HID machine {} ({}): reading it for user {}",
                name,
                node.display(),
                uid
            );
            let thread = thread::spawn(move || {
                machine::run_machine(&node, &name, &config, &config_path, uid, &controlled);
                ended(node, run);
            });
            control.send(Signal::GameMode(game_mode));
            self.runs.insert(
                machine.node.clone(),
                Run {
                    id: run,
                    uid,
                    started: now,
                    control,
                    thread: Some(thread),
                },
            );
        }
    }

    /// Stop the machine at `node` and wait for its thread.
    fn stop(&mut self, node: &Path) {
        if let Some(mut run) = self.runs.remove(node) {
            run.control.send(Signal::Shutdown);
            if let Some(thread) = run.thread.take() {
                if thread.join().is_err() {
                    warn!("Plover HID thread panicked: {}", node.display());
                }
            }
            info!("Stopped Plover HID machine {}", node.display());
        }
    }

    /// Stop every machine. What failed to start may start again (a reload may have fixed it).
    pub fn stop_all(&mut self) {
        let nodes: Vec<PathBuf> = self.runs.keys().cloned().collect();
        for node in nodes {
            self.stop(&node);
        }
        self.held_off.clear();
    }

    /// The thread of run `run` at `node` ended by itself (unplugged, or it failed): forget it,
    /// so the next resync starts it again if the machine is still there, or after [`HOLD_OFF`]
    /// if it failed to start. A notice from a thread already replaced is not the new one's.
    pub fn ended(&mut self, node: &Path, run: u64) {
        if self.runs.get(node).is_none_or(|r| r.id != run) {
            return;
        }
        let Some(ended) = self.runs.remove(node) else {
            return;
        };
        if ended.started.elapsed() < FAILED_START {
            warn!(
                "Plover HID machine {} failed to start; trying again in {} s or on a reload",
                node.display(),
                HOLD_OFF.as_secs()
            );
            self.held_off
                .insert(node.to_path_buf(), Instant::now() + HOLD_OFF);
        } else {
            info!("Plover HID machine {} ended", node.display());
        }
    }

    /// Tell every machine.
    pub fn send_all(&self, signal: Signal) {
        for run in self.runs.values() {
            run.control.send(signal);
        }
    }

    pub fn len(&self) -> usize {
        self.runs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanting(uid: u32) -> Wanting {
        Wanting {
            uid,
            config: ron::from_str("()").unwrap(),
            config_path: PathBuf::new(),
        }
    }

    #[test]
    fn a_machine_stays_with_its_user_while_they_want_it() {
        let users = [wanting(1000), wanting(1001)];
        assert_eq!(owner(None, &users).map(|u| u.uid), Some(1000));
        assert_eq!(owner(Some(1001), &users).map(|u| u.uid), Some(1001));
        // Its user no longer wants it: the first who does
        assert_eq!(owner(Some(1002), &users).map(|u| u.uid), Some(1000));
        assert!(owner(Some(1000), &[]).is_none());
    }
}
