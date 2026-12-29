#!/usr/bin/env python3
"""Whether the device, built for Linux, keeps to a PTP grandmaster over UDP:

    west build -b native_sim/native/64 -d /tmp/ferroca-aes67-linux <this example>
    unshare -rn test/ptp.py /tmp/ferroca-aes67-linux
"""

import os, sys, time

sys.path += [os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../aes67/test")]
import network, two_devices
from two_devices import Controller, SYNCHRONIZED, UNSYNCHRONIZED, check, soon

FIRST, SECOND = b"\x00\x1d\xc1\xff\xfe\x12\x34\x56", b"\x00\x1d\xc1\xff\xfe\x65\x43\x21"
PTP = 4099


def ptp(controller):
    return controller.call(PTP, (3, 10), 0)[1].take("B"), controller.call(PTP, (3, 4), 0)[1].blob().decode()


def main(folder):
    network.start()
    grandmaster = network.Grandmaster(FIRST)
    device = network.Device(1, os.path.join(folder, "zephyr/zephyr.exe"))
    try:
        check("it has an address", soon(lambda: any(line.startswith("address") for line in device.log), 15))
        device.wait_until_listening()
        controller = Controller(device.address)
        clock = "ptp=IEEE1588-2008:00-1D-C1-FF-FE-12-34-56:0"
        check("it follows the grandmaster", soon(lambda: ptp(controller) == (SYNCHRONIZED, clock), 30), ptp(controller))
        errors = []
        for _ in range(10):
            time.sleep(1)
            errors.append(device.error())
        check("and keeps its time", all(abs(error) < 200 for error in errors), errors)
        print("     us out:", *errors)

        grandmaster.ahead, grandmaster.identity = 3600 * 10**9, SECOND
        clock = clock.replace("12-34-56", "65-43-21")
        check("it follows another, an hour ahead", soon(lambda: ptp(controller) == (SYNCHRONIZED, clock), 30), ptp(controller))
        out = device.next_error() - 3600 * 10**6
        check("and has its time", abs(out) < 200, out)

        grandmaster.is_silent = True
        check("it says when there is none", soon(lambda: ptp(controller) == (UNSYNCHRONIZED, ""), 15), ptp(controller))
    finally:
        device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
