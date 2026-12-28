//! Finding lykboards in sysfs.
//!
//! The vendor interface's hidraw node of every `1209:0001` device, and which USB device an
//! input event node belongs to (so the daemon can leave a backed-off board's keyboard alone).

use std::path::{Path, PathBuf};

/// pid.codes' vendor id and the lykboard app's product id.
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;
/// The USB interface of the vendor HID channel.
pub const VENDOR_INTERFACE: u8 = 2;

/// A lykboard's vendor interface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardNode {
    /// `/dev/hidrawN`
    pub node: PathBuf,
    /// The USB device in sysfs (`/sys/devices/.../3-4`): the same for all of its interfaces
    pub usb_device: PathBuf,
    /// Its USB serial number (empty when it has none)
    pub serial: String,
}

/// The USB device a sysfs device dir belongs to: the nearest dir above (or at) `start` with an
/// `idVendor` file. With its vendor, product and serial.
#[must_use]
pub fn usb_device_above(start: &Path) -> Option<(PathBuf, u16, u16, String)> {
    let mut at = Some(start);
    while let Some(dir) = at {
        let vendor = std::fs::read_to_string(dir.join("idVendor"));
        if let Ok(vendor) = vendor {
            let product = std::fs::read_to_string(dir.join("idProduct")).ok()?;
            let serial = std::fs::read_to_string(dir.join("serial")).unwrap_or_default();
            return Some((
                dir.to_path_buf(),
                u16::from_str_radix(vendor.trim(), 16).ok()?,
                u16::from_str_radix(product.trim(), 16).ok()?,
                serial.trim().to_string(),
            ));
        }
        at = dir.parent();
    }
    None
}

/// Every lykboard vendor interface under `sys_class_hidraw` (`/sys/class/hidraw`), nodes named
/// under `dev`, in node order.
#[must_use]
pub fn boards_in(sys_class_hidraw: &Path, dev: &Path) -> Vec<BoardNode> {
    let Ok(entries) = std::fs::read_dir(sys_class_hidraw) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries.flatten().map(|e| e.file_name()).collect();
    names.sort();
    let mut found = Vec::new();
    for name in names {
        let Ok(hid) = std::fs::canonicalize(sys_class_hidraw.join(&name).join("device")) else {
            continue;
        };
        // The HID device sits in its USB interface's dir
        let Some(interface) = hid.parent() else {
            continue;
        };
        let number = std::fs::read_to_string(interface.join("bInterfaceNumber"))
            .ok()
            .and_then(|n| u8::from_str_radix(n.trim(), 16).ok());
        if number != Some(VENDOR_INTERFACE) {
            continue;
        }
        let Some((usb_device, vendor, product, serial)) = usb_device_above(interface) else {
            continue;
        };
        if (vendor, product) != (VID, PID) {
            continue;
        }
        found.push(BoardNode {
            node: dev.join(&name),
            usb_device,
            serial,
        });
    }
    found
}

/// [`boards_in`] on the real sysfs.
#[must_use]
pub fn boards() -> Vec<BoardNode> {
    boards_in(Path::new("/sys/class/hidraw"), Path::new("/dev"))
}

/// The USB device (sysfs dir) and serial of an input event node (`/dev/input/event7`), if it
/// is on USB, looked up under `sys_class_input` (`/sys/class/input`).
#[must_use]
pub fn usb_of_event_in(
    sys_class_input: &Path,
    event: &Path,
) -> Option<(PathBuf, u16, u16, String)> {
    let name = event.file_name()?;
    let device = std::fs::canonicalize(sys_class_input.join(name).join("device")).ok()?;
    usb_device_above(&device)
}

/// The Plover HID node of the lykboard at `usb_device` among `sys_class_hidraw`'s nodes (named
/// under `dev`): its own interface, never another device's Plover HID machine.
#[must_use]
pub fn plover_node_in(
    sys_class_hidraw: &Path,
    dev: &Path,
    usb_device: &Path,
) -> Option<crate::plover_hid::Found> {
    crate::plover_hid::find_in(sys_class_hidraw, dev)
        .into_iter()
        .find(|found| {
            found
                .node
                .file_name()
                .and_then(|name| {
                    std::fs::canonicalize(sys_class_hidraw.join(name).join("device")).ok()
                })
                .and_then(|dir| usb_device_above(&dir))
                .is_some_and(|(usb, ..)| usb == usb_device)
        })
}

/// [`usb_of_event_in`] on the real sysfs.
#[must_use]
pub fn usb_of_event(event: &Path) -> Option<(PathBuf, u16, u16, String)> {
    usb_of_event_in(Path::new("/sys/class/input"), event)
}

#[cfg(test)]
pub mod fake_sys {
    //! A sysfs tree with one lykboard (keyboard, vendor interface, Plover HID) and another
    //! keyboard.

    use std::path::{Path, PathBuf};

    /// The Plover HID report descriptor (dnaq/plover-machine-hid's README).
    const PLOVER_DESCRIPTOR: &[u8] = &[
        0x06, 0x50, 0xFF, 0x0A, 0x56, 0x4C, 0xA1, 0x02, 0x85, 0x50, 0x25, 0x01, 0x75, 0x01, 0x95,
        0x40, 0x05, 0x0A, 0x19, 0x00, 0x29, 0x3F, 0x81, 0x02, 0xC0,
    ];

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// `(sys/class/hidraw, sys/class/input)` under `root`.
    pub fn build(root: &Path, serial: &str) -> (PathBuf, PathBuf) {
        let usb = root.join("devices/usb3/3-4");
        write(&usb.join("idVendor"), "1209\n");
        write(&usb.join("idProduct"), "0001\n");
        write(&usb.join("serial"), &format!("{serial}\n"));
        let other = root.join("devices/usb3/3-5");
        write(&other.join("idVendor"), "046d\n");
        write(&other.join("idProduct"), "c31c\n");
        let hidraw = root.join("class/hidraw");
        let input = root.join("class/input");
        std::fs::create_dir_all(&hidraw).unwrap();
        std::fs::create_dir_all(&input).unwrap();
        for (usb, interface, node, event) in [
            (&usb, 0u8, "hidraw3", Some("event20")),
            (&usb, 2, "hidraw4", None),
            (&usb, 7, "hidraw5", None),
            (&other, 2, "hidraw6", Some("event21")),
            (&other, 3, "hidraw7", None),
        ] {
            let iface = usb.join(format!("3-4:1.{interface}"));
            write(
                &iface.join("bInterfaceNumber"),
                &format!("{interface:02x}\n"),
            );
            let hid = iface.join(format!("0003:1209:0001.000{interface}"));
            std::fs::create_dir_all(&hid).unwrap();
            // The lykboard's interface 7 and the other device's 3 speak Plover HID
            if interface == 7 || interface == 3 {
                std::fs::write(hid.join("report_descriptor"), PLOVER_DESCRIPTOR).unwrap();
            }
            std::fs::create_dir_all(hidraw.join(node)).unwrap();
            std::os::unix::fs::symlink(&hid, hidraw.join(node).join("device")).unwrap();
            if let Some(event) = event {
                let dev = hid.join("input/input9").join(event);
                std::fs::create_dir_all(&dev).unwrap();
                std::fs::create_dir_all(input.join(event)).unwrap();
                std::os::unix::fs::symlink(
                    hid.join("input/input9"),
                    input.join(event).join("device"),
                )
                .unwrap();
            }
        }
        (hidraw, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn the_vendor_interface_of_a_lykboard_is_found_with_its_serial() {
        let dir = TestDir::new("keymux-lykboard-find");
        let (hidraw, _) = fake_sys::build(&dir, "0.9.1");
        let found = boards_in(&hidraw, Path::new("/dev"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].node, PathBuf::from("/dev/hidraw4"));
        assert_eq!(found[0].serial, "0.9.1");
        assert!(found[0].usb_device.ends_with("devices/usb3/3-4"));
        assert_eq!(boards_in(Path::new("/nonexistent"), Path::new("/dev")), []);
    }

    #[test]
    fn a_boards_own_plover_hid_node_is_found_and_no_other_devices() {
        let dir = TestDir::new("keymux-lykboard-plover-node");
        let (hidraw, _) = fake_sys::build(&dir, "S1");
        let board = std::fs::canonicalize(dir.join("devices/usb3/3-4")).unwrap();
        let other = std::fs::canonicalize(dir.join("devices/usb3/3-5")).unwrap();
        let found = plover_node_in(&hidraw, Path::new("/dev"), &board).unwrap();
        assert_eq!(found.node, PathBuf::from("/dev/hidraw5"));
        // Another device's Plover HID machine is never read as a board's mirror (it stays the
        // daemon's own Plover HID machines', as ever), and a device with none has none
        assert_ne!(
            plover_node_in(&hidraw, Path::new("/dev"), &other).map(|f| f.node),
            Some(PathBuf::from("/dev/hidraw5"))
        );
        assert!(plover_node_in(&hidraw, Path::new("/dev"), Path::new("/nowhere")).is_none());
        assert_eq!(
            crate::plover_hid::find_in(&hidraw, Path::new("/dev")).len(),
            2
        );
    }

    #[test]
    fn an_event_node_leads_to_its_usb_device() {
        let dir = TestDir::new("keymux-lykboard-event");
        let (_, input) = fake_sys::build(&dir, "S1");
        let (usb, vendor, product, serial) =
            usb_of_event_in(&input, Path::new("/dev/input/event20")).unwrap();
        assert!(usb.ends_with("devices/usb3/3-4"));
        assert_eq!((vendor, product, serial.as_str()), (VID, PID, "S1"));
        let (_, vendor, _, _) = usb_of_event_in(&input, Path::new("/dev/input/event21")).unwrap();
        assert_eq!(vendor, 0x046d);
        assert!(usb_of_event_in(&input, Path::new("/dev/input/event99")).is_none());
    }
}
