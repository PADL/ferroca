#!/usr/bin/env python3
"""As streams.py does, connects the streams of three of the device, built for Linux, whose sample rates it has
OCA and AVDECC change:

    unshare -rn test/rate.py /tmp/ferroca-avb-linux

A device's clock has a rate, and so has each stream of sound, which is only sent and played while the two are the
same. The input goes with the clock, but can have another rate while none of its channels is mapped to what is
played. The third's CRF stream is always of a 48 kHz clock, which the others make 96 kHz of.
"""

import os, sys, tempfile, time

import streams
import audio, gptp, network, two_devices  # which `streams` knows where to find
from avdecc import BY_GPTP, FORMATS, IN_ORDER, STREAM_INPUT, STREAM_IS_RUNNING, STREAM_OUTPUT, Controller
from streams import CLOCK, FAST_BY, SOUND
from two_devices import (GAPS, INTERRUPTED, INVALID_REQUEST, LOCKED, OK, OUT_OF_RANGE, READY, RECEIVED, RUNNING, UNLOCKED,
                         UNSUPPORTED, check, soon)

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


def plays_silence(device):
    start = device.size()
    time.sleep(0.5)
    runs = device.played(start)
    return len(runs) == 1 and runs[0][0] == "silence"


def try_clock(one, two, avdecc):
    """Changes the first's clock while both are sending each other sound."""
    check("it has the first of its rates", (one.rate(), one.rates()) == (48000, [48000, 96000]), (one.rate(), one.rates()))
    check("as its streams have", one.modes() == (48000, 48000), one.modes())
    for device, other in (one, two), (two, one):
        device.bind(SOUND, other)
    for device in one, two:
        check(f"sound comes to device {device.number}", soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
    status = one.set_rate(44100)
    check("the clock cannot have 44.1 kHz", status == OUT_OF_RANGE, status)

    answer = one.set_rate(96000), avdecc.set_rate(96000)
    check("nor any other while its input is connected", answer == (INVALID_REQUEST, (STREAM_IS_RUNNING, 48000)), answer)
    check("which plays on", one.has_state(RUNNING, SOUND) and one.input(SOUND)[UNLOCKED] == 0, one.input(SOUND))
    one.unbind(SOUND)
    check("then it can have 96 kHz, though somebody listens", (one.set_rate(96000), one.rate()) == (OK, 96000), one.rate())
    check("which the input has too, and the output does not", one.modes() == (96000, 48000), one.modes())
    check("and nothing is sent", soon(lambda: one.state(1001)[0] == READY), one.state(1001))
    check("which the other hears stop", soon(lambda: two.has_state(READY, SOUND)) and plays_silence(two), two.state(1))
    check("back at 48 kHz", avdecc.set_rate(48000) == (0, 48000) and soon(lambda: one.modes() == (48000, 48000)), one.modes())
    one.bind(SOUND, two)
    for device in one, two:
        check(f"device {device.number} plays again", soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
    time.sleep(0.5)


def try_streams(one, two, controllers):
    """Has both streams, and then the clocks, be at 96 kHz: one by OCA and one by AVDECC."""
    for device in one, two:
        device.unbind(SOUND)
    fast = FORMATS[96000]
    changed = soon(lambda: one.set_mode(1001, 96000) == OK, 8) and soon(
        lambda: controllers[1].set_format(STREAM_OUTPUT, SOUND, fast) == (0, fast), 8)
    check("the outputs can be at 96 kHz once nobody listens", changed and one.modes()[1] == two.modes()[1] == 96000, two.modes())
    one.bind(SOUND, two)
    # until then the bridge remembers how much of the network it had: see `avb_set_stream_rate`
    check("the second's input goes with its clock", two.set_rate(96000) == OK and two.modes() == (96000, 96000), two.modes())
    check("an input at 48 kHz hears that, in time", soon(lambda: one.input(SOUND)[UNSUPPORTED] > 1000, 60), one.input(SOUND))
    check("and counts it as unsupported", not one.has_state(RUNNING, SOUND), one.state(1))
    one.unbind(SOUND)
    answer = controllers[0].unmap(*IN_ORDER), controllers[0].set_format(STREAM_INPUT, SOUND, fast)
    check("the first's can be at 96 kHz by itself if none of it is played", answer == (0, (0, fast)), answer)
    before = one.input(SOUND)
    for device, other in (one, two), (two, one):
        device.bind(SOUND, other)
    check("then it is what was expected", soon(lambda: one.input(SOUND)[RECEIVED] > before[RECEIVED] + 5000, 60)
          and one.input(SOUND)[UNSUPPORTED] == before[UNSUPPORTED], (before, one.input(SOUND)))
    check("but not what the clock is at", one.has_state(READY, SOUND) and plays_silence(one), one.state(1))
    check("nor is the output sent", one.state(1001)[0] == READY, one.state(1001))
    check("so AVDECC sets that", controllers[0].set_rate(96000) == (0, 96000) and one.rate() == 96000, one.rate())
    check("and has it be played", controllers[0].map(*IN_ORDER) == 0 and soon(lambda: one.modes() == (96000, 96000)), one.modes())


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
        controllers = [Controller(device) for device in pair]
        try_clock(one, two, controllers[0])
        try_streams(one, two, controllers)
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
        check("each can go by gPTP instead", [controller.set_clock_source(BY_GPTP) for controller in controllers] == [0, 0])
        time.sleep(1)
        streams.check_plays(pair, 6, 0, "by gPTP", 96000)
        for device in pair:
            check("though the clock still comes", device.has_state(RUNNING, CLOCK), device.state(2))
        for device in pair:
            device.check_launches()
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
