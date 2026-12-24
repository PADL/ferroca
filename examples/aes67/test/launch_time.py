#!/usr/bin/env python3
"""As two_devices.py does, tests two of the device that give the system each packet with the time that it
is to go, and looks at when they come:

    unshare -rn test/launch_time.py target/debug/ferroca-aes67

What keeps them until then is Linux's own, `etf`, as no network card is there to do so. It lets each
go a little early, by as much as it is told, or it would throw away those that it was late for.
"""

import os, socket, struct, subprocess, sys, time
from two_devices import *

SO_TIMESTAMPNS = 35
LEAD, EARLY_BY = 3000, 300  # us


def keep_packets(device, interface):
    """As README.md has it."""
    for command in (f"tc qdisc replace dev {interface} root handle 1: prio bands 2 priomap 1 1 1 1 1 0 1 1 1 1 1 1 1 1 1 1",
                    f"tc qdisc replace dev {interface} parent 1:1 etf clockid CLOCK_TAI delta {EARLY_BY * 1000}"):
        subprocess.run(device.inside + command.split(), check=True)


def lateness(group, count=2000):
    """How long after the last of its samples' times each of a stream's packets comes, in us, and how many are missing."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.setsockopt(socket.SOL_SOCKET, SO_TIMESTAMPNS, 1)
        listener.bind((group, 5004))
        listener.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton(group) + socket.inet_aton("192.0.2.1"))
        listener.settimeout(2)
        ahead = round(time.clock_gettime(time.CLOCK_TAI) - time.time()) * 10**9
        found, missing, last = [], 0, None
        for _ in range(count):
            packet, extra, _, _ = listener.recvmsg(2000, 64)
            seconds, ns = struct.unpack("qq", extra[0][2])
            at = seconds * 10**9 + ns + ahead
            sequence, timestamp = struct.unpack_from(">HI", packet, 2)
            missing += last is not None and sequence != last + 1 & 0xFFFF
            last = sequence
            near = at * RATE // 10**9
            index = near - (near - timestamp - RATE // 1000 + 1 + 2**31) % 2**32 + 2**31
            found.append((at - index * 10**9 / RATE) / 1000)
        return sorted(found), missing


def test(one, two):
    for device, interface in (one, "cable1"), (two, "cable2"):
        keep_packets(device, interface)
        device.connect()
    for device in (one, two):
        device.do(OUTPUT, CONNECT)
    for device, sender in (one, two), (two, one):
        device.configure(INPUT, sender.sdp())
        device.do(INPUT, CONNECT_AND_START)
    for device in (one, two):
        device.do(OUTPUT, START)
    time.sleep(0.5)
    late, missing = lateness(two.group)
    least, middle, nearly_most = late[0], late[len(late) // 2], late[len(late) * 99 // 100]
    print(f"     packets come {least:.0f} us from when they are to go, or {middle:.0f}, or for 1 in 100, {nearly_most:.0f} or more")
    check("no packet goes before it may", least > -EARLY_BY - 1, least)
    # without this it is up to 1000, as that is how often they are made
    check("and they go then", middle < 100 - EARLY_BY and nearly_most < 500 - EARLY_BY, (middle, nearly_most))
    check("every one", not missing, missing)
    time.sleep(3)
    for device in (one, two):
        counters = device.counters()
        check(f"device {device.number} has lost nothing", counters[LOCKED] == 1 and counters[RECEIVED] > 4000
              and not any(counters[bad] for bad in (UNLOCKED, INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY)), counters)
    for device in (one, two):
        runs = device.close()
        check(f"device {device.number} played it unbroken", [kind for kind, _, _ in runs if kind != "silence"] == ["right"],
              [(kind, length) for kind, _, length in runs])


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1]), test, ("--launch-lead", str(LEAD))))
