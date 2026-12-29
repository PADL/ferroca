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
PORT_INPUT, PORT_OUTPUT, CLUSTER, MAP, CONTROL = 0xE, 0xF, 0x14, 0x17, 0x1A
SET_CONTROL, GET_CONTROL, IDENTIFIED = 0x18, 0x19, 0x26
IDENTIFY = 8209  # OCA's
LOCK, READ_DESCRIPTOR, SET_FORMAT, GET_FORMAT, GET_STREAM_INFO = 1, 4, 8, 9, 0xF
SET_RATE, GET_RATE, SET_CLOCK_SOURCE, GET_CLOCK_SOURCE = 0x14, 0x15, 0x16, 0x17
START, STOP, REGISTER, GET_AVB_INFO, GET_AS_PATH, GET_COUNTERS = 0x22, 0x23, 0x24, 0x27, 0x28, 0x29
SET_TRANSIT, GET_TRANSIT = 0x4C, 0x4D
SET_NAME, GET_NAME = 0x10, 0x11
GET_MAP, ADD_MAPPINGS, REMOVE_MAPPINGS = 0x2B, 0x2C, 0x2D
MILAN = bytes.fromhex("001bc50ac100")  # the protocol of Milan's own commands, which are these
SET_SYSTEM, GET_SYSTEM, BIND, UNBIND, GET_INPUT_INFO = 1, 2, 5, 6, 7
NOT_BOUND, PROBING, SETTLED = 0, 2, 3
NO_SUCH_DESCRIPTOR, IS_LOCKED, BAD_ARGUMENTS, NOT_SUPPORTED, STREAM_IS_RUNNING = 2, 3, 7, 11, 12  # AECP's statuses
OCA_LOCKED = 3
CONNECTED, STREAMING_WAIT, ID_VALID = 0x04000000, 8, 0x40000000
BY_GPTP, BY_INPUT, BY_SOUND = 0, 1, 2
CHANNELS = 1, 2, 4, 6, 8  # that an input takes
CROSSED = [(SOUND, 1, 0, 0), (SOUND, 0, 1, 0)]
IN_ORDER = [(SOUND, 0, 0, 0), (SOUND, 1, 1, 0)]  # each a stream, its channel, a cluster and its channel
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
            if frame is None or frame[:6] != self.mac or frame[12:15] != bytes.fromhex("22f0fb") or frame[15] not in (1, 7):
                continue
            if frame[15] == 7:  # a vendor's own, and the protocol is where the command otherwise is
                status, _, controller, sequence = struct.unpack_from(">HQQH", frame, 16)
                if controller == self.entity and frame[36:42] == MILAN:
                    command, = struct.unpack_from(">H", frame, 42)
                    return status >> 11, (MILAN, command), sequence, frame[44:26 + (status & 0x7FF)]
                continue
            status, _, controller, sequence, command = struct.unpack_from(">HQQHH", frame, 16)
            if controller == self.entity:
                return status >> 11, command, sequence, frame[38:26 + (status & 0x7FF)]
        return None

    def catch_up(self):
        """Notes what has come meanwhile, or there may be no room for an answer."""
        while answer := self.receive(0):
            self.note(answer)

    def exchange(self, kind, key, body):
        """Sends an AECP message, and returns the status and what else is returned."""
        self.catch_up()
        self.sequence += 1
        self.socket.send(self.device.device_mac + self.mac + struct.pack(
            ">HBBHQQH", AVTP, AECP, kind, 10 + len(body), self.device.entity, self.entity, self.sequence) + body)
        while answer := self.receive(1):
            if answer[1:3] == (key, self.sequence):
                return answer[0], answer[3]
            self.note(answer)
        return None, b""

    def ask(self, command, data=b""):
        return self.exchange(0, command, struct.pack(">H", command) + data)

    def ask_milan(self, command, data):
        """The same, of one of Milan's own commands."""
        return self.exchange(6, (MILAN, command), MILAN + struct.pack(">H", command) + data)

    def lock(self):
        return self.ask(LOCK, struct.pack(">IQHH", 0, 0, ENTITY, 0))[0]

    def unlock(self):
        return self.ask(LOCK, struct.pack(">IQHH", 1, 0, ENTITY, 0))[0]

    def input_info(self, index):
        """The talker that an input is bound to, which of its outputs, and how that is going."""
        status, data = self.ask_milan(GET_INPUT_INFO, struct.pack(">HHH", 0, STREAM_INPUT, index))
        assert status == 0, status
        talker, output, state = struct.unpack_from(">QHB", data, 6)
        return talker, output, state >> 5

    def bind(self, index, other, flags=0):
        return self.ask_milan(BIND, struct.pack(">HHHQHH", flags, STREAM_INPUT, index, other.port.entity, index, 0))[0]

    def set_name(self, kind, index, name, which=0):
        return self.ask(SET_NAME, struct.pack(">HHHH64s", kind, index, which, 0, name.encode()))[0]

    def name(self, kind, index, which=0):
        status, data = self.ask(GET_NAME, struct.pack(">HHHH", kind, index, which, 0))
        return text(data, 8) if status == 0 else None

    def note(self, answer):
        status, command, _, data = answer
        if isinstance(command, tuple):
            self.told.append((command[1] & 0x7FFF, data))
        elif command & 0x8000:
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

    def mappings(self, kind=PORT_INPUT, which=0):
        """The status, how many maps a port has, and what is in one of them."""
        status, data = self.ask(GET_MAP, struct.pack(">HHHH", kind, 0, which, 0))
        if status != 0:
            return status, None, None
        maps, count = struct.unpack_from(">HH", data, 6)
        return status, maps, list(struct.iter_unpack(">4H", data[12:12 + 8 * count]))

    def is_mapped(self, *mappings):
        return self.mappings() == (0, 1, sorted(mappings, key=lambda mapping: mapping[2]))

    def map(self, *mappings, kind=PORT_INPUT):
        return self.ask(ADD_MAPPINGS, port_mappings(mappings, kind))[0]

    def unmap(self, *mappings, kind=PORT_INPUT):
        return self.ask(REMOVE_MAPPINGS, port_mappings(mappings, kind))[0]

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


def port_mappings(mappings, kind=PORT_INPUT):
    return struct.pack(">HHHH", kind, 0, len(mappings), 0) + b"".join(struct.pack(">4H", *mapping) for mapping in mappings)


def sound_format(rate, channels):
    """FORMATS has those of two."""
    return FORMATS[rate] & ~(0x3FF << 22) | channels << 22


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
        AUDIO_UNIT: 1, STREAM_INPUT: 2, STREAM_OUTPUT: 2, AVB_INTERFACE: 1, CLOCK_SOURCE: 3, LOCALE: 1, CLOCK_DOMAIN: 1, CONTROL: 1}, counts)
    for kind, count in (counts | {PORT_INPUT: 1, PORT_OUTPUT: 1, CLUSTER: 4, STRINGS: 1}).items():
        read = [avdecc.read(kind, index) for index in range(count)]
        check(f"those of kind {kind} can be read", all(
            data and struct.unpack_from(">HH", data) == (kind, index) for index, data in enumerate(read)), read)
        if kind not in (LOCALE, STRINGS, CONFIGURATION, PORT_INPUT, PORT_OUTPUT):
            check("and are the only ones", avdecc.read(kind, count) is None)
    ports = [struct.unpack_from(">6H", avdecc.read(kind, 0), 8) for kind in (PORT_INPUT, PORT_OUTPUT)]
    check("each port has two clusters, and only the output's has a map", [port[2:5] for port in ports] == [
        (2, 0, 0), (2, 2, 1)], ports)
    maps = [avdecc.read(MAP, index) for index in range(2)]
    check("which has its channels in order", maps[0][8:] == struct.pack(">8H", *sum(IN_ORDER, ())) and maps[1] is None, maps)

    unit = avdecc.read(AUDIO_UNIT, 0)
    rate, at, count = struct.unpack_from(">IHH", unit, 136)
    check("the audio unit has two rates", (rate, struct.unpack_from(f">{count}I", unit, at)) == (48000, (48000, 96000)), unit[136:])
    wide = tuple(sound_format(rate, channels) for rate in FORMATS for channels in CHANNELS)
    for kind, sound in (STREAM_INPUT, wide), (STREAM_OUTPUT, tuple(FORMATS.values())):
        for index, first, expected in (SOUND, FORMATS[48000], sound), (CLOCK, CLOCK_FORMAT, (CLOCK_FORMAT,)):
            stream = avdecc.read(kind, index)
            format, at, count = struct.unpack_from(">QHH", stream, 74)
            formats = struct.unpack_from(f">{count}Q", stream, at)
            check(f"stream {index} of kind {kind} has the formats that it should", (format, formats) == (first, expected),
                  [hex(format) for format in formats])
            check("and is made by the clock domain's clock", struct.unpack_from(">H", stream, 70) == (0,))
    control = avdecc.read(CONTROL, 0)
    check("a control has it identify itself, for 5 s", struct.unpack_from(">HQIHH", control, 80) == (
        1, 0x90E0F00000000001, 5000000, 104, 1) and control[104:109] == bytes((0, 255, 255, 0, 0)), control[80:])
    check("there is no more", avdecc.read(0x1B, 0) is None)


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
    check("the input has gone with it", soon(lambda: device.modes() == (96000, 48000)), device.modes())
    told = struct.pack(">HHQ", STREAM_INPUT, SOUND, FORMATS[96000])
    check("which AVDECC is told", avdecc.is_told(SET_FORMAT, told), avdecc.told)
    avdecc.told.clear()
    check("OCA sets the first again", device.set_rate(48000) == OK and device.modes() == (48000, 48000), device.modes())
    check("AVDECC is told", avdecc.is_told(SET_RATE, struct.pack(">HHI", AUDIO_UNIT, 0, 48000)), avdecc.told)
    check("and sees it", avdecc.rate() == 48000)

    slow, fast = FORMATS.values()
    check("AVDECC sets the output's format", avdecc.set_format(STREAM_OUTPUT, SOUND, fast) == (0, fast))
    check("OCA is told", device.controller.wait_told(4097, lambda reader: reader.take("HH") == (3, 10), 3))
    check("and sees it", soon(lambda: device.modes() == (48000, 96000)), device.modes())
    answer = avdecc.set_format(STREAM_INPUT, SOUND, fast)
    check("the input's is the clock's while it is mapped", answer == (BAD_ARGUMENTS, slow), answer)
    check("for OCA too", device.set_mode(1, 96000) == INVALID_REQUEST)
    for channels in CHANNELS[1:]:
        wanted = sound_format(48000, channels)
        answer = avdecc.set_format(STREAM_INPUT, SOUND, wanted)
        check(f"it can have {channels} channels", answer == (0, wanted), answer)
    left, right = IN_ORDER
    mono = sound_format(48000, 1)
    answer = avdecc.set_format(STREAM_INPUT, SOUND, mono)
    check("but not without one that is mapped", answer == (BAD_ARGUMENTS, wanted), answer)
    check("until that is not", avdecc.unmap(right) == 0 and avdecc.set_format(STREAM_INPUT, SOUND, mono)[0] == 0)
    check("with none mapped it can have any", avdecc.unmap(left) == 0 and avdecc.set_format(STREAM_INPUT, SOUND, slow)[0] == 0)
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
    for channels in CHANNELS:
        for rate in FORMATS:
            wanted = sound_format(rate, channels)
            answer = avdecc.set_format(STREAM_INPUT, SOUND, wanted)
            check(f"the input can have {channels} channels at {rate} Hz", answer == (0, wanted), answer)
    status = avdecc.set_format(STREAM_INPUT, SOUND, sound_format(48000, 3))[0]
    check("but not 3", status == NOT_SUPPORTED, status)
    check("what is at another rate than the clock cannot be mapped", avdecc.set_format(STREAM_INPUT, SOUND, fast)[0] == 0
          and avdecc.map(*IN_ORDER) == BAD_ARGUMENTS and avdecc.is_mapped())
    check("each can be put back", avdecc.set_format(STREAM_INPUT, SOUND, slow)[0] == 0 and device.set_mode(1001, 48000) == OK
          and avdecc.map(*IN_ORDER) == 0)


def try_mappings(avdecc, device):
    """Which of the input's channels each that is played is. What is heard is for streams.py to check."""
    left, right = IN_ORDER
    check("the input's channels are mapped in order", avdecc.is_mapped(left, right), avdecc.mappings())
    check("which OCA sees", device.channel_map() == [(1, 1), (2, 2)], device.channel_map())
    status = avdecc.mappings(which=1)[0]
    check("there is no other map", status == BAD_ARGUMENTS, status)
    statuses = avdecc.mappings(PORT_OUTPUT)[0], avdecc.map(left, kind=PORT_OUTPUT), avdecc.unmap(left, kind=PORT_OUTPUT)
    check("the output's cannot be changed", statuses == (NOT_SUPPORTED,) * 3, statuses)

    another = Controller(device, 0x98)
    another.ask(REGISTER, bytes(4))
    avdecc.told.clear()
    check("what is mapped can be mapped again", avdecc.map(left, right) == 0 and avdecc.is_mapped(left, right))
    for what, mapping in {
            "one more channel to the same": (SOUND, 1, 0, 0), "a channel that there is not": (SOUND, 2, 1, 0),
            "a cluster that there is not": (SOUND, 0, 2, 0), "a cluster's second channel": (SOUND, 0, 0, 1),
            "the clock's stream": (CLOCK, 0, 0, 0), "a stream that there is not": (2, 0, 0, 0)}.items():
        # with one that could be
        status = avdecc.map(left, mapping)
        check(f"{what} cannot be mapped", status == BAD_ARGUMENTS and avdecc.is_mapped(left, right), status)
    check("nor can what is not mapped be removed, or what is with it", avdecc.unmap(left, CROSSED[0]) == BAD_ARGUMENTS
          and avdecc.is_mapped(left, right), avdecc.mappings())
    check("no other controller is told of what is refused, or not new", not another.is_told(ADD_MAPPINGS, b"", 0.5)
          and not another.is_told(REMOVE_MAPPINGS, b"", 0), another.told)

    check("one can be removed", avdecc.unmap(right) == 0 and avdecc.is_mapped(left), avdecc.mappings())
    check("which another controller is told", another.is_told(REMOVE_MAPPINGS, port_mappings([right])), another.told)
    check("and OCA", soon(lambda: device.channel_map() == [(1, 1)]), device.channel_map())
    check("and the other", avdecc.unmap(left) == 0 and avdecc.is_mapped(), avdecc.mappings())
    device.controller.wait_told(4097, lambda reader: False, 0.2)
    check("they can be crossed", avdecc.map(*CROSSED) == 0 and avdecc.is_mapped(*CROSSED), avdecc.mappings())
    check("which another controller is told", another.is_told(ADD_MAPPINGS, port_mappings(CROSSED)), another.told)
    check("and OCA", device.controller.wait_told(4097, lambda reader: reader.take("HH") == (3, 10), 3)
          and device.channel_map() == [(2, 1), (1, 2)], device.channel_map())
    check("one channel can be both", avdecc.unmap(CROSSED[1]) == 0 and avdecc.map(right) == 0
          and avdecc.is_mapped(CROSSED[0], right), avdecc.mappings())
    check("the one that asks is told only that it is so", not avdecc.is_told(ADD_MAPPINGS, b"", 0.5), avdecc.told)
    check("what another has locked cannot be mapped", another.lock() == 0 and avdecc.unmap(right) == IS_LOCKED
          and another.unlock() == 0)
    check("they can be put back", avdecc.unmap(CROSSED[0]) == 0 and avdecc.map(left) == 0 and avdecc.is_mapped(left, right))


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
    answer = avdecc.set_rate(96000), device.set_rate(96000)
    check("and so is the clock's rate, which it would go with", answer == ((STREAM_IS_RUNNING, 48000), INVALID_REQUEST), answer)
    sender = Controller(other)
    check("as is the other's output's", soon(lambda: sender.stream_info(STREAM_OUTPUT, SOUND)[0] & CONNECTED)
          and sender.set_format(STREAM_OUTPUT, SOUND, FORMATS[96000]) == (STREAM_IS_RUNNING, FORMATS[48000])
          and other.set_mode(1001, 96000) == INVALID_REQUEST)
    counted = sender.counters(STREAM_OUTPUT, SOUND)
    check("which counts what it sends", counted[0] == 1 and counted[7] > 0 and {3, 4} <= counted.keys(), counted)

    check("AVDECC can stop the input", avdecc.ask(STOP, struct.pack(">HH", STREAM_INPUT, SOUND))[0] == 0)
    check("which OCA sees", soon(lambda: not device.has_state(RUNNING, SOUND)), device.state(1))
    check("and it says so", avdecc.stream_info(STREAM_INPUT, SOUND)[0] & STREAMING_WAIT)
    check("and start it", avdecc.ask(START, struct.pack(">HH", STREAM_INPUT, SOUND))[0] == 0
          and soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
    status = sender.ask(STOP, struct.pack(">HH", STREAM_OUTPUT, SOUND))[0]
    check("but not stop an output", status == NOT_SUPPORTED, status)
    device.unbind(SOUND)
    check("once disconnected it has no stream", soon(lambda: not avdecc.stream_info(STREAM_INPUT, SOUND)[0] & (CONNECTED | ID_VALID)))
    check("and its format can be changed", avdecc.set_format(STREAM_INPUT, SOUND, sound_format(48000, 8))[0] == 0
          and avdecc.set_format(STREAM_INPUT, SOUND, FORMATS[48000])[0] == 0)


def try_offset(avdecc, device, other):
    """How long after samples are made they are to be played."""
    output = struct.pack(">HH", STREAM_OUTPUT, SOUND)

    def offset():
        status, data = avdecc.ask(GET_TRANSIT, output)
        return status, int.from_bytes(data[4:12])

    status, first = offset()
    check("an output says how long after they are made its samples are to be played", status == 0 and first > 0, (status, first))
    check("which can be changed", avdecc.ask(SET_TRANSIT, output + struct.pack(">Q", 1500000))[0] == 0 and offset() == (0, 1500000), offset())
    check("and put back", avdecc.ask(SET_TRANSIT, output + bytes(8)) == (0, output + struct.pack(">Q", first)), offset())
    status = avdecc.ask(GET_TRANSIT, struct.pack(">HH", STREAM_INPUT, SOUND))[0]
    check("an input has no such thing", status == NOT_SUPPORTED, status)
    other.bind(SOUND, device)
    check("it is fixed while someone listens", soon(lambda: avdecc.ask(
        SET_TRANSIT, output + struct.pack(">Q", 1500000))[0] == STREAM_IS_RUNNING, 8))
    other.unbind(SOUND)


def try_lock(avdecc, device, other):
    """What one controller has locked, others cannot change."""
    another = Controller(device, 0x98)
    check("AVDECC can lock it", avdecc.lock() == 0)
    status = another.set_rate(96000)
    check("then another controller cannot change it", status == (IS_LOCKED, 48000), status)
    statuses = device.set_rate(96000), device.set_mode(1, 96000), device.try_to_bind(SOUND, other)
    check("nor can OCA", statuses == (OCA_LOCKED,) * 3, statuses)
    check("but the one that locked it can", avdecc.set_rate(96000)[0] == 0 and avdecc.set_rate(48000)[0] == 0)
    check("until it is unlocked", avdecc.unlock() == 0
          and device.set_rate(96000) == OK and another.set_rate(48000)[0] == 0)


def try_identify(avdecc, device):
    """Whoever has it identify itself, everybody sees that, and that it stops after 5 s."""
    control = struct.pack(">HH", CONTROL, 0)
    on, off = control + b"\xff", control + b"\0"

    def by_oca():
        return device.controller.call(IDENTIFY, (4, 1), 0)[1].take("B")

    def set_by_oca(value):
        return device.controller.call(IDENTIFY, (4, 2), 1, bytes([value]))[0]

    def by_avdecc():
        return avdecc.ask(GET_CONTROL, control)

    def stops(since):
        while by_oca() and time.monotonic() < since + 8:
            if answer := avdecc.receive(0.05):  # or it would have no room for the one that matters
                avdecc.note(answer)
        took = time.monotonic() - since
        return soon(lambda: by_avdecc() == (0, off), 1) and 4.7 < took < 5.7

    check("it does not identify itself", (by_oca(), by_avdecc()) == (0, (0, off)), by_avdecc())
    avdecc.told.clear()
    since = time.monotonic()
    check("AVDECC can have it do so", avdecc.ask(SET_CONTROL, on) == (0, on) and by_avdecc() == (0, on))
    check("which OCA sees", soon(by_oca, 1))
    check("and stops after 5 s", stops(since), time.monotonic() - since)
    check("which AVDECC is told", avdecc.is_told(SET_CONTROL, off, 1) and by_avdecc() == (0, off), avdecc.told)
    avdecc.told.clear()
    since = time.monotonic()
    check("OCA can too", set_by_oca(1) == OK)
    check("which AVDECC is told of", avdecc.is_told(SET_CONTROL, on, 1) and by_avdecc() == (0, on), avdecc.told)
    check("and that also stops", stops(since) and avdecc.is_told(SET_CONTROL, off, 1), time.monotonic() - since)
    avdecc.ask(SET_CONTROL, on)
    time.sleep(2)
    since = time.monotonic()
    check("if OCA asks again meanwhile, that is for another 5 s", set_by_oca(1) == OK and stops(since),
          time.monotonic() - since)
    avdecc.ask(SET_CONTROL, on)
    check("AVDECC can stop it sooner", soon(by_oca, 1) and avdecc.ask(SET_CONTROL, off)[0] == 0 and soon(lambda: not by_oca(), 1))
    check("and so can OCA", set_by_oca(1) == OK and soon(lambda: by_avdecc() == (0, on), 1)
          and set_by_oca(0) == OK and soon(lambda: by_avdecc() == (0, off), 1), by_avdecc())
    avdecc.lock()
    check("but OCA cannot have it do so while it is locked", set_by_oca(1) == OCA_LOCKED and not by_oca())
    since = time.monotonic()
    check("though the one that locked it can", avdecc.ask(SET_CONTROL, on)[0] == 0 and soon(by_oca, 1))
    check("and that stops, locked or not", stops(since) and soon(lambda: by_avdecc() == (0, off), 1), by_avdecc())
    avdecc.unlock()


def try_names(avdecc):
    names = ((ENTITY, 0, 0), "Stage"), ((ENTITY, 0, 1), "Theatre"), ((STREAM_INPUT, SOUND, 0), "Desk"), ((CLUSTER, 1, 0), "Right"), ((CONTROL, 0, 0), "Find")
    for (kind, index, which), name in names:
        check(f"what is called {name!r} can be", avdecc.set_name(kind, index, name, which) == 0
              and avdecc.name(kind, index, which) == name, avdecc.name(kind, index, which))
    check("which its descriptor says", text(avdecc.read(STREAM_INPUT, SOUND), 4) == "Desk")
    check("and what has no other name has its first", avdecc.name(STREAM_OUTPUT, SOUND) == "Output", avdecc.name(STREAM_OUTPUT, SOUND))
    avdecc.set_name(STREAM_OUTPUT, SOUND, "Mix")
    check("as it does again if it is taken away", avdecc.set_name(STREAM_OUTPUT, SOUND, "") == 0
          and avdecc.name(STREAM_OUTPUT, SOUND) == "Output")
    status = avdecc.set_name(STREAM_INPUT, 2, "Nobody")
    check("what there is not cannot be given one", status not in (0, None), status)


def try_restarts(avdecc, device, other):
    """What is set is kept, which Milan would have be so."""
    output = struct.pack(">HH", STREAM_OUTPUT, SOUND)
    system = struct.pack(">HQ64s", 0, 0x1234, b"House")
    check("an input that is not bound says so", avdecc.input_info(SOUND) == (0, 0, NOT_BOUND), avdecc.input_info(SOUND))
    avdecc.told.clear()
    check("Milan's own command binds one", avdecc.bind(SOUND, other) == 0)
    bound = (other.port.entity, SOUND, SETTLED)
    check("which is said to be", soon(lambda: avdecc.input_info(SOUND) == bound), avdecc.input_info(SOUND))
    check("AVDECC is told", avdecc.is_told(GET_INPUT_INFO, struct.pack(">HHHQ", 0, STREAM_INPUT, SOUND, other.port.entity)), avdecc.told)
    check("sound comes", soon(lambda: device.has_state(RUNNING, SOUND), 8), device.state(1))
    status = avdecc.bind(2, other)
    check("one that there is not cannot be bound", status == NO_SUCH_DESCRIPTOR, status)
    check("another is, and is stopped", avdecc.bind(CLOCK, other) == 0 and avdecc.ask(STOP, struct.pack(">HH", STREAM_INPUT, CLOCK))[0] == 0)
    check("its channels are swapped", avdecc.unmap(*IN_ORDER) == 0 and avdecc.map(*CROSSED) == 0)
    check("other things are set", [
        avdecc.set_clock_source(BY_GPTP), avdecc.set_format(STREAM_OUTPUT, SOUND, FORMATS[96000])[0],
        avdecc.ask(SET_TRANSIT, output + struct.pack(">Q", 1500000))[0], avdecc.ask_milan(SET_SYSTEM, system)[0]] == [0] * 4)

    device.restart()
    check("it answers when it has started again", soon(lambda: avdecc.rate() == 48000, 5))
    check("and has its names", (text(avdecc.read(ENTITY, 0), 48), text(avdecc.read(ENTITY, 0), 180),
                                avdecc.name(STREAM_INPUT, SOUND), avdecc.name(CLUSTER, 1), avdecc.name(CONTROL, 0),
                                avdecc.name(STREAM_OUTPUT, SOUND)) ==
          ("Stage", "Theatre", "Desk", "Right", "Find", "Output"), avdecc.read(ENTITY, 0))
    check("the output's format", avdecc.format(STREAM_OUTPUT, SOUND) == FORMATS[96000] and device.modes() == (48000, 96000), device.modes())
    check("how long after its samples are made they are played", avdecc.ask(GET_TRANSIT, output)[1][4:] == struct.pack(">Q", 1500000))
    check("which channels are played", avdecc.is_mapped(*CROSSED) and device.channel_map() == [(2, 1), (1, 2)], avdecc.mappings())
    check("its clock's source", avdecc.ask(GET_CLOCK_SOURCE, struct.pack(">HH", CLOCK_DOMAIN, 0))[1][4:6] == bytes(2))
    check("and what system it is of", avdecc.ask_milan(GET_SYSTEM, bytes(2)) == (0, system), avdecc.ask_milan(GET_SYSTEM, bytes(2)))
    check("the input is bound as it was", avdecc.input_info(SOUND)[:2] == bound[:2], avdecc.input_info(SOUND))
    check("and has sound without being asked", soon(lambda: device.has_state(RUNNING, SOUND), 25), device.state(1))
    check("the one that was stopped still is", avdecc.input_info(CLOCK)[0] == other.port.entity
          and avdecc.stream_info(STREAM_INPUT, CLOCK)[0] & STREAMING_WAIT)

    check("they can be unbound", [avdecc.ask_milan(UNBIND, struct.pack(">HHH", 0, STREAM_INPUT, index))[0]
                                  for index in (SOUND, CLOCK)] == [0, 0])
    wide, last = sound_format(96000, 8), (SOUND, 7, 1, 0)
    check("and the input have more channels, the last of them played", avdecc.set_format(
        STREAM_INPUT, SOUND, sound_format(48000, 8))[0] == 0 and avdecc.unmap(*CROSSED) == 0 and avdecc.map(last) == 0)
    check("and another rate, with the clock", avdecc.set_rate(96000)[0] == 0 and avdecc.format(STREAM_INPUT, SOUND) == wide)
    device.restart()
    check("which they have when it has started again", soon(lambda: avdecc.rate() == 96000, 5)
          and avdecc.format(STREAM_INPUT, SOUND) == wide and device.rate() == 96000, (avdecc.rate(), device.rate()))
    check("and nothing is bound", [avdecc.input_info(index) for index in (SOUND, CLOCK)] == [(0, 0, NOT_BOUND)] * 2)
    check("and that channel is still played, and no other", avdecc.is_mapped(last), avdecc.mappings())

    mono = sound_format(48000, 1)
    check("with none played the input can have its own rate", avdecc.unmap(last) == 0
          and avdecc.set_format(STREAM_INPUT, SOUND, mono)[0] == 0)
    device.restart()
    check("which it has when it has started again", soon(lambda: avdecc.rate() == 96000, 5)
          and avdecc.format(STREAM_INPUT, SOUND) == mono, hex(avdecc.format(STREAM_INPUT, SOUND)))
    check("and none is played", avdecc.is_mapped() and device.channel_map() == [], avdecc.mappings())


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
        try_mappings(avdecc, one)
        check("both are synchronized", soon(lambda: all(
            any("time: synchronized" in line for line in list(device.log)) for device in devices), 15))
        status, data = avdecc.ask(GET_AVB_INFO, struct.pack(">HH", AVB_INTERFACE, 0))
        grandmaster, _, _, flags, mappings, kind, priority, vlan = struct.unpack_from(">QIBBHBBH", data, 4)
        check("AVDECC sees to what", (status, grandmaster, flags) == (0, gptp.GRANDMASTER, 7), data)
        check("and class A", (mappings, kind, priority, vlan) == (1, 6, 3, 2), data)
        status, data = avdecc.ask(GET_AS_PATH, struct.pack(">HH", 0, 0))
        check("and by what path", (status, data) == (0, struct.pack(">HHQQ", 0, 2, gptp.GRANDMASTER, one.port.entity)), data)
        counted = avdecc.counters(AVB_INTERFACE, 0)
        check("its link has come up once, and it has a grandmaster", counted == {0: 1, 1: 0, 5: 1}, counted)
        check("the entity has no counters of its own", avdecc.counters(ENTITY, 0) == {})
        counted = avdecc.counters(CLOCK_DOMAIN, 0)
        check("no clock has come for the clock input", counted == {0: 0, 1: 0}, counted)
        avdecc.told.clear()
        check("but gPTP's has", avdecc.set_clock_source(BY_GPTP) == 0 and soon(
            lambda: avdecc.counters(CLOCK_DOMAIN, 0) == {0: 1, 1: 0}), avdecc.counters(CLOCK_DOMAIN, 0))
        check("which AVDECC is told", avdecc.is_told(GET_COUNTERS, struct.pack(">HH", CLOCK_DOMAIN, 0)), avdecc.told)
        check("until that is not to be used", avdecc.set_clock_source(BY_INPUT) == 0 and soon(
            lambda: avdecc.counters(CLOCK_DOMAIN, 0) == {0: 1, 1: 1}), avdecc.counters(CLOCK_DOMAIN, 0))
        try_streams(avdecc, one, two)
        try_offset(avdecc, one, two)
        try_lock(avdecc, one, two)
        check("the clock can go by gPTP, the sound that comes, or the clock input, as it does at first", [
            avdecc.set_clock_source(source) for source in (BY_INPUT, BY_GPTP, BY_SOUND, 3, BY_INPUT)] == [0, 0, 0, BAD_ARGUMENTS, 0])
        try_identify(avdecc, one)
        try_names(avdecc)
        check("the clock is as it began", avdecc.set_rate(48000)[0] == 0)
        try_restarts(avdecc, one, two)
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
