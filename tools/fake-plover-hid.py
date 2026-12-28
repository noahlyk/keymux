#!/usr/bin/env python3
"""A fake Plover HID steno machine, through the kernel's uhid: for trying keymux's Plover HID
input with no machine at hand.

    tools/fake-plover-hid.py KAT TKOG       # strike KAT, then TKOG, then go away

It makes a HID device with the protocol's descriptor (usage page 0xFF50, usage 0x4C56), waits
--wait seconds (time to open its hidraw node), strikes each stroke key by key (each key down in
its own report, then every key up at once), and removes the device. Strokes are Plover notation
on Plover's 23 keys, plus `*`; the S key is sent as S1-, the star as *1, the number key as #1.

Needs write access to /dev/uhid (the input group, or root). The hidraw node the kernel makes is
root's alone unless a udev rule says otherwise: keymux's daemon runs as root and reads it as it
is; a test run as a user needs `sudo chmod a+r /dev/hidrawN` on it.
"""

import argparse
import os
import struct
import sys
import time

UHID_DESTROY = 1
UHID_CREATE2 = 11
UHID_INPUT2 = 12
BUS_USB = 0x03
# The size of struct uhid_event: the type, then the largest request (uhid_create2_req)
EVENT_SIZE = 4 + 128 + 64 + 64 + 2 + 2 + 4 + 4 + 4 + 4 + 4096

DESCRIPTOR = bytes(
    [0x06, 0x50, 0xFF, 0x0A, 0x56, 0x4C, 0xA1, 0x02, 0x85, 0x50, 0x25, 0x01, 0x75, 0x01,
     0x95, 0x40, 0x05, 0x0A, 0x19, 0x00, 0x29, 0x3F, 0x81, 0x02, 0xC0]
)

KEY_NAMES = (
    "S1- T- K- P- W- H- R- A- O- *1 -E -U -F -R -P -B -L -G -T -S -D -Z #1 "
    "S2- *2 *3 *4 #2 #3 #4 #5 #6 #7 #8 #9 #A #B #C"
).split() + [f"X{i}" for i in range(1, 27)]

LEFT = "STKPWHR"
RIGHT = "FRPBLGTSDZ"


def keys_of(stroke):
    """Plover notation to protocol key names, in stroke order."""
    keys = []
    right = False
    for ch in stroke:
        if ch == "#":
            keys.append("#1")
        elif ch == "-":
            right = True
        elif ch in "AO*EU":
            keys.append({"A": "A-", "O": "O-", "*": "*1", "E": "-E", "U": "-U"}[ch])
            right = True
        elif not right and ch in LEFT:
            keys.append("S1-" if ch == "S" else ch + "-")
        elif ch in RIGHT:
            keys.append("-" + ch)
            right = True
        else:
            sys.exit(f"cannot read stroke {stroke!r} at {ch!r}")
    return keys


def report(keys):
    """The report with `keys` down: key i is bit 63 - i of the big-endian bitmap."""
    bits = 0
    for key in keys:
        bits |= 1 << (63 - KEY_NAMES.index(key))
    return bytes([0x50]) + bits.to_bytes(8, "big")


def event(kind, payload):
    data = struct.pack("<I", kind) + payload
    return data + bytes(EVENT_SIZE - len(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("strokes", nargs="+", help="strokes in Plover notation, e.g. KAT")
    parser.add_argument("--wait", type=float, default=3.0, help="seconds before the first stroke")
    parser.add_argument("--gap", type=float, default=0.05, help="seconds between reports")
    args = parser.parse_args()
    strokes = [(stroke, keys_of(stroke)) for stroke in args.strokes]

    fd = os.open("/dev/uhid", os.O_RDWR | os.O_CLOEXEC)
    name = b"keymux fake Plover HID"
    create = struct.pack(
        "<128s64s64sHHIIII4096s",
        name, b"keymux-fake", b"", len(DESCRIPTOR), BUS_USB, 0x1209, 0x0001, 1, 0, DESCRIPTOR,
    )
    os.write(fd, event(UHID_CREATE2, create))
    try:
        print(f"created {name.decode()}; striking in {args.wait} s", flush=True)
        time.sleep(args.wait)
        for stroke, keys in strokes:
            for n in range(1, len(keys) + 1):
                r = report(keys[:n])
                os.write(fd, event(UHID_INPUT2, struct.pack("<H", len(r)) + r))
                time.sleep(args.gap)
            r = report([])
            os.write(fd, event(UHID_INPUT2, struct.pack("<H", len(r)) + r))
            print(f"struck {stroke} ({' '.join(keys)})", flush=True)
            time.sleep(args.gap * 4)
        time.sleep(0.5)
    finally:
        os.write(fd, event(UHID_DESTROY, b""))
        os.close(fd)


if __name__ == "__main__":
    main()
