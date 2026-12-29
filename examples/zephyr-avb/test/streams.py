#!/usr/bin/env python3
"""Connects the streams of three of the device, built for Linux, and checks what each one plays:

    west build -b native_sim/native/64 -d /tmp/ferroca-avb-linux <this example>
    unshare -rn test/streams.py /tmp/ferroca-avb-linux

If it was built with the examples' module's test/simulated/launch.conf, it also checks launch times.

They are on a switch that has a gPTP grandmaster, and the first two send each other sound. They go by
its clock, and then by the third's, as its CRF stream has it. That is made to say here that the clock
is fast. The samples that they send say which they are, so one that is lost or repeated shows.
"""

import array, os, select, socket, struct, subprocess, sys, tempfile, threading, time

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
        # and what it keeps for its next start is its own
        super().__init__(number, program, "-rt-period=0.0001", f"-flash=ferroca-0{number}.flash")
        self.port = gptp.Neighbour(number)
        self.declared = []  # MSRP's frames

    def restart(self):
        """As if its power had gone and come back."""
        self.stop()
        self.log.clear()
        self.process = subprocess.Popen(self.process.args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.reader = threading.Thread(target=self.read_console, daemon=True)
        self.reader.start()
        self.wait_until_listening()
        self.connect()

    def connect(self):
        # it listens before it has an address
        def is_connected():
            try:
                self.controller = Controller(self.address)
            except OSError:
                return False
            return True
        assert soon(is_connected, 15), "it does not answer"

    def endpoint(self, number):
        """Which of its channels goes to which port, each a pair, and its rate."""
        reader = self.controller.call(4097, (3, 22), 1, struct.pack(">I", number))[1]
        reader.take("I")
        reader.blob()
        reader.take("B")
        reader.blob()
        for _ in range(2):  # networks, and modes that it can have
            for _ in range(reader.take("H")):
                reader.take("H")
        reader.take("IB")
        ports = [reader.take("HBH")[::2] for _ in range(reader.take("H"))]
        reader.take("fB")
        reader.blob()
        return ports, reader.take("f")

    def modes(self):
        """The rates of the streams of sound: the input's and the output's."""
        return self.endpoint(1)[1], self.endpoint(1001)[1]

    def channel_map(self):
        """The input's, from one."""
        return self.endpoint(1)[0]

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


class Reshaper(threading.Thread):
    """Passes on what a device sends as sound to another, as if it had so many channels."""

    def __init__(self, source, other, channels):
        super().__init__(daemon=True)
        self.source, self.other, self.channels = gptp.listen(source.port.name, True), other.port, channels
        self.start()

    def run(self):
        while True:
            frame, _ = gptp.receive(self.source)
            if frame is None or frame[14] != AAF:
                continue
            # that it says which channel it is, in the lowest bits but 8, is all that differs between them
            samples = [first + (channel << 8) for first in struct.unpack_from(">" + "I4x" * 6, frame, 14 + 24)
                       for channel in range(self.channels)]
            header = bytearray(frame[14:14 + 24])
            header[18], header[20:22] = self.channels, struct.pack(">H", 4 * len(samples))
            frame = frame[:12] + bytes.fromhex("8100600222f0") + header + struct.pack(f">{len(samples)}I", *samples)
            self.other.socket.send(frame)


def heard(device, start):
    """From `start` bytes into its recording on, which of the stream's channels each that was played was, in turn, with
    None for silence, and whether no sample was lost or repeated."""
    samples = array.array("i")
    with open(device.recording, "rb") as file:
        file.seek(start)
        data = file.read()
    samples.frombytes(data[:len(data) // 8 * 8])
    turns, following, is_whole = [], None, True
    for frame in zip(*[iter(samples)] * 2):
        values = [value >> 8 & 0xFFFFFF for value in frame]
        said = {value >> 4 for value in values if value}
        if following == 0:  # when the first channel's sample is silence too
            following = 1
            continue
        is_whole = is_whole and len(said) < 2 and (following is None or not said or said == {following})
        following = min(said) if said else following
        following = None if following is None else following + 1 & 0xFFFFF
        channels = tuple(value & 15 if value else None for value in values)
        if not turns or turns[-1] != channels:
            turns.append(channels)
    return turns, is_whole


def try_mappings(device):
    """Has other channels of the stream be played while it runs."""
    from avdecc import Controller as Avdecc  # which has this
    avdecc = Avdecc(device)
    before, start = device.input(SOUND), device.size()
    left, right, other_left, other_right = ((SOUND, channel, played, 0) for channel, played in ((0, 0), (1, 1), (1, 0), (0, 1)))
    statuses = []
    add, remove = avdecc.map, avdecc.unmap
    for change, mappings in ((remove, [right]), (remove, [left]), (add, [other_left, other_right]), (remove, [other_right]),
                             (add, [right]), (remove, [other_left]), (add, [left])):
        time.sleep(0.3)
        statuses.append(change(*mappings))
    time.sleep(0.5)
    check("what is played can be changed while the stream runs", statuses == [0] * len(statuses), statuses)
    turns, is_whole = heard(device, start)
    check("silence is where nothing is mapped, and left and right can be swapped, or one be both", turns == [
        (0, 1), (0, None), (None, None), (1, 0), (1, None), (1, 1), (None, 1), (0, 1)], turns)
    now = device.input(SOUND)
    check("with no sample lost", is_whole and all(
        now[counter] == before[counter] for counter in (UNLOCKED, INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY)), (before, now))


def try_widths(device, other):
    """Has it play what comes with other numbers of channels, of which there can be 1, 2, 4, 6 or 8."""
    from avdecc import STREAM_INPUT, Controller as Avdecc, sound_format
    avdecc = Avdecc(device)
    reshaper = Reshaper(other, device, 8)
    for channels, played in (8, (0, 1)), (8, (6, 7)), (4, (3, 2)), (1, (0, 0)), (1, (0, None)):
        held, format = avdecc.mappings()[2], sound_format(RATE, channels)
        wanted = [(SOUND, channel, place, 0) for place, channel in enumerate(played) if channel is not None]
        statuses = avdecc.unmap(*held), avdecc.set_format(STREAM_INPUT, SOUND, format)[0], avdecc.map(*wanted)
        check(f"of {channels} channels {played} can be played", statuses == (0, 0, 0), statuses)
        reshaper.channels = channels
        device.bind(SOUND, other)
        check("sound comes", soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
        time.sleep(0.5)
        start = device.size()
        time.sleep(1)
        turns, _ = heard(device, start)
        check("and those are what are heard", turns == [played], turns[:5])
        device.unbind(SOUND)


def try_clock_of_sound(one, two, three):
    """Has the second go by nothing but the timestamps of the first's sound, which goes by the third's clock."""
    from avdecc import BY_INPUT, BY_SOUND, Controller as Avdecc
    avdecc = Avdecc(two)
    status = avdecc.set_clock_source(BY_SOUND)
    check("the clock can go by the sound that comes", status == 0, status)
    one.bind(CLOCK, three)
    check("which goes by the other clock", soon(lambda: one.has_state(RUNNING, CLOCK), 8), one.state(2))
    time.sleep(4)  # for each to learn how fast it is
    check_plays((two, one), 6, FAST_BY * 1e6, "by the sound that comes")
    one.unbind(CLOCK)
    status = avdecc.set_clock_source(BY_INPUT)
    check("and by the clock input again", status == 0, status)
    time.sleep(1)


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

        try_mappings(one)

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

        try_clock_of_sound(one, two, three)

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
        try_widths(one, three)
        for device in pair:
            device.check_launches()
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
