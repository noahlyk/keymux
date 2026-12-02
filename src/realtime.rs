//! Priority for what carries a key.
//!
//! A keyboard thread only wakes for a key and sleeps again, so it asks the scheduler to run it ahead of everything ordinary the moment a key arrives, and
//! nothing a game, a compile or a browser does can make a key wait for a time slice.
//!
//! Everything here is best effort: a process without the rights (not root, or a service that
//! forbids realtime) keeps running as before, and says so once. `KEYMUX_NO_REALTIME=1` turns it
//! all off.

use std::sync::Once;
use tracing::{info, warn};

/// The realtime priority of a keyboard thread (1 to 99). Low enough to stay under the kernel's
/// own interrupt threads (50), high enough to beat every ordinary thread.
const KEY_PRIORITY: libc::c_int = 20;

/// Niceness of a thread a keyboard thread waits on (a plugin's reader): ahead of ordinary work
/// without being a realtime thread, since it runs a theory's own code.
const HELPER_NICE: libc::c_int = -10;

fn disabled() -> bool {
    std::env::var_os("KEYMUX_NO_REALTIME").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Run the calling thread as a keyboard thread.
///
/// Realtime (`SCHED_FIFO`), a timer slack of 1 ns so its waits end on time, and, failing realtime, the lowest niceness. Threads it starts
/// afterwards are ordinary again (`SCHED_RESET_ON_FORK`).
pub fn tune_key_thread() {
    if disabled() {
        return;
    }
    static SAID: Once = Once::new();
    // SAFETY: plain system calls on the calling thread; `param` is a valid, initialized struct
    let realtime = unsafe {
        libc::prctl(libc::PR_SET_TIMERSLACK, 1_u64, 0, 0, 0);
        let param = libc::sched_param {
            sched_priority: KEY_PRIORITY,
        };
        libc::sched_setscheduler(
            0,
            libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK,
            &raw const param,
        ) == 0
    };
    if realtime {
        SAID.call_once(|| info!("Keyboard threads run realtime (SCHED_FIFO {KEY_PRIORITY})"));
        return;
    }
    let error = std::io::Error::last_os_error();
    // SAFETY: plain system call; `who` 0 means the calling thread on Linux
    let niced = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -15) == 0 };
    SAID.call_once(|| {
        warn!(
            "No realtime for keyboard threads ({error}); {}. Needs CAP_SYS_NICE and no \
             RestrictRealtime (see the packaged service file)",
            if niced {
                "running them at niceness -15 instead"
            } else {
                "running them at normal priority"
            }
        );
    });
}

/// Run the calling thread ahead of ordinary work, for a thread a keyboard thread waits on.
pub fn tune_helper_thread() {
    if disabled() {
        return;
    }
    // SAFETY: plain system call; `who` 0 means the calling thread on Linux
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, HELPER_NICE);
    }
}

/// Keep the daemon's memory in RAM, so a key never waits for a page to be read back from swap
/// or from the dictionary's cache file. Best effort, like the rest.
pub fn lock_memory() {
    if disabled() {
        return;
    }
    // SAFETY: plain system call
    let locked = unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) == 0 };
    if locked {
        info!("Memory locked in RAM");
    } else {
        warn!(
            "Could not lock memory ({}); pages may be swapped out under pressure. Needs \
             CAP_IPC_LOCK and LimitMEMLOCK=infinity (see the packaged service file)",
            std::io::Error::last_os_error()
        );
    }
}

/// Niceness of the daemon's ordinary threads: ahead of ordinary work, behind the keyboard
/// threads.
const DAEMON_NICE: libc::c_int = -10;

/// How strongly the kernel is told not to kill the daemon when memory runs out (-1000 is
/// never, 0 is like anything else): losing it is losing the keyboard.
const OOM_SCORE: i32 = -900;

/// Put the whole daemon ahead of ordinary work and nearly last in line for the out-of-memory
/// killer, whatever started it.
///
/// A service file may have done so already; then nothing changes. Called before any thread
/// is started, so every thread inherits it. Best effort.
pub fn protect_process() {
    if disabled() {
        return;
    }
    // SAFETY: plain system calls on the calling thread; errno is cleared first because -1 is
    // also a valid niceness
    unsafe {
        *libc::__errno_location() = 0;
        let nice = libc::getpriority(libc::PRIO_PROCESS, 0);
        if nice > DAEMON_NICE {
            libc::setpriority(libc::PRIO_PROCESS, 0, DAEMON_NICE);
        }
    }
    let path = "/proc/self/oom_score_adj";
    let current = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    if current.is_some_and(|score| score > OOM_SCORE) {
        let _ = std::fs::write(path, OOM_SCORE.to_string());
    }
}

/// Run the overlay ahead of ordinary work, so the diagram keeps up with the keys under load.
///
/// The overlay is a user's own process: it asks for a lower niceness than the daemon's threads
/// (a user may go as far as their limits allow) and does without when refused. Called before
/// any thread of the overlay is started.
pub fn tune_overlay_process() {
    if disabled() {
        return;
    }
    // SAFETY: plain system call; `who` 0 means the calling process
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, OVERLAY_NICE);
    }
}

/// Niceness of the overlay: ahead of ordinary work, in step with the compositor it draws for.
const OVERLAY_NICE: libc::c_int = -10;

/// Make `command` an ordinary process, in place of one with the daemon's own priority.
///
/// Normal niceness and normal standing with the out-of-memory killer, for anything the
/// daemon starts that is not part of carrying keys: a user's command, a compiler.
pub fn ordinary(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: runs between fork and exec, and only makes system calls that are safe there
    // (setpriority, open, write, close) on constant data; nothing is allocated
    unsafe {
        command.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, 0);
            let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY);
            if fd >= 0 {
                libc::write(fd, c"0".as_ptr().cast(), 1);
                libc::close(fd);
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_made_ordinary_still_runs_and_ends_up_at_normal_standing() {
        let mut command = std::process::Command::new("cat");
        command.arg("/proc/self/oom_score_adj");
        ordinary(&mut command);
        let output = command.output().expect("cat runs");
        assert!(output.status.success());
        // Whatever the test process had, the child was put back to 0 or was allowed no change
        // (a negative score cannot be seen here: tests do not run as root)
        let score: i32 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap();
        assert!(score >= 0, "{score}");
    }
}
