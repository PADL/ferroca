#!/usr/bin/env python3
"""Controls two of the device, built for Linux, over AVDECC as well as OCA, each of which is to see what
the other does:

    west build -b native_sim/native/64 -d /tmp/ferroca-avb-linux <this example>
    unshare -rn test/avdecc.py /tmp/ferroca-avb-linux

What they send and play is for streams.py and rate.py to check.
"""

import os, select, struct, sys, tempfile, time

import streams
import gptp, network, two_devices  # which `streams` knows where to find
from streams import CLOCK, SOUND
from two_devices import INVALID_REQUEST, OK, OUT_OF_RANGE, RUNNING, check, soon

AVTP, ADP, AECP = 0x22F0, 0xFA, 0xFB
AVB_INTERFACE, AUDIO_UNIT, STREAM_INPUT, STREAM_OUTPUT, CLOCK_DOMAIN = 9, 2, 5, 6, 0x24
ENTITY, CONFIGURATION, CLOCK_SOURCE, LOCALE, STRINGS = 0, 1, 0xA, 0xC, 0xD
PORT_INPUT, PORT_OUTPUT, CLUSTER, MAP = 0xE, 0xF, 0x14, 0x17
LOCK, READ_DESCRIPTOR, SET_FORMAT, GET_FORMAT, GET_STREAM_INFO = 1, 4, 8, 9, 0xF
SET_RATE, GET_RATE, SET_CLOCK_SOURCE, GET_CLOCK_SOURCE = 0x14, 0x15, 0x16, 0x17
START, STOP, REGISTER, GET_AVB_INFO, GET_COUNTERS = 0x22, 0x23, 0x24, 0x27, 0x29
NO_SUCH_DESCRIPTOR, IS_LOCKED, BAD_ARGUMENTS, NOT_SUPPORTED, STREAM_IS_RUNNING = 2, 3, 7, 11, 12  # AECP's statuses
OCA_LOCKED = 3
CONNECTED, STREAMING_WAIT, ID_VALID = 0x04000000, 8, 0x40000000
BY_GPTP, BY_INPUT = 0, 1
FORMATS = {48000: 0x0205022000806000, 96000: 0x020702200080C000}
CLOCK_FORMAT = 0x041060010000BB80


class Controller:
    """As much of an AVDECC controller as this needs, on the cable of one of the devices."""

    def __init__(self, device, number=0x99):
        self.device, self.entity = device.port, 0x02000000FFFE0000 | number
        self.mac = struct.pack(">IH", 0x02000000, number)
        self.socket = gptp.listen(device.port.name, False)
        self.sequence = 0
        self.told = []  # the command and data of what it has been told without asking

    def receive(self, seconds):
        """An AECP response to this: its status, command, sequence and data. None if none comes."""
        until = time.monotonic() + seconds
        while select.select([self.socket], [], [], max(0, until - time.monotonic()))[0]:
            frame, _ = gptp.receive(self.socket)
            if frame is None or frame[:6] != self.mac or frame[12:15] != bytes.fromhex("22f0fb") or frame[15] != 1:
                continue
            status, _, controller, sequence, command = struct.unpack_from(">HQQHH", frame, 16)
            if controller == self.entity:
                return status >> 11, command, sequence, frame[38:26 + (status & 0x7FF)]
        return None

    def ask(self, command, data=b""):
        """Returns the status and what else is returned."""
        self.sequence += 1
        self.socket.send(self.device.device_mac + self.mac + struct.pack(
            ">HBBHQQHH", AVTP, AECP, 0, 12 + len(data), self.device.entity, self.entity, self.sequence, command) + data)
        while answer := self.receive(1):
            if answer[1:3] == (command, self.sequence):
                return answer[0], answer[3]
            self.note(answer)
        return None, b""

    def note(self, answer):
        status, command, _, data = answer
        if command & 0x8000:
            self.told.append((command & 0x3FFF, data))

    def is_told(self, command, data, seconds=3):
        """Whether it is told that something is now so, `data` being the start of it."""
        until = time.monotonic() + seconds
        while not any(told[0] == command and told[1].startswith(data) for told in self.told):
            answer = self.receive(until - time.monotonic())
            if answer is None:
                return False
            self.note(answer)
        return True

    def read(self, kind, index):
        status, data = self.ask(READ_DESCRIPTOR, struct.pack(">HHHH", 0, 0, kind, index))
        return data[4:] if status == 0 else None

    def set_rate(self, rate):
        """The audio unit's. Returns the status and what it then is."""
        status, data = self.ask(SET_RATE, struct.pack(">HHI", AUDIO_UNIT, 0, rate))
        return status, int.from_bytes(data[4:8])

    def rate(self):
        return int.from_bytes(self.ask(GET_RATE, struct.pack(">HH", AUDIO_UNIT, 0))[1][4:8])

    def set_format(self, kind, index, format):
        status, data = self.ask(SET_FORMAT, struct.pack(">HHQ", kind, index, format))
        return status, int.from_bytes(data[4:12])

    def format(self, kind, index):
        return int.from_bytes(self.ask(GET_FORMAT, struct.pack(">HH", kind, index))[1][4:12])

    def set_clock_source(self, source):
        return self.ask(SET_CLOCK_SOURCE, struct.pack(">HHHH", CLOCK_DOMAIN, 0, source, 0))[0]

    def stream_info(self, kind, index):
        """Its flags, format, ID, latency and address."""
        status, data = self.ask(GET_STREAM_INFO, struct.pack(">HH", kind, index))
        assert status == 0, status
        return struct.unpack_from(">IQQI6s", data, 4)

    def counters(self, kind, index):
        status, data = self.ask(GET_COUNTERS, struct.pack(">HH", kind, index))
        assert status == 0, status
        valid = int.from_bytes(data[4:8])
        return {place: int.from_bytes(data[8 + place * 4:12 + place * 4]) for place in range(32) if valid >> place & 1}


def text(data, at):
    return data[at:at + 64].rstrip(b"\0").decode()


def read_model(avdecc, device):
    """Reads what there is as a controller does, from the top down."""
    entity = avdecc.read(ENTITY, 0)
    check("its entity can be read", entity is not None and len(entity) == 312, entity)
    check("whose name is OCA's", text(entity, 48) == f"ferroca-0{device.number}", text(entity, 48))
    check("which has a model, and descriptors", entity[12:20] != bytes(8) and int.from_bytes(entity[20:24]) & 8, entity[:24])
    strings = avdecc.read(STRINGS, 0)
    check("and says whose it is", (text(strings, 4), text(strings, 68)) == ("Example", "Milan endpoint"), strings)
    configuration = avdecc.read(CONFIGURATION, 0)
    count, at = struct.unpack_from(">HH", configuration, 70)
    counts = dict(struct.iter_unpack(">HH", configuration[at:at + 4 * count]))
    check("it has streams each way, an audio unit and a clock", counts == {
        AUDIO_UNIT: 1, STREAM_INPUT: 2, STREAM_OUTPUT: 2, AVB_INTERFACE: 1, CLOCK_SOURCE: 2, LOCALE: 1, CLOCK_DOMAIN: 1}, counts)
    for kind, count in (counts | {PORT_INPUT: 1, PORT_OUTPUT: 1, CLUSTER: 4, STRINGS: 1}).items():
        read = [avdecc.read(kind, index) for index in range(count)]
        check(f"those of kind {kind} can be read", all(
            data and struct.unpack_from(">HH", data) == (kind, index) for index, data in enumerate(read)), read)
        if kind not in (LOCALE, STRINGS, CONFIGURATION, PORT_INPUT, PORT_OUTPUT):
            check("and are the only ones", avdecc.read(kind, count) is None)
    maps = [avdecc.read(MAP, index)[8:] for index in range(2)]
    check("and each channel is in a cluster", maps == [struct.pack(">8H", 0, 0, 0, 0, 0, 1, 1, 0)] * 2, maps)

    unit = avdecc.read(AUDIO_UNIT, 0)
    rate, at, count = struct.unpack_from(">IHH", unit, 136)
    check("the audio unit has two rates", (rate, struct.unpack_from(f">{count}I", unit, at)) == (48000, (48000, 96000)), unit[136:])
    for kind in STREAM_INPUT, STREAM_OUTPUT:
        for index, expected in (SOUND, tuple(FORMATS.values())), (CLOCK, (CLOCK_FORMAT,)):
            stream = avdecc.read(kind, index)
            format, at, count = struct.unpack_from(">QHH", stream, 74)
            formats = struct.unpack_from(f">{count}Q", stream, at)
            check(f"stream {index} of kind {kind} has the formats that it should", (format, formats) == (expected[0], expected),
                  [hex(format) for format in formats])
            check("and is made by the clock domain's clock", struct.unpack_from(">H", stream, 70) == (0,))
    check("there is no more", avdecc.read(0x1A, 0) is None)


def try_rates(avdecc, device):
    """The clock's, and each stream's."""
    device.controller.subscribe(((4101, 1), (4097, 1)))
    check("AVDECC sees OCA's rate", avdecc.rate() == device.rate() == 48000, avdecc.rate())
    check("it can be set to what it is", avdecc.set_rate(48000) == (0, 48000))
    check("AVDECC sets another", avdecc.set_rate(96000) == (0, 96000))
    check("OCA is told", device.controller.wait_told(4101, lambda reader: reader.take("HH") == (3, 4), 3))
    check("and sees it", device.rate() == 96000, device.rate())
    answer = avdecc.set_rate(44100)
    check("44.1 kHz is refused, by saying what there still is", answer == (NOT_SUPPORTED, 96000), answer)
    check("no stream has changed", device.modes() == (48000, 48000), device.modes())
    avdecc.told.clear()
    check("OCA sets the first again", device.set_rate(48000) == OK)
    check("AVDECC is told", avdecc.is_told(SET_RATE, struct.pack(">HHI", AUDIO_UNIT, 0, 48000)), avdecc.told)
    check("and sees it", avdecc.rate() == 48000)

    slow, fast = FORMATS.values()
    check("AVDECC sets the output's format", avdecc.set_format(STREAM_OUTPUT, SOUND, fast) == (0, fast))
    check("OCA is told", device.controller.wait_told(4097, lambda reader: reader.take("HH") == (3, 10), 3))
    check("and sees it", soon(lambda: device.modes() == (48000, 96000)), device.modes())
    avdecc.told.clear()
    check("OCA sets the input's mode", device.set_mode(1, 96000) == OK)
    check("AVDECC is told", avdecc.is_told(SET_FORMAT, struct.pack(">HHQ", STREAM_INPUT, SOUND, fast)), avdecc.told)
    check("and sees it", avdecc.format(STREAM_INPUT, SOUND) == fast)
    data = avdecc.read(STREAM_INPUT, SOUND)
    check("in the descriptor too", int.from_bytes(data[74:82]) == fast, data[74:82])
    check("the clock is as it was", (avdecc.rate(), device.rate()) == (48000, 48000))
    for what, status in ("OCA", device.set_mode(1, 44100)), ("nor one of 8 channels", device.set_mode(1, 48000, 8)):
        check(f"a mode that there is not cannot be set by {what}", status == OUT_OF_RANGE, status)
    status = avdecc.set_format(STREAM_INPUT, SOUND, CLOCK_FORMAT)
    check("nor a clock's format for sound", status == (NOT_SUPPORTED, fast), status)
    status = avdecc.set_format(STREAM_INPUT, 2, slow)[0]
    check("nor any of a stream that there is not", status == NO_SUCH_DESCRIPTOR, status)
    check("each can be put back", avdecc.set_format(STREAM_INPUT, SOUND, slow)[0] == 0 and device.set_mode(1001, 48000) == OK)


def try_streams(avdecc, device, other):
    """How they are, and what cannot be changed while they are connected."""
    flags, format, *_ = avdecc.stream_info(STREAM_INPUT, SOUND)
    check("the input is not bound", not flags & CONNECTED and format == FORMATS[48000], hex(flags))
    avdecc.told.clear()
    device.bind(SOUND, other)
    check("AVDECC is told that it is", avdecc.is_told(GET_STREAM_INFO, struct.pack(">HH", STREAM_INPUT, SOUND)), avdecc.told)
    check("sound comes", soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
    flags, _, stream, latency, address = avdecc.stream_info(STREAM_INPUT, SOUND)
    check("AVDECC sees which stream it is", flags & CONNECTED and flags & ID_VALID and stream == 0x5254000000020000
          and address == bytes.fromhex("91e0f000fe04"), (hex(flags), hex(stream), address))
    counted = avdecc.counters(STREAM_INPUT, SOUND)
    check("and that it is locked", counted[0] == counted[1] + 1 and counted[11] > 0, counted)
    status = avdecc.set_format(STREAM_INPUT, SOUND, FORMATS[96000])
    check("its format is then fixed", status == (STREAM_IS_RUNNING, FORMATS[48000]), status)
    status = device.set_mode(1, 96000)
    check("for OCA too", status == INVALID_REQUEST, status)
    sender = Controller(other)
    check("as is the other's output's", soon(lambda: sender.stream_info(STREAM_OUTPUT, SOUND)[0] & CONNECTED)
          and sender.set_format(STREAM_OUTPUT, SOUND, FORMATS[96000]) == (STREAM_IS_RUNNING, FORMATS[48000])
          and other.set_mode(1001, 96000) == INVALID_REQUEST)
    counted = sender.counters(STREAM_OUTPUT, SOUND)
    check("which counts what it sends", counted[0] == 1 and counted[7] > 0, counted)

    check("AVDECC can stop the input", avdecc.ask(STOP, struct.pack(">HH", STREAM_INPUT, SOUND))[0] == 0)
    check("which OCA sees", soon(lambda: not device.has_state(RUNNING, SOUND)), device.state(1))
    check("and it says so", avdecc.stream_info(STREAM_INPUT, SOUND)[0] & STREAMING_WAIT)
    check("and start it", avdecc.ask(START, struct.pack(">HH", STREAM_INPUT, SOUND))[0] == 0
          and soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
    status = sender.ask(STOP, struct.pack(">HH", STREAM_OUTPUT, SOUND))[0]
    check("but not stop an output", status == NOT_SUPPORTED, status)
    device.unbind(SOUND)
    check("once disconnected it has no stream", soon(lambda: not avdecc.stream_info(STREAM_INPUT, SOUND)[0] & (CONNECTED | ID_VALID)))
    check("and its format can be changed", avdecc.set_format(STREAM_INPUT, SOUND, FORMATS[96000])[0] == 0
          and avdecc.set_format(STREAM_INPUT, SOUND, FORMATS[48000])[0] == 0)


def try_lock(avdecc, device, other):
    """What one controller has locked, others cannot change."""
    another = Controller(device, 0x98)
    lock = struct.pack(">IQHH", 0, 0, ENTITY, 0)
    check("AVDECC can lock it", avdecc.ask(LOCK, lock)[0] == 0)
    status = another.set_rate(96000)
    check("then another controller cannot change it", status == (IS_LOCKED, 48000), status)
    statuses = device.set_rate(96000), device.set_mode(1, 96000), device.try_to_bind(SOUND, other)
    check("nor can OCA", statuses == (OCA_LOCKED,) * 3, statuses)
    check("but the one that locked it can", avdecc.set_rate(96000)[0] == 0 and avdecc.set_rate(48000)[0] == 0)
    check("until it is unlocked", avdecc.ask(LOCK, struct.pack(">I", 1) + lock[4:])[0] == 0
          and device.set_rate(96000) == OK and another.set_rate(48000)[0] == 0)


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    network.start()
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    one, two = devices = [streams.Device(number, program) for number in (1, 2)]
    try:
        streams.Switch(devices)
        for device in devices:
            device.wait_until_listening()
            device.connect()
        avdecc = Controller(one)
        check("it answers AVDECC", soon(lambda: avdecc.rate() == 48000, 5))
        check("and will say what changes", avdecc.ask(REGISTER, bytes(4))[0] == 0)
        read_model(avdecc, one)
        try_rates(avdecc, one)
        check("both are synchronized", soon(lambda: all(
            any("time: synchronized" in line for line in list(device.log)) for device in devices), 15))
        status, data = avdecc.ask(GET_AVB_INFO, struct.pack(">HH", AVB_INTERFACE, 0))
        grandmaster, _, _, flags, mappings, kind, priority, vlan = struct.unpack_from(">QIBBHBBH", data, 4)
        check("AVDECC sees to what", (status, grandmaster, flags) == (0, gptp.GRANDMASTER, 7), data)
        check("and class A", (mappings, kind, priority, vlan) == (1, 6, 3, 2), data)
        try_streams(avdecc, one, two)
        try_lock(avdecc, one, two)
        check("the clock can go by gPTP or by the clock input, which it does at first", [
            avdecc.set_clock_source(source) for source in (BY_INPUT, BY_GPTP, 2, BY_INPUT)] == [0, 0, BAD_ARGUMENTS, 0])
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
