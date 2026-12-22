#!/usr/bin/env python3
"""Check or set the handheld's clock over the USB serial console.

  tools/clock.py check   # compare device / RTC time with this PC (NTP-synced)
  tools/clock.py sync    # set device + RTC to this PC's time, then check

Opening the port may reset the board; the script waits for it to boot.
"""

import argparse
import glob
import os
import re
import sys
import time

import serial


def default_port():
    if env := os.environ.get("ESPFLASH_PORT"):
        return env
    matches = sorted(glob.glob("/dev/serial/by-id/usb-Espressif_USB_JTAG_serial_debug_unit_*-if00"))
    return matches[0] if matches else "/dev/ttyACM0"


def open_port(port):
    s = serial.Serial()
    s.port, s.baudrate, s.timeout = port, 115200, 0.1
    s.dtr = False
    s.rts = False
    s.open()
    return s


def read_until(s, pattern, timeout):
    buf, end = "", time.time() + timeout
    while time.time() < end:
        buf += s.read(4096).decode(errors="replace")
        m = re.search(pattern, buf)
        if m:
            return m, buf
    return None, buf


def wait_ready(s):
    # If opening reset the board, wait for boot; otherwise this just times out.
    m, _ = read_until(s, r"launcher up", 6)
    time.sleep(0.3 if m else 0)


def check(s):
    s.reset_input_buffer()
    sent = time.time()
    s.write(b"time\n")
    m, buf = read_until(s, r"console: RTC time Some\((\d+)\)", 3)
    dev = re.search(r"console: device time (\d+) \(trusted=(\w+)\)", buf)
    if not (m and dev):
        print("no answer from the console:\n" + buf[-800:])
        return False
    print(f"device time: {int(dev.group(1)) - sent:+.1f} s vs this PC (trusted={dev.group(2)})")
    print(f"RTC chip:    {int(m.group(1)) - sent:+.1f} s vs this PC  (1 s resolution)")
    return True


def sync(s):
    # Send exactly on a second boundary so the 1 s RTC is as close as possible.
    t = time.time()
    time.sleep(1 - (t % 1))
    unix = int(round(time.time()))
    s.write(f"settime {unix}\n".encode())
    m, buf = read_until(s, r"console: RTC set to (\d+)", 3)
    print("set to", unix, "OK" if m else "FAILED\n" + buf[-800:])
    time.sleep(1.2)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("action", choices=["check", "sync"])
    ap.add_argument("--port", default=default_port())
    args = ap.parse_args()
    s = open_port(args.port)
    wait_ready(s)
    if args.action == "sync":
        sync(s)
    sys.exit(0 if check(s) else 1)


if __name__ == "__main__":
    main()
