#!/usr/bin/env python3
"""As two_devices.py does, tests two of the device that go by the time that ptp4l measures, of a
grandmaster whose time is not TAI, and then of another:

    unshare -rn test/ptp_offset.py target/debug/ferroca-aes67
"""

import array, os, signal, socket, struct, sys, time
from two_devices import *

FIRST, SECOND = -2_000_000 * 10**9, 5_000 * 10**9 + 123_456_789
GRANDMASTERS = b"\x00\x1d\xc1\xff\xfe\x12\x34\x56", b"\x00\x1d\xc1\xff\xfe\x65\x43\x21"


def behind(group, ahead):
    """How far a stream is behind the grandmaster's time, in milliseconds: the median of 200 packets."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind((group, 5004))
        listener.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton(group) + socket.inet_aton("192.0.2.1"))
        listener.settimeout(2)
        found = []
        for _ in range(200):
            timestamp = struct.unpack_from(">I", listener.recv(2000), 4)[0]
            index = (time.time_ns() + ahead) * RATE // 10**9
            found.append(((index - timestamp + 2**31) % 2**32 - 2**31) * 1000 / RATE)
        return sorted(found)[100]


def find_runs(path):
    """What was played, as lengths of silence and of samples in order, whichever they begin with."""
    samples = array.array("i")
    with open(path, "rb") as file:
        samples.frombytes(file.read())
    runs, index = [], None
    for frame in zip(*[iter(samples)] * CHANNELS):
        if not any(frame):
            kind, index = "silence", None
        else:
            index = frame[0] >> 12 if index is None else index + 1
            kind = "right"
            if any(value != expected(index, channel) for channel, value in enumerate(frame)):
                kind, index = "wrong", None
        if not runs or runs[-1][0] != kind:
            runs.append([kind, 0])
        runs[-1][1] += 1
    return runs


def test(one, two):
    clocks = [Ptp4l(device.ptp4l, GRANDMASTERS[0], device.process.pid) for device in (one, two)]
    for device in (one, two):
        device.connect()
        device.do(OUTPUT, CONNECT)
    check("without a measurement, no grandmaster is named", "localmac" in one.sdp(), one.sdp())
    for clock in clocks:
        clock.ahead = FIRST
    for device in (one, two):
        check(f"device {device.number} has the grandmaster's time", soon(lambda: device.ptp()[0] == SYNCHRONIZED), device.ptp())
        check("and names it", soon(lambda: "00-1D-C1-FF-FE-12-34-56:0" in device.sdp()), device.sdp())
    for device, sender in (one, two), (two, one):
        device.configure(INPUT, sender.sdp())
        device.do(INPUT, CONNECT_AND_START)
    for device in (one, two):
        device.do(OUTPUT, START)
    time.sleep(0.5)
    late = behind(two.group, FIRST)
    check("what is sent is by that time", 0 < late < 10, late)
    time.sleep(2)
    for device in (one, two):
        counters = device.counters()
        check(f"device {device.number} has lost nothing", counters[LOCKED] == 1
              and not any(counters[bad] for bad in (UNLOCKED, INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY)), counters)

    # a little out, as clocks drift, is made up unheard
    for clock in clocks:
        clock.ahead = FIRST + 400_000
    time.sleep(4)

    for clock in clocks:
        clock.ahead, clock.grandmaster = SECOND, GRANDMASTERS[1]
    check("another grandmaster is followed", soon(lambda: all("65-43-21" in device.sdp() for device in (one, two))), one.sdp())
    time.sleep(1.5)
    late = behind(two.group, SECOND)
    check("and what is sent is by its time", 0 < late < 10, late)
    counters = one.counters()
    time.sleep(2)
    check("nor is anything then late", one.counters()[LATE] == counters[LATE], one.counters())

    # one gap, for the second grandmaster, for which the two devices need not have been told at once
    for device in (one, two):
        device.process.send_signal(signal.SIGTERM)
        check(f"device {device.number} ends", device.process.wait(5) == 0)
        runs = find_runs(device.recording)
        shape = ", ".join(f"{length / RATE:.3f} s {kind}" for kind, length in runs)
        played = [length / RATE for kind, length in runs if kind == "right" and length > RATE]
        check(f"device {device.number} played before and after that without a break", len(played) == 2 and played[0] > 5 and played[1] > 2.5, shape)
        print("    ", shape)


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1]), test, ("--ptp-offset",)))
