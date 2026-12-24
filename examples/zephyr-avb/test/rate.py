#!/usr/bin/env python3
"""As streams.py does, connects the streams of three of the device, built for Linux, whose sample rate it has
OCA change:

    unshare -rn test/rate.py /tmp/ferroca-avb-linux

The third's CRF stream is always of a 48 kHz clock, which the others make 96 kHz of.
"""

import os, sys, tempfile, time

import streams
import audio, gptp, network, two_devices  # which `streams` knows where to find
from streams import CLOCK, FAST_BY, SOUND
from two_devices import GAPS, INVALID_REQUEST, LOCKED, OK, OUT_OF_RANGE, RECEIVED, RUNNING, UNSUPPORTED, check, soon

MSRP_TALKER_ADVERTISE = 1


def frame_size(device, stream):
    """What the device last declared to the bridge that a frame of an output has in it."""
    for frame in reversed(device.declared):
        # protocol version, then of the first kind of attribute: its type, its size, the size of the list, and how
        # many streams the first in it is of
        payload = frame[14:]
        at = 1
        while payload[at] != 0:
            kind, size, length = payload[at], payload[at + 1], int.from_bytes(payload[at + 2:at + 4])
            item, end = at + 4, at + 4 + length
            while kind == MSRP_TALKER_ADVERTISE and item + 2 + size <= end - 2:
                count = int.from_bytes(payload[item:item + 2]) & 0x1FFF
                first = payload[item + 2:item + 2 + size]  # its ID, where it goes, its VLAN and then this
                index = stream - int.from_bytes(first[6:8])
                if 0 <= index < count:
                    return int.from_bytes(first[16:18])
                item += 2 + size + (count + 2) // 3
            at = end
    return None


def try_changes(one, two):
    check("it has the first of its rates", (one.rate(), one.rates()) == (48000, [48000, 96000]), (one.rate(), one.rates()))
    one.bind(SOUND, two)
    status = one.set_rate(96000)
    check("the rate cannot be changed while the input is connected", (status, one.rate()) == (INVALID_REQUEST, 48000), status)
    check("sound comes", soon(lambda: one.has_state(RUNNING, SOUND), 8), one.state(1))
    status = two.set_rate(96000)
    check("nor while the output is", (status, two.rate()) == (INVALID_REQUEST, 48000), status)
    one.unbind(SOUND)
    status = one.set_rate(44100)
    check("nor ever to 44.1 kHz", status == OUT_OF_RANGE, status)
    changed = soon(lambda: two.set_rate(96000) == OK, 8)
    check("the talker can have 96 kHz once nobody listens", changed and two.rate() == 96000, two.rate())
    one.bind(SOUND, two)
    # until then the bridge remembers how much of the network it had: see `avb_set_rate`
    check("a listener at 48 kHz hears it, in time", soon(lambda: one.input(SOUND)[RECEIVED] > 5000, 60), one.input(SOUND))
    check("but counts it as unsupported", one.input(SOUND)[UNSUPPORTED] > 1000 and not one.has_state(RUNNING, SOUND), one.input(SOUND))
    one.unbind(SOUND)
    check("and can have 96 kHz too", (one.set_rate(96000), one.rate()) == (OK, 96000), one.rate())


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    network.start()
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    one, two, three = devices = [streams.Device(number, program) for number in (1, 2, 3)]
    pair = one, two
    network.run("ip link set zeth3 nomaster")
    try:
        streams.Switch(devices)
        streams.FastClock(three, pair)
        for device in devices:
            device.wait_until_listening()
        for device in pair:
            device.connect()
        check("all are synchronized", soon(lambda: all(
            any("time: synchronized" in line for line in list(device.log)) and abs(device.error()) < 200 for device in devices), 15))
        check("the clock's object says so", soon(lambda: one.ptp()[0] == two_devices.SYNCHRONIZED), one.ptp())
        check("and by which grandmaster", one.ptp()[1].startswith("ptp=IEEE802.1AS-2011:"), one.ptp())
        check("a frame has 6 samples of each channel in it", soon(lambda: frame_size(two, SOUND) == 24 + 6 * 8), frame_size(two, SOUND))
        # which goes on through the changes
        for device in pair:
            device.bind(CLOCK, three)
        for device in pair:
            check(f"a clock comes to device {device.number}", soon(lambda: device.has_state(RUNNING, CLOCK), 8), device.state(2))
        try_changes(one, two)
        for device, other in (one, two), (two, one):
            device.bind(SOUND, other)
        for device in pair:
            check(f"sound comes to device {device.number}", soon(lambda: device.has_state(RUNNING, SOUND), 60), device.state(1))
        for device in pair:
            check(f"device {device.number} sends 12 samples of each channel in a frame",
                  soon(lambda: frame_size(device, SOUND) == 24 + 12 * 8), frame_size(device, SOUND))
            check("while a clock's are as they were", frame_size(device, CLOCK) == 28, frame_size(device, CLOCK))
        time.sleep(0.5)
        streams.check_plays(pair, 6, FAST_BY * 1e6, "by the other clock", 96000)
        for device in pair:
            counted = device.input(CLOCK)
            check("which has all come", counted[LOCKED] == 1 and not any(counted[counter] for counter in (GAPS, UNSUPPORTED)), counted)
            device.unbind(CLOCK)
        time.sleep(1)
        streams.check_plays(pair, 6, 0, "by gPTP", 96000)
        for device in pair:
            device.check_launches()
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
