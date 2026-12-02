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
