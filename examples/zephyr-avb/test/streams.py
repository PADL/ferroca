#!/usr/bin/env python3
"""Connects the streams of three of the device, built for Linux, and checks what each one plays:

    west build -b native_sim/native/64 -d /tmp/ferroca-avb-linux <this example>
    unshare -rn test/streams.py /tmp/ferroca-avb-linux

If it was built with the examples' module's test/simulated/launch.conf, it also checks launch times.

They are on a switch that has a gPTP grandmaster, and the first two send each other sound. They go by
its clock, and then by the third's, as its CRF stream has it. That is made to say here that the clock
is fast. The samples that they send say which they are, so one that is lost or repeated shows.
"""

import os, select, socket, struct, sys, tempfile, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path += [os.path.join(HERE, folder) for folder in ("../../aes67/test", "../../zephyr-aes67/test")]
import audio, gptp, network, two_devices
from two_devices import (EARLY, GAPS, INTERRUPTED, LATE, LOCKED, NOT_READY, OK, RATE, READY, RECEIVED, RUNNING,
                         UNLOCKED, UNSUPPORTED, Controller, check, soon)

SESSIONS = 4098
SOUND, CLOCK = 0, 1  # the devices' streams, each way
SENT = 5
FAST_BY = 80e-6
OFFSET = 50_000_000  # ns: CONFIG_FERROCA_PRESENTATION_OFFSET_US
MSRP, AAF, CRF = 0x22EA, 2, 4
SOL_PACKET, PACKET_AUXDATA = 263, 8


class Device(network.Device):
    size, played = audio.Device.size, audio.Device.played
    state, counters, ptp = two_devices.Device.state, two_devices.Device.counters, two_devices.Device.ptp
    rate, rates, set_rate = two_devices.Device.rate, two_devices.Device.rates, two_devices.Device.set_rate
    time_source = 4100

    def __init__(self, number, program):
        self.recording = f"ferroca-0{number}.raw"
        open(self.recording, "w").close()
        # it tells the time by this machine's clock, which its own keeps to by jumps that are this long
        super().__init__(number, program, "-rt-period=0.0001")
        self.port = gptp.Neighbour(number)
        self.declared = []  # MSRP's frames

    def connect(self):
        # it listens before it has an address
        def is_connected():
            try:
                self.controller = Controller(self.address)
            except OSError:
                return False
            return True
        assert soon(is_connected, 15), "it does not answer"

    def modes(self):
        """The rates of the streams of sound: the input's and the output's."""
        rates = []
        for endpoint in 1, 1001:
            reader = self.controller.call(4097, (3, 22), 1, struct.pack(">I", endpoint))[1]
            reader.take("I")
            reader.blob()
            reader.take("B")
            reader.blob()
            for _ in range(2):  # networks, and modes that it can have
                for _ in range(reader.take("H")):
                    reader.take("H")
            reader.take("IB")
            for _ in range(reader.take("H")):
                reader.take("HBH")
            reader.take("fB")
            reader.blob()
            rates.append(reader.take("f"))
        return tuple(rates)

    def set_mode(self, endpoint, rate, channels=2):
        mode = struct.pack(">BH9sfHf", 2, 9, b"audio/L32", rate, channels, 125e-6)
        return self.controller.call(4097, (3, 29), 2, struct.pack(">I", endpoint) + mode)[0]

    def try_to_bind(self, stream, other):
        session = stream + 1
        talker = struct.pack(">HQH", 10, other.port.entity, stream)
        return self.controller.call(SESSIONS, (3, 14), 4, struct.pack(">III", session, 1, session) + talker)[0]

    def bind(self, stream, other):
        """Connects an input to the same of another's outputs, over OCA."""
        session = stream + 1
        configured = self.try_to_bind(stream, other)
        started = self.controller.call(SESSIONS, (3, 8), 2, struct.pack(">IB", session, 1))[0]
        check(f"device {self.number}'s input {session} can be connected to device {other.number}",
              (configured, started) == (OK, OK), (configured, started))

    def unbind(self, stream):
        status = self.controller.call(SESSIONS, (3, 7), 1, struct.pack(">I", stream + 1))[0]
        check(f"device {self.number}'s input {stream + 1} can be disconnected", status == OK, status)

    def has_state(self, state, *streams):
        return all(self.state(stream + 1)[0] == state for stream in streams)

    def input(self, stream):
        return self.counters(stream + 1)

    def output(self, stream):
        return self.counters(1001 + stream)


class Switch(threading.Thread):
    """Does gPTP on each port, and passes on what Linux's bridge, which has the first two, does not."""

    def __init__(self, devices):
        super().__init__(daemon=True)
        self.devices = devices
        self.start()

    def run(self):
        ports = {device.port.socket: device.port for device in self.devices}
        declared = {device.port: device.declared for device in self.devices}
        following, count = time.monotonic(), 0
        while True:
            for item in select.select(ports, [], [], max(0, following - time.monotonic()))[0]:
                port = ports[item]
                frame, received = gptp.receive(item)
                if frame is None:
                    continue
                kind = int.from_bytes(frame[12:14])
                if kind == gptp.GPTP:
                    port.receive_gptp(frame, received)
                    continue
                if kind == MSRP:
                    declared[port].append(frame)
                for other in ports.values():
                    if other is not port and (kind == MSRP or 3 in (port.number, other.number)):
                        other.socket.send(frame)
            if time.monotonic() >= following:
                following += 0.125
                for port in ports.values():
                    port.every_eighth(count)
                count += 1


class FastClock(threading.Thread):
    """Passes on the third device's CRF stream, whose clock it has be fast."""

    def __init__(self, source, others):
        super().__init__(daemon=True)
        self.source, self.others = gptp.listen(source.port.name, True), [device.port for device in others]
        self.is_silent, self.since, self.sent = False, None, 0
        self.start()

    def run(self):
        while True:
            frame, _ = gptp.receive(self.source)
            if frame is None or frame[14] != CRF or self.is_silent:
                continue
            # past the header, which its tag has been taken from
            time, = struct.unpack_from(">Q", frame, 14 + 20)
            self.since = self.since or time
            time = self.since + round((time - self.since) / (1 + FAST_BY))
            frame = frame[:12] + bytes.fromhex("81006002") + frame[12:34] + struct.pack(">Q", time)
            for port in self.others:
                port.socket.send(frame)
            self.sent += 1


def watch(device, seconds, rate):
    """What it sends as sound: how fast the clock is that it goes by, and how long before they are to be played its
    frames are seen, in ms, and how long after each other, in us."""
    listener = gptp.listen(device.port.name, True)
    listener.settimeout(1)
    last, passed, ahead, gaps, until = None, [0, 0], [], [], time.monotonic() + seconds
    try:
        while time.monotonic() < until:
            frame, received = gptp.receive(listener)
            if frame is None or frame[14] != AAF:
                continue
            at, = struct.unpack_from(">I", frame, 14 + 12)
            index = int.from_bytes(frame[38:42]) >> 12
            if last:
                # there are few enough bits of each for them to begin again
                passed[0] += (at - last[0]) % 2**32
                passed[1] += (index - last[1]) % 2**20
                gaps.append((received - last[2]) / 1000)
            last = at, index, received
            ahead.append(((at - received + 2**31) % 2**32 - 2**31) / 1e6)
    except TimeoutError:
        return None, ahead, gaps
    finally:
        listener.close()
    return (passed[1] / rate * 1e9 / passed[0] - 1) * 1e6, ahead, gaps


def tag(device):
    """What the frames that it sends have in their VLAN tags, and where they go to."""
    listener = gptp.listen(device.port.name, True)
    listener.setsockopt(SOL_PACKET, PACKET_AUXDATA, 1)
    listener.settimeout(1)
    while True:
        frame, extra, _, address = listener.recvmsg(2000, 128)
        if address[2] != socket.PACKET_OUTGOING:
            listener.close()
            data, = [data for level, kind, data in extra if (level, kind) == (SOL_PACKET, PACKET_AUXDATA)]
            return struct.unpack("IIIHHHH", data)[5], frame[:6]


def check_plays(devices, seconds, ppm, what, rate=RATE):
    """Has them play for a while, and be watched meanwhile."""
    before = [device.input(SOUND) for device in devices]
    starts = [device.size() for device in devices]
    fast_by, ahead, gaps = watch(devices[0], seconds, rate)
    check(f"{what}, samples are sent by the clock that they should be", fast_by is not None and abs(fast_by - ppm) < 0.5, fast_by)
    print(f"     it is {fast_by:.2f} ppm fast, and frames go {min(ahead):.1f} to {max(ahead):.1f} ms before their time")
    check("and in time", min(ahead) > 0 and max(ahead) < OFFSET / 1e6, (min(ahead), max(ahead)))
    apart = sum(gap > 50 for gap in gaps) / len(gaps)
    print(f"     {apart:.0%} of them go more than 50 us after the last")
    if devices[0].has_launch_times():
        # when the last of their samples is, to within how far out the clock and this are
        check("none before its launch time", max(ahead) < OFFSET / 1e6 - (rate // 8000 - 1) * 1e3 / rate + 0.02, max(ahead))
        # the simulator's ticks are of 100 us, and without launch times this is an eighth
        check("and they are not sent together", apart > 0.35, apart)
    for device, counted, start in zip(devices, before, starts):
        now = device.input(SOUND)
        check(f"device {device.number} has every frame", now[RECEIVED] - counted[RECEIVED] > 7000 * seconds and all(
            now[counter] == counted[counter] for counter in (UNLOCKED, INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY)), (counted, now))
        audio.is_unbroken(device, seconds - 1, start, rate)


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    network.start()
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    one, two, three = devices = [Device(number, program) for number in (1, 2, 3)]
    pair = one, two
    network.run("ip link set zeth3 nomaster")
    try:
        Switch(devices)
        clock = FastClock(three, pair)
        for device in devices:
            device.wait_until_listening()
        for device in pair:
            device.connect()
        check("all are synchronized", soon(lambda: all(
            any("time: synchronized" in line for line in list(device.log)) and abs(device.error()) < 200 for device in devices), 15))
        check("no stream is sent that nobody has asked for", not one.output(SOUND)[SENT] and one.state(1001)[0] == READY)

        for device, other in (one, two), (two, one):
            check("an input has no stream at first", device.has_state(NOT_READY, SOUND, CLOCK))
            device.bind(SOUND, other)
        for device in pair:
            check(f"sound comes to device {device.number}", soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
            check("and is sent", soon(lambda: device.state(1001)[0] == RUNNING), device.state(1001))
        tci, to = tag(one)
        check("with class A's priority and VLAN", tci == 3 << 13 | 2, hex(tci))
        check("to its own address", to == bytes.fromhex("91e0f000fe02"), to.hex())
        time.sleep(0.5)
        check_plays(pair, 6, 0, "by gPTP")

        for device in pair:
            device.bind(CLOCK, three)
        for device in pair:
            check(f"a clock comes to device {device.number}", soon(lambda: device.has_state(RUNNING, CLOCK), 8), device.state(2))
        time.sleep(3)  # to learn how fast it is
        check_plays(pair, 10, FAST_BY * 1e6, "by the other clock")
        counted = one.input(CLOCK)
        check("which has all come", counted[RECEIVED] > 5000 and not any(
            counted[counter] for counter in (UNLOCKED, GAPS, UNSUPPORTED)), counted)

        clock.is_silent = True
        check("it is noticed when the clock goes silent", soon(lambda: one.has_state(READY, CLOCK) and two.has_state(READY, CLOCK)))
        check("and counted", soon(lambda: one.input(CLOCK)[INTERRUPTED] == 1), one.input(CLOCK))
        check_plays(pair, 5, FAST_BY * 1e6, "still by the other clock")
        clock.is_silent = False
        check("it comes back", soon(lambda: one.has_state(RUNNING, CLOCK) and two.has_state(RUNNING, CLOCK)))
        check("which is counted", soon(lambda: one.input(CLOCK)[LOCKED] == 2), one.input(CLOCK))
        time.sleep(3)
        check_plays(pair, 5, FAST_BY * 1e6, "by the other clock again")

        for device in pair:
            device.unbind(CLOCK)
            check("and has no clock then", device.has_state(NOT_READY, CLOCK))
        time.sleep(1)
        check_plays(pair, 5, 0, "by gPTP once more")

        sent = clock.sent
        time.sleep(0.5)
        check("the clock is no longer sent", soon(lambda: clock.sent == sent) or clock.sent < sent + 100, clock.sent - sent)
        one.unbind(SOUND)
        check("a disconnected input counts no interruption", soon(lambda: one.input(SOUND)[UNLOCKED] == 1)
              and one.input(SOUND)[INTERRUPTED] == 0, one.input(SOUND))
        check("the other stops sending to it", soon(lambda: two.state(1001)[0] == READY, 8), two.state(1001))
        start = one.size()
        time.sleep(1)
        runs = one.played(start)
        check("and it plays silence", len(runs) == 1 and runs[0][0] == "silence", runs[:5])
        check("while the first still sends", one.state(1001)[0] == RUNNING and two.has_state(RUNNING, SOUND))
        for device in pair:
            device.check_launches()
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
