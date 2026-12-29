//! The board's own keyboard, grabbed while a lookup or add window of keymux's is open.
//!
//! keymux never grabs a board that runs its own keymap (`docs/board-sync.md`, back-off), and its
//! windows take no keyboard focus, so what is typed on the board would go to the application.
//! While one is open its keyboard nodes are grabbed and read here, their keys typed into the
//! window (the board hands its strokes over meanwhile, so it types nothing of its own). The
//! grab is taken and given back only with every key up, so no application is left with a key
//! held down.

use crate::keycode::KeyCode;
use std::os::fd::AsRawFd;
use std::path::Path;
use tracing::warn;

/// One keyboard node of the board.
struct Node {
    device: evdev::Device,
    grabbed: bool,
}

/// The board's keyboard nodes, grabbed once their keys are up.
pub struct Grab {
    nodes: Vec<Node>,
}

impl Grab {
    /// The keyboard nodes of the board at `usb_device` (`/sys/devices/.../3-4`).
    #[must_use]
    pub fn open(usb_device: &Path) -> Self {
        let nodes: Vec<Node> = evdev::enumerate()
            .filter(|(path, device)| {
                super::find::usb_of_event(path).is_some_and(|(usb, ..)| usb == usb_device)
                    && device
                        .supported_keys()
                        .is_some_and(|keys| keys.contains(evdev::Key::KEY_A))
            })
            .filter_map(|(_, device)| {
                nonblocking(&device).then_some(Node {
                    device,
                    grabbed: false,
                })
            })
            .collect();
        if nodes.is_empty() {
            warn!(
                "lykboard: no keyboard node to grab: what is typed on it goes to the application"
            );
        }
        Self { nodes }
    }

    /// Whether any key is down on any node.
    fn held(&self) -> bool {
        self.nodes.iter().any(|node| {
            node.device
                .get_key_state()
                .is_ok_and(|keys| keys.iter().next().is_some())
        })
    }

    /// One round: `want` while the window is open. Keys read while grabbed go to `key`
    /// (`false` once the window is closed: only drained). Returns whether the grab is over:
    /// not wanted and given back.
    pub fn poll(&mut self, want: bool, mut key: impl FnMut(KeyCode, bool)) -> bool {
        let up = !self.held();
        for node in &mut self.nodes {
            // What was typed before the grab reached the application: read and dropped
            let Ok(events) = node.device.fetch_events() else {
                continue;
            };
            let grabbed = node.grabbed;
            for event in events {
                if let evdev::InputEventKind::Key(code) = event.kind() {
                    if grabbed && want {
                        if let Some(code) = KeyCode::from_evdev_code(code.code()) {
                            key(code, event.value() != 0);
                        }
                    }
                }
            }
        }
        if !up {
            return false;
        }
        for node in &mut self.nodes {
            if want && !node.grabbed {
                match node.device.grab() {
                    Ok(()) => node.grabbed = true,
                    Err(e) => warn!("lykboard: cannot grab its keyboard for the window: {e}"),
                }
            } else if !want && node.grabbed && node.device.ungrab().is_ok() {
                node.grabbed = false;
            }
        }
        !want && self.nodes.iter().all(|node| !node.grabbed)
    }
}

fn nonblocking(device: &evdev::Device) -> bool {
    let fd = device.as_raw_fd();
    // SAFETY: `fd` is the device's own, open for the whole call; F_GETFL and F_SETFL take and
    // give only flags
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL, 0);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    }
}
