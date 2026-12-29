//! Requests and answers on the board's vendor interface.
//!
//! A [`Port`] moves whole reports: the board's hidraw node ([`Hidraw`]), or a fake in tests. A
//! [`Link`] sends a request and waits for its answer: the first report with the request's
//! command byte (and id, for the overlay commands). Reports the board sends unasked are kept
//! for the session in arrival order; anything else that comes in the meantime is an answer to
//! another program on the same node (`lykboard-calib` while keymux runs it) and is dropped,
//! which is how that program treats keymux's answers too.

use super::wire::{self, status, Report, REPORT_LEN};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

/// Whole reports in and out.
pub trait Port: Send {
    /// Send one report.
    fn write(&mut self, report: &Report) -> io::Result<()>;
    /// The next report, waiting up to `timeout`; `Ok(None)` when none came.
    fn read(&mut self, timeout: Duration) -> io::Result<Option<Report>>;
}

/// The board's vendor interface, by its hidraw node. Opening it leaves the kernel's own HID
/// driver alone, so the board's keyboard keeps typing, and other programs can open it too.
pub struct Hidraw {
    file: File,
}

impl Hidraw {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self { file })
    }
}

impl Port for Hidraw {
    fn write(&mut self, report: &Report) -> io::Result<()> {
        // A device without report ids takes report id 0 first, which the kernel strips
        let mut buffer = [0u8; REPORT_LEN + 1];
        buffer[1..].copy_from_slice(report);
        self.file.write_all(&buffer)
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Option<Report>> {
        let mut pollfd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // To the nanosecond: `poll` counts whole milliseconds and takes a wait shorter than one
        // as none at all, so the last millisecond before every deadline was spent asking again
        // and again (some 20,000 times a second, a steady 5 % of a core)
        let wait = timespec(timeout);
        // SAFETY: one valid pollfd, and 1 says so; `wait` is a valid timespec, and no signal
        // mask is changed
        let ready = unsafe {
            libc::ppoll(
                std::ptr::from_mut(&mut pollfd),
                1,
                std::ptr::from_ref(&wait),
                std::ptr::null(),
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(error)
            };
        }
        if ready == 0 {
            return Ok(None);
        }
        if pollfd.revents & libc::POLLIN == 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the board's hidraw node is gone",
            ));
        }
        let mut buffer = [0u8; REPORT_LEN];
        let n = self.file.read(&mut buffer)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the board's hidraw node closed",
            ));
        }
        Ok(Some(buffer))
    }
}

/// `wait` as the kernel's timespec, whole.
fn timespec(wait: Duration) -> libc::timespec {
    libc::timespec {
        tv_sec: libc::time_t::try_from(wait.as_secs()).unwrap_or(libc::time_t::MAX),
        tv_nsec: libc::c_long::from(wait.subsec_nanos()),
    }
}

/// Why a request got no usable answer.
#[derive(Debug)]
pub enum LinkError {
    /// The node is gone (unplugged)
    Io(io::Error),
    /// No answer in time
    Timeout,
    /// The board answered with this status (and detail byte 2)
    Status(u8, u8),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Timeout => write!(f, "no answer from the board"),
            Self::Status(status, code) => write!(f, "the board answered status {status} ({code})"),
        }
    }
}

impl std::error::Error for LinkError {}

impl From<io::Error> for LinkError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// How long a request waits for its answer. The board's own limit on a brain step is 3 s.
pub const ANSWER_WAIT: Duration = Duration::from_millis(3500);
/// How often a `Busy` answer is tried again, and how long apart.
const BUSY_TRIES: usize = 50;
const BUSY_PAUSE: Duration = Duration::from_millis(5);

/// Requests and answers over a [`Port`].
pub struct Link<P: Port> {
    port: P,
    next_id: u8,
    unasked: VecDeque<Report>,
    /// When a report last came from the board (any report)
    pub last_heard: Option<Instant>,
}

impl<P: Port> Link<P> {
    pub const fn new(port: P) -> Self {
        Self {
            port,
            next_id: 1,
            unasked: VecDeque::new(),
            last_heard: None,
        }
    }

    /// A fresh request id (never 0).
    pub fn id(&mut self) -> u8 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    /// `count` ids in a row, for a batch of pieces.
    pub fn ids(&mut self, count: usize) -> u8 {
        let first = self.id();
        for _ in 1..count {
            self.id();
        }
        first
    }

    /// The port, for tests that look at what was sent.
    #[cfg(test)]
    pub const fn port(&mut self) -> &mut P {
        &mut self.port
    }

    /// Send `request` and wait up to `wait` for its answer, whatever its status. A `Busy`
    /// answer sends it again.
    pub fn exchange(&mut self, request: &Report, wait: Duration) -> Result<Report, LinkError> {
        for _ in 0..BUSY_TRIES {
            self.port.write(request)?;
            let answer = self.answer_to(request, wait)?;
            if answer[1] == status::BUSY && request[0] != wire::cmd::HELLO {
                std::thread::sleep(BUSY_PAUSE);
                continue;
            }
            return Ok(answer);
        }
        Err(LinkError::Status(status::BUSY, 0))
    }

    /// [`Self::exchange`], an answer that is not OK an error (the hello has no status: its
    /// answer is returned as it is).
    pub fn request(&mut self, request: &Report) -> Result<Report, LinkError> {
        let answer = self.exchange(request, ANSWER_WAIT)?;
        if request[0] != wire::cmd::HELLO && answer[1] != status::OK {
            return Err(LinkError::Status(answer[1], answer[2]));
        }
        Ok(answer)
    }

    fn answer_to(&mut self, request: &Report, wait: Duration) -> Result<Report, LinkError> {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LinkError::Timeout);
            }
            let Some(report) = self.port.read(left)? else {
                continue;
            };
            self.last_heard = Some(Instant::now());
            if wire::is_unasked(&report) {
                self.unasked.push_back(report);
            } else if wire::answers(request, &report) {
                return Ok(report);
            }
        }
    }

    /// The next report the board sent unasked, waiting up to `wait`. Answers to other programs
    /// are dropped.
    pub fn next_unasked(&mut self, wait: Duration) -> Result<Option<Report>, LinkError> {
        if let Some(report) = self.unasked.pop_front() {
            return Ok(Some(report));
        }
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(report) = self.port.read(left)? else {
                return Ok(None);
            };
            self.last_heard = Some(Instant::now());
            if wire::is_unasked(&report) {
                return Ok(Some(report));
            }
            if left.is_zero() {
                return Ok(None);
            }
        }
    }
}

#[cfg(test)]
pub mod fake {
    //! A port whose other end is a function: each report written gets the answers it returns,
    //! and reports can be queued as if the board sent them unasked.

    use super::{Port, Report};
    use std::collections::VecDeque;
    use std::io;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    pub type Answer = Box<dyn FnMut(&Report) -> Vec<Report> + Send>;

    pub struct FakePort {
        pub answer: Answer,
        pub inbox: Arc<Mutex<VecDeque<Report>>>,
        pub sent: Vec<Report>,
        pub gone: bool,
    }

    impl FakePort {
        pub fn new(answer: impl FnMut(&Report) -> Vec<Report> + Send + 'static) -> Self {
            Self {
                answer: Box::new(answer),
                inbox: Arc::default(),
                sent: Vec::new(),
                gone: false,
            }
        }
    }

    impl Port for FakePort {
        fn write(&mut self, report: &Report) -> io::Result<()> {
            if self.gone {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"));
            }
            self.sent.push(*report);
            let answers = (self.answer)(report);
            crate::lock(&self.inbox).extend(answers);
            Ok(())
        }

        fn read(&mut self, timeout: Duration) -> io::Result<Option<Report>> {
            if self.gone {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "gone"));
            }
            let next = crate::lock(&self.inbox).pop_front();
            if next.is_none() && !timeout.is_zero() {
                std::thread::sleep(timeout.min(Duration::from_millis(2)));
            }
            Ok(next)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakePort;
    use super::*;
    use crate::lykboard::wire::{cmd, short_answer, Fingerprint, Stroke};

    /// A node with nothing to read: one end of a socket pair, the other kept open.
    fn quiet_node() -> (Hidraw, std::os::unix::net::UnixStream) {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let file = File::from(std::os::fd::OwnedFd::from(ours));
        (Hidraw { file }, theirs)
    }

    #[test]
    fn a_wait_shorter_than_a_millisecond_is_waited_out_not_spun() {
        // `poll` took 800 us as 0 ms and came back at once: the session's loop then asked again
        // and again until its deadline
        let (mut node, _other) = quiet_node();
        for wait in [Duration::from_micros(800), Duration::from_micros(2_500)] {
            let start = Instant::now();
            assert!(node.read(wait).unwrap().is_none());
            assert!(
                start.elapsed() >= wait,
                "{wait:?} came back after {:?}",
                start.elapsed()
            );
        }
    }

    #[test]
    fn a_report_waiting_on_the_node_is_read_at_once() {
        let (mut node, mut other) = quiet_node();
        let mut report = [0u8; REPORT_LEN];
        report[0] = cmd::STROKE;
        other.write_all(&report).unwrap();
        let start = Instant::now();
        assert_eq!(node.read(Duration::from_secs(5)).unwrap(), Some(report));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn an_answer_is_matched_by_command_and_id_and_events_are_kept() {
        let mut busy_once = true;
        let port = FakePort::new(move |request| {
            let mut out = Vec::new();
            // Something the board sent unasked, and an answer meant for another program
            out.push(
                Stroke {
                    bits: 5,
                    repeat: 0,
                    board_ms: 1,
                }
                .encode(),
            );
            out.push(short_answer(0x40, 0, 0, 0));
            if request[0] == cmd::SETTINGS_FINGERPRINT {
                if busy_once {
                    busy_once = false;
                    out.push(short_answer(request[0], status::BUSY, 0, request[1]));
                } else {
                    // A stale answer to an older id first
                    out.push(
                        Fingerprint {
                            fingerprint: 1,
                            image_seq: 0,
                            stored: true,
                        }
                        .encode(request[1].wrapping_sub(1)),
                    );
                    out.push(
                        Fingerprint {
                            fingerprint: 2,
                            image_seq: 0,
                            stored: true,
                        }
                        .encode(request[1]),
                    );
                }
            }
            out
        });
        let mut link = Link::new(port);
        let id = link.id();
        let answer = link.request(&wire::settings_fingerprint(id)).unwrap();
        assert_eq!(Fingerprint::decode(&answer).unwrap().fingerprint, 2);
        // Sent twice: once busy
        assert_eq!(link.port().sent.len(), 2);
        let first = link.next_unasked(Duration::ZERO).unwrap().unwrap();
        assert_eq!(first[0], cmd::STROKE);
    }

    #[test]
    fn a_status_is_an_error_and_silence_a_timeout() {
        let port = FakePort::new(|request| {
            if request[0] == cmd::DICT_STATUS {
                vec![short_answer(request[0], status::UNSUPPORTED, 0, request[1])]
            } else {
                Vec::new()
            }
        });
        let mut link = Link::new(port);
        let id = link.id();
        assert!(matches!(
            link.request(&wire::dict_status(id, 0)),
            Err(LinkError::Status(status::UNSUPPORTED, 0))
        ));
        assert!(matches!(
            link.exchange(&wire::heartbeat(), Duration::from_millis(20)),
            Err(LinkError::Timeout)
        ));
    }

    #[test]
    fn ids_skip_zero() {
        let mut link = Link::new(FakePort::new(|_| Vec::new()));
        link.next_id = 255;
        assert_eq!(link.id(), 255);
        assert_eq!(link.id(), 1);
    }
}
