#!/usr/bin/env python3
"""Connects two of the device, built for Linux, with OCA, and checks what each one plays:

    west build -b native_sim/native/64 -d /tmp/ferroca-aes67-linux <this example>
    unshare -rn test/audio.py /tmp/ferroca-aes67-linux

The samples that they send say which they are, so one that is lost, repeated or in the wrong
channel shows.
"""

import array, os, struct, sys, tempfile, time

sys.path += [os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../aes67/test")]
import network, two_devices
from two_devices import (CONNECT_AND_START, EARLY, GAPS, INPUT, LATE, NOT_READY, OK, OUTPUT, RATE, RECEIVED,
                         RUNNING, STOP_AND_DISCONNECT, SYNCHRONIZED, Controller, check, soon)

FIRST, SECOND = b"\x00\x1d\xc1\xff\xfe\x12\x34\x56", b"\x00\x1d\xc1\xff\xfe\x65\x43\x21"
CLOCK = "ptp=IEEE1588-2008:00-1D-C1-FF-FE-12-34-56:0"  # of the first
CHANNELS = 2


class Device(network.Device):
    """With what a controller asks of the Linux one, but for how that is started."""
    configure, apply, do = two_devices.Device.configure, two_devices.Device.apply, two_devices.Device.do
    state, sdp, sources = two_devices.Device.state, two_devices.Device.sdp, two_devices.Device.sources
    counters, ptp = two_devices.Device.counters, two_devices.Device.ptp

    def __init__(self, number, program):
        self.name, self.group = f"ferroca-aes67-0{number}", f"239.69.0.{number}"
        self.recording = f"{self.name}.raw"
        open(self.recording, "w").close()
        super().__init__(number, program)

    def connect(self):
        self.controller = Controller(self.address)

    def size(self):
        return os.path.getsize(self.recording) // (4 * CHANNELS * 48) * 4 * CHANNELS * 48

    def played(self, start):
        """From `start` bytes on, runs of silence, and of samples in order, by how many frames there are in each."""
        samples = array.array("i")
        with open(self.recording, "rb") as file:
            file.seek(start)
            data = file.read()
        samples.frombytes(data[:len(data) // (4 * CHANNELS) * 4 * CHANNELS])
        runs, last = [], None
        for frame in range(len(samples) // CHANNELS):
            values = [value >> 8 & 0xFFFFFF for value in samples[frame * CHANNELS:(frame + 1) * CHANNELS]]
            if not any(values):
                kind, last = "silence", None
            elif [value & 15 for value in values] == list(range(CHANNELS)) and len({value >> 4 for value in values}) == 1:
                index = values[0] >> 4
                kind = "sound" if last is None or index == last + 1 & 0xFFFFF else "jump"
                last = index
            else:
                kind, last = "wrong", None
            if not runs or runs[-1][0] != kind:
                runs.append([kind, 0])
            runs[-1][1] += 1
        return runs


def packets(group, grandmaster, count=500):
    """How long after its first sample's time each of a stream's packets comes, in ms, and which are missing."""
    listener = network.multicast(5004, group)
    listener.settimeout(2)
    delays, missing, last = [], 0, None
    for _ in range(count):
        packet, extra, _, _ = listener.recvmsg(2000, 64)
        seconds, ns = struct.unpack("qq", extra[0][2])
        at = grandmaster.now() - (time.time_ns() - seconds * 10**9 - ns)
        sequence, timestamp = struct.unpack_from(">HI", packet, 2)
        missing += last is not None and sequence != last + 1 & 0xFFFF
        last = sequence
        delays.append(((at * RATE // 10**9 - timestamp + 2**31) % 2**32 - 2**31) * 1000 / RATE)
    listener.close()
    return delays, missing


def is_unbroken(device, seconds, start=0):
    runs = device.played(start)
    sound = [run for run in runs if run[0] != "silence"]
    is_so = len(sound) == 1 and sound[0][0] == "sound" and sound[0][1] > seconds * RATE
    check(f"what device {device.number} played was unbroken", is_so, runs[:20])


def check_follows(device, clock):
    check(f"device {device.number} follows {clock[-10:-2]}", soon(lambda: device.ptp() == (SYNCHRONIZED, clock), 30), device.ptp())


def connect(device, other):
    """Has the first play what the second sends."""
    check(f"device {device.number} hears of the other", soon(lambda: other.name in device.sources(), 5), device.sources())
    check("and accepts its stream", device.configure(INPUT, device.sources()[other.name]) == OK)
    device.do(INPUT, CONNECT_AND_START)
    check("which runs", device.state(INPUT)[0] == RUNNING, device.state(INPUT))


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    network.start()
    grandmaster = network.Grandmaster(FIRST)
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    one, two = devices = [Device(number, program) for number in (1, 2)]
    try:
        for device in devices:
            device.wait_until_listening()
            device.connect()
        for device in devices:
            check_follows(device, CLOCK)
        time.sleep(1)
        for device in devices:
            device.do(OUTPUT, CONNECT_AND_START)
            check("its SDP names the grandmaster", f"ts-refclk:{CLOCK}" in device.sdp(), device.sdp())
        for device, other in (one, two), (two, one):
            connect(device, other)
        for device in devices:
            delays, missing = packets(device.group, grandmaster)
            print(f"     device {device.number} sends each packet {min(delays):.2f} to {max(delays):.2f} ms after its time")
            check("which is when it should", 0.9 < min(delays) and max(delays) < 4 and not missing, missing)
        time.sleep(10)
        for device in devices:
            counted = device.counters()
            check(f"device {device.number} had every packet in time", counted[RECEIVED] > 10000 and
                  not any(counted[counter] for counter in (GAPS, LATE, EARLY)), counted)
            is_unbroken(device, 10)

        # the engine starts again at the new time
        grandmaster.ahead, grandmaster.identity = 3600 * 10**9 + 150 * 10**6, SECOND  # by SENT_EVERY's multiple
        clock = CLOCK.replace("12-34-56", "65-43-21")
        for device in devices:
            check_follows(device, clock)
            check("and its SDP says so", soon(lambda: f"ts-refclk:{clock}" in device.sdp()), device.sdp())
        time.sleep(1)
        before = [device.counters() for device in devices]
        starts = [device.size() for device in devices]
        time.sleep(5)
        for device, counted, start in zip(devices, before, starts):
            now = device.counters()
            check(f"device {device.number} still has every packet in time", now[RECEIVED] > counted[RECEIVED] + 4000 and
                  all(now[counter] == counted[counter] for counter in (GAPS, LATE, EARLY)), (counted, now))
            is_unbroken(device, 4, start)
            delays, _ = packets(device.group, grandmaster)
            check("and sends in time", 0.9 < min(delays) and max(delays) < 4, (min(delays), max(delays)))

        # more than there are buffers for, while streams go on: see CLONE_TIMEOUT in prj.conf
        everyone = network.multicast(9875, "239.255.255.255")
        for _ in range(400):
            everyone.sendto(bytes(300), ("239.255.255.255", 9875))
        time.sleep(1)
        received = [device.counters()[RECEIVED] for device in devices]
        for device, count in zip(devices, received):
            check(f"device {device.number} gets over a burst", soon(lambda: device.counters()[RECEIVED] > count + 1000), device.counters())
            check_follows(device, clock)

        one.do(OUTPUT, STOP_AND_DISCONNECT)
        check("the other device hears that a stream has gone", soon(lambda: one.name not in two.sources()), two.sources())
        check("no SDP forgets the stream", two.configure(INPUT, "") == OK and two.state(INPUT)[0] == NOT_READY)
        for _ in range(20):
            assert one.apply(INPUT, STOP_AND_DISCONNECT) == OK and one.apply(INPUT, CONNECT_AND_START) == OK
        received = one.counters()[RECEIVED]
        check("a stream can be connected again and again", soon(lambda: one.counters()[RECEIVED] > received + 500))
        for device in devices:
            device.check_launches()
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
