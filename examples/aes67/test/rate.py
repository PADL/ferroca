#!/usr/bin/env python3
"""As two_devices.py does, tests two of the device, whose sample rate it has OCA change and change back:

    unshare -rn test/rate.py target/debug/ferroca-aes67
"""

import os, sys, time
from two_devices import *


def try_changes(one, two):
    """What is refused, and what changes when it is not."""
    check("it has the first of its rates", (one.rate(), one.rates()) == (48000, [48000, 96000]), (one.rate(), one.rates()))
    two.do(OUTPUT, CONNECT)
    slow = two.sdp()
    two.do(OUTPUT, DISCONNECT)
    check("an input can be ready", one.configure(INPUT, slow) == OK)
    for endpoint in INPUT, OUTPUT:
        one.do(endpoint, CONNECT)
        status = one.set_rate(96000)
        check(f"while endpoint {endpoint} is connected the rate cannot be changed", (status, one.rate()) == (INVALID_REQUEST, 48000), status)
        one.do(endpoint, DISCONNECT)
    for what, rate, source, expected in (("44.1 kHz", 44100, PTP, OUT_OF_RANGE), ("192 kHz", 192000, PTP, OUT_OF_RANGE),
                                         ("another source", 96000, STREAMS, BAD_ONO), ("what it is", 48000, PTP, OK)):
        status = one.set_rate(rate, source)
        check(f"{what} is {'refused' if expected else 'accepted'}", status == expected, status)
    check("and the input is as it was", one.state(INPUT)[0] == READY)
    for device in one, two:
        check(f"device {device.number} can have 96 kHz", (device.set_rate(96000), device.rate()) == (OK, 96000), device.rate())
    check("the input has forgotten a stream of the other rate", one.state(INPUT)[0] == NOT_READY)
    check("and refuses it now", one.configure(INPUT, slow) == PARAMETER_ERROR)


def exchange(devices, rate, seconds):
    """Has each play what the other sends, and looks at every sample."""
    for device in devices:
        device.do(OUTPUT, CONNECT_AND_START)
        sdp = device.sdp()
        check("its SDP says so", f"a=rtpmap:96 L24/{rate}/2\r\n" in sdp and "a=ptime:1\r\n" in sdp and f"c=IN IP4 {device.group}" in sdp, sdp)
    for device, sender in zip(devices, reversed(devices)):
        check(f"device {device.number} accepts that", device.configure(INPUT, sender.sdp()) == OK)
        device.do(INPUT, CONNECT_AND_START)
    time.sleep(0.5)
    before = [(os.path.getsize(device.recording) // 8 * 8, device.counters()) for device in devices]
    time.sleep(seconds)
    for device, (start, counted) in zip(devices, before):
        played, last = read_runs(device.recording, start)
        behind = (time.clock_gettime_ns(time.CLOCK_TAI) * rate // 10**9 - last) % 2**20 * 1000 / rate
        check(f"device {device.number} played every sample in its place", len(played) == 1 and played[0][0] == "sound"
              and played[0][1] > (seconds - 0.1) * rate, played[:20])
        check("when it should", LINK_OFFSET <= behind < LINK_OFFSET + 500, behind)  # reading them takes a while
        now = device.counters()
        check("having missed nothing", now[RECEIVED] - counted[RECEIVED] > 950 * seconds and not any(
            now[bad] for bad in (INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY)), now)
    for device in devices:
        device.do(INPUT, STOP_AND_DISCONNECT)
        device.do(OUTPUT, STOP_AND_DISCONNECT)


def test(one, two):
    for device in one, two:
        device.connect()
    try_changes(one, two)
    exchange((one, two), 96000, 4)
    for device in one, two:
        check(f"device {device.number} can have 48 kHz again", (device.set_rate(48000), device.rate()) == (OK, 48000), device.rate())
    exchange((one, two), 48000, 4)


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1]), test))
