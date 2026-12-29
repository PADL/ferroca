#!/usr/bin/env python3
"""Runs two of the device on a cable between them, connects them with OCA, and checks every
sample that each one plays:

    unshare -rn test/two_devices.py target/debug/ferroca-aes67

Each is in a network namespace of its own, so this needs neither root nor a network. The samples
that they send say which they are, so one that is lost, repeated, late or in the wrong channel
shows. The two share this machine's clock, as PTP would have two machines do.

With RATE=96000 before it, this and the other tests here have the devices begin at that rate.
"""

import array, contextlib, os, re, signal, socket, struct, subprocess, sys, tempfile, threading, time

RATE, CHANNELS = int(os.environ.get("RATE", 48000)), 2
LINK_OFFSET = 20  # ms: generous, as the machine may be busy
STREAMS, REGISTRY, PTP, NOTIFIER = 4097, 4098, 4099, 4101  # the media clock is next to PTP
INPUT, OUTPUT = 1, 1001
SET_READY, CONNECT, CONNECT_AND_START, DISCONNECT, STOP_AND_DISCONNECT, START, STOP = range(1, 8)
NOT_READY, READY, CONNECTED, RUNNING = range(1, 5)
OK, BAD_FORMAT, BAD_ONO, PARAMETER_ERROR, OUT_OF_RANGE, INVALID_REQUEST = 0, 4, 5, 6, 7, 9
LOCKED, UNLOCKED, INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY, RECEIVED = 1, 2, 3, 4, 9, 10, 11, 12
BY_ORDINAL = 1
UNSYNCHRONIZED, SYNCHRONIZING, SYNCHRONIZED = 1, 2, 3
failures = 0


def check(what, is_so, detail=""):
    global failures
    failures += not is_so
    print("ok  " if is_so else "FAIL", what, "" if is_so else detail, flush=True)


def now():
    return time.clock_gettime_ns(time.CLOCK_TAI) * RATE // 10**9


def expected(index, channel):
    """The sample that the device sends, in the top 24 bits of 32, and signed."""
    sample = (index << 4 | channel) << 8 & 0xFFFFFFFF
    return sample - (1 << 32) if sample >> 31 else sample


def read_runs(path, start):
    """What was played from `start` bytes into a recording on, as runs of silence, and of samples in order, by how
    many frames there are in each. They say of themselves which they are, but for the highest bits of that. Also
    returns the last one's."""
    samples = array.array("i")
    with open(path, "rb") as file:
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
    return runs, last


def string(text):
    return struct.pack(">H", len(text)) + text.encode()


class Reader:
    def __init__(self, data):
        self.data = data

    def take(self, form):
        values = struct.unpack_from(">" + form, self.data)
        self.data = self.data[struct.calcsize(">" + form):]
        return values if len(values) > 1 else values[0]

    def blob(self):
        length = self.take("H")
        data, self.data = self.data[:length], self.data[length:]
        return data


class Ptp4l(threading.Thread):
    """Says what ptp4l would, of a clock with one port."""

    UNCALIBRATED, SLAVE = 8, 9

    def __init__(self, path, grandmaster, namespace="self"):
        super().__init__(daemon=True)
        self.namespace, self.is_open = f"/proc/{namespace}/ns/net", threading.Event()
        self.path = path
        self.grandmaster, self.state = grandmaster, self.UNCALIBRATED
        self.ahead = 0  # how far, in nanoseconds, its time is ahead of the system's
        self.start()
        self.is_open.wait(5)

    def run(self):
        # the device's address is one that is only known in its own
        with open(self.namespace) as namespace:
            os.setns(namespace.fileno(), os.CLONE_NEWNET)
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        self.socket.bind(self.path)
        self.is_open.set()
        while True:
            message, sender = self.socket.recvfrom(1500)
            data = {
                0x2000: bytes([0, 0, 0, 1]) + bytes(6) + b"\x02\x00\x00\xff\xfe\x00\x00\x01" + bytes(2),
                0x2002: bytes(24) + self.grandmaster,
                0x2003: struct.pack(">hBB", 37, 0, 0xA0),
                0x2004: bytes(10) + bytes([self.state]) + bytes(15),
                0xC000: struct.pack(">qq22xI", -self.ahead, time.time_ns(), 1) + self.grandmaster,
                0xC001: struct.pack(">4xhBB", 37, 0, 0xA0),
            }[struct.unpack_from(">H", message, 52)[0]]
            if message[4] == 0:  # its domain
                self.socket.sendto(message[:46] + b"\2" + message[47:] + data, sender)


class Controller:
    """As much of OCP.1 as this needs."""

    def __init__(self, address):
        self.socket = socket.create_connection((address, 65000), 5)
        self.unread = b""
        self.told = {STREAMS: [], NOTIFIER: []}  # by whom, and not yet looked at

    def receive(self):
        """One message. If this times out, what has come of it is kept."""
        while True:
            if len(self.unread) >= 10:
                _, _, size, kind, _ = struct.unpack(">BHIBH", self.unread[:10])
                if len(self.unread) > size:
                    break
            more = self.socket.recv(65536)
            if not more:
                raise EOFError("the device closed the connection")
            self.unread += more
        data, self.unread = self.unread[10:1 + size], self.unread[1 + size:]
        if kind == 5:
            # its size, whose it is, which event, and how it is sent
            _, emitter, _, _ = struct.unpack_from(">IIIB", data)
            self.told[emitter].append(data[4 + 4 + 4 + 1:])
        return kind, data

    def call(self, target, method, count, parameters=b""):
        """Returns the status, and what else is returned."""
        command = struct.pack(">IIIHHB", 17 + len(parameters), 1, target, *method, count) + parameters
        self.socket.sendall(struct.pack(">BHIBH", 0x3B, 1, 9 + len(command), 1, 1) + command)
        while True:
            kind, data = self.receive()
            if kind == 3:
                return data[8], Reader(data[10:])

    def subscribe(self, events=((STREAMS, 1), (NOTIFIER, 3))):
        """To changes of the streams' properties, and to what is counted, or to other objects' events."""
        for emitter, level in events:
            self.told[emitter] = []
            check(f"{emitter} can be subscribed to",
                  self.call(4, (3, 8), 3, struct.pack(">IHHBH", emitter, level, 1, 1, 0))[0] == OK)

    def wait_until_told(self, is_so, seconds=3):
        """Whether a change of the endpoints' states is told of that `is_so`."""
        def is_told(reader):
            if reader.take("HH") != (3, 11):
                return False
            return is_so({reader.take("I"): reader.take("BH") for _ in range(reader.take("H"))})
        return self.wait_told(STREAMS, is_told, seconds)

    def wait_until_counted(self, counter, value, seconds=3):
        """Whether the notifier tells of just that."""
        def is_told(reader):
            if reader.take("H") != 1:
                return False
            reader.blob()  # which set it is in
            return reader.take("HQ") == (counter, value)
        return self.wait_told(NOTIFIER, is_told, seconds)

    def wait_told(self, emitter, is_told, seconds):
        until = time.monotonic() + seconds
        while time.monotonic() < until:
            while self.told[emitter]:
                if is_told(Reader(self.told[emitter].pop(0))):
                    return True
            self.socket.settimeout(max(0.01, until - time.monotonic()))
            try:
                self.receive()
            except TimeoutError:
                return False
            finally:
                self.socket.settimeout(5)
        return False


class Device:
    time_source = PTP

    def __init__(self, number, program, folder, inside=(), options=()):
        self.number, self.inside = number, list(inside)
        self.recording = f"{folder}/{number}.raw"
        self.ptp4l = f"{folder}/ptp4l{number}"
        self.name = ["desk", "stage"][number - 1]
        self.group = f"239.69.70.{number}"
        for command in ("ip link set lo up", f"ip address add 192.0.2.{number}/24 dev cable{number}",
                        f"ip link set cable{number} up"):
            subprocess.run(self.inside + command.split(), check=True)
        self.process = subprocess.Popen(
            self.inside + [program, "--name", self.name, "--ptp4l", self.ptp4l, "--send-to", self.group, "--channels", str(CHANNELS), "--link-offset",
                           str(LINK_OFFSET), "--rate", str(RATE), "--record", self.recording, *options, f"cable{number}"],
            stdout=subprocess.PIPE, text=True)
        self.start = int(re.search(r"\d+", self.process.stdout.readline())[0])
        self.started_at = now()
        assert self.process.stdout.readline().startswith("listening")

    def connect(self):
        self.controller = Controller(f"192.0.2.{self.number}")

    def configure(self, endpoint, sdp, kind=0, media=""):
        parameters = struct.pack(">I", endpoint) + string(sdp) + bytes([kind]) + string(media)
        return self.controller.call(STREAMS, (4, 5), 4, parameters)[0]

    def apply(self, endpoint, command):
        return self.controller.call(STREAMS, (3, 27), 2, struct.pack(">IB", endpoint, command))[0]

    def do(self, endpoint, *commands):
        for command in commands:
            status = self.apply(endpoint, command)
            check(f"device {self.number}: endpoint {endpoint}, command {command}", status == OK, status)

    def state(self, endpoint):
        """And its error."""
        return self.controller.call(STREAMS, (3, 24), 1, struct.pack(">I", endpoint))[1].take("BH")

    def sdp(self):
        """The output's: past the rest of its endpoint, there being only one such string."""
        data = self.controller.call(STREAMS, (3, 22), 1, struct.pack(">I", OUTPUT))[1].data
        start = data.find(b"v=0")
        return Reader(data[start - 2:]).blob().decode() if start >= 0 else ""

    def sources(self):
        """The SDP of each stream that it has heard of, by name."""
        reader = self.controller.call(REGISTRY, (3, 1), 0)[1]
        sources = {}
        for _ in range(reader.take("H")):
            name = reader.blob().decode()
            for _ in range(reader.take("H")):
                reader.take("B")
                reader.blob()
                reader.take("H")
            reader.take("Bf")  # direction, and alignment level
            reader.take("B")  # frame format, then the rest of the mode
            reader.blob()
            reader.take("fHf")
            reader.take("BB")  # security, and how it is cast
            reader.blob()
            sources[name] = reader.blob().decode()
            reader.take("B")  # which stream in the SDP, by what, and its SIP address
            reader.blob()
            reader.blob()
            reader.blob()
            reader.take("BQI")
        return sources

    def ptp(self):
        """How it keeps to PTP, and what the clock is."""
        status = self.controller.call(self.time_source, (3, 10), 0)[1].take("B")
        return status, self.controller.call(self.time_source, (3, 4), 0)[1].blob().decode()

    def rate(self):
        """How many samples there are in a second."""
        return self.controller.call(self.time_source + 1, (3, 3), 0)[1].take("4fI")[0]

    def rates(self):
        """And how many there could be."""
        reader = self.controller.call(self.time_source + 1, (3, 7), 0)[1]
        return [reader.take("4f")[0] for _ in range(reader.take("H")) for _ in range(reader.take("IH")[1])]

    def set_rate(self, rate, source=None):
        return self.controller.call(self.time_source + 1, (3, 4), 2, struct.pack(
            ">4fI", rate, 0, 0, 0, source or self.time_source))[0]

    def attach(self, counter):
        """Has the notifier tell of each count of one of the input's counters."""
        filter = struct.pack(">QBfQ", 0, 0, 0, 1)
        return self.controller.call(NOTIFIER, (3, 3), 1, filter)[0] == OK and self.controller.call(
            STREAMS, (3, 37), 3, struct.pack(">IHI", INPUT, counter, NOTIFIER))[0] == OK

    def counters(self, endpoint=INPUT):
        reader = self.controller.call(STREAMS, (3, 35), 1, struct.pack(">I", endpoint))[1]
        reader.blob()
        counters = {}
        for _ in range(reader.take("H")):
            counter, value, _ = reader.take("HQQ")
            counters[counter] = value
            reader.blob()
            for _ in range(reader.take("H")):
                reader.take("I")  # its notifiers
        return counters

    def has_joined(self, group):
        groups = subprocess.run(self.inside + ["cat", "/proc/net/igmp"], capture_output=True, text=True).stdout
        return bytes(reversed([int(byte) for byte in group.split(".")])).hex().upper() in groups

    def close(self):
        """Ends it, and returns what it played as runs of silence and of the right samples, each
        with the index it starts at. A run of anything else is a failure."""
        self.process.send_signal(signal.SIGTERM)
        check(f"device {self.number} ends", self.process.wait(5) == 0)
        samples = array.array("i")
        with open(self.recording, "rb") as file:
            samples.frombytes(file.read())
        runs = []
        for frame in range(len(samples) // CHANNELS):
            index = self.start + frame
            values = samples[frame * CHANNELS:(frame + 1) * CHANNELS]
            kind = "wrong"
            if not any(values):
                kind = "silence"
            elif all(value == expected(index, channel) for channel, value in enumerate(values)):
                kind = "right"
            if not runs or runs[-1][0] != kind:
                runs.append([kind, index, 0])
            runs[-1][2] += 1
        return runs


def soon(is_so, seconds=3):
    """Whether something is so before long."""
    until = time.monotonic() + seconds
    while not is_so():
        if time.monotonic() > until:
            return False
        time.sleep(0.05)
    return True


def found_by_mdns():
    """Whichever of the two answer for their service on the cable."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as browser:
        browser.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, socket.inet_aton("192.0.2.1"))
        browser.settimeout(0.5)
        question = b"\4_oca\4_tcp\5local\0" + struct.pack(">HH", 12, 1)
        browser.sendto(struct.pack(">6H", 0, 0, 1, 0, 0, 0) + question, ("224.0.0.251", 5353))
        found = set()
        try:
            while True:
                answer, (address, _) = browser.recvfrom(9000)
                found |= {name for name, host in (("desk", "192.0.2.1"), ("stage", "192.0.2.2"))
                          if host == address and bytes([len(name)]) + name.encode() in answer}
        except TimeoutError:
            return found


@contextlib.contextmanager
def another_namespace():
    """A network namespace at the end of a cable from this one, given as what runs a command in it."""
    other = subprocess.Popen(["unshare", "-n", "sleep", "infinity"])
    try:
        here = os.readlink("/proc/self/ns/net")
        while os.readlink(f"/proc/{other.pid}/ns/net") == here:
            time.sleep(0.01)
        subprocess.run("ip link add cable1 type veth peer name cable2 netns".split() + [str(other.pid)], check=True)
        yield ["nsenter", "-n", "-t", str(other.pid)]
    finally:
        other.kill()


def check_played(device, seconds):
    """Closes a device, and checks that it has played this many times, for at least so long."""
    runs = device.close()
    shape = [(kind, length) for kind, _, length in runs]
    played = [length / RATE for kind, length in shape if kind == "right"]
    check(f"device {device.number}: every sample is the right one, in its place", all(
        kind != "wrong" for kind, _ in shape), shape)
    check(f"device {device.number}: it played {len(seconds)} times without a break", len(played) == len(seconds) and all(
        is_for > least * 0.9 for is_for, least in zip(played, seconds)), shape)
    print("    ", ", ".join(f"{length / RATE:.3f} s {'of audio' if kind == 'right' else kind}" for kind, length in shape))


def main(program, run=None, options=()):
    """Has `run`, or what is below, test two of it."""
    run = run or test
    with tempfile.TemporaryDirectory() as folder, another_namespace() as there:
        devices = []
        try:
            for number, inside in (1, ()), (2, there):
                devices.append(Device(number, program, folder, inside, options))
            run(*devices)
        finally:
            for device in devices:
                device.process.kill()  # unless it has ended already
    print(f"{failures} failed" if failures else "all passed")
    return failures != 0


def test(one, two):
    behind = one.started_at - one.start
    check("it plays the link offset behind the time", 0 <= behind - LINK_OFFSET * RATE // 1000 < 50 * RATE // 1000, behind)
    for device in (one, two):
        device.connect()
    check("each is found by mDNS", soon(lambda: found_by_mdns() == {"desk", "stage"}, 10), found_by_mdns())
    one.controller.subscribe()
    check("an input is not ready, and an output is", (one.state(INPUT)[0], one.state(OUTPUT)[0]) == (NOT_READY, READY))
    check("an input with no SDP is refused", one.apply(INPUT, CONNECT) == INVALID_REQUEST)

    for device in (one, two):
        device.do(OUTPUT, CONNECT)
    sdp = {device: device.sdp() for device in (one, two)}
    check("the SDP says where and what", all(line in sdp[one] for line in (
        "s=desk", "c=IN IP4 239.69.70.1", "a=ts-refclk:localmac=", f"a=rtpmap:96 L24/{RATE}/2", "a=ptime:1", "a=mediaclk:direct=0")), sdp[one])

    # by SAP, each hears of both
    everything = {"desk": sdp[one], "stage": sdp[two]}
    for device in (one, two):
        check(f"device {device.number} knows of both streams", soon(lambda: device.sources() == everything),
              device.sources())

    # each to receive the other, whose stream is the second that one of them is told of
    session, media = sdp[two].split("m=", 1)
    film = "m=video 6000 RTP/AVP 98\r\nc=IN IP4 239.69.70.9/32\r\na=rtpmap:98 raw/90000\r\n"
    check("an SDP of two streams is refused", one.configure(INPUT, session + film + "m=" + media) == PARAMETER_ERROR)
    check("unless one is chosen", one.configure(INPUT, session + film + "m=" + media, BY_ORDINAL, "2") == OK)
    check("a stream that is known by name is accepted", two.configure(INPUT, two.sources()["desk"]) == OK)
    for device, sender in ((one, two), (two, one)):
        check("the group is not joined yet", not device.has_joined(sender.group))
        device.do(INPUT, CONNECT)
        check("the group is joined", device.has_joined(sender.group))
        sender.do(OUTPUT, START)
    time.sleep(1)
    check("connected, it hears the stream", one.state(INPUT) == (CONNECTED, 0) and one.counters()[RECEIVED] > 500,
          (one.state(INPUT), one.counters()))

    one.do(INPUT, START)
    two.do(INPUT, START)
    time.sleep(2)

    # none of these is to disturb what is playing
    for what, text, status in (
            ("no SDP", "What?", BAD_FORMAT),
            ("an SDP of nothing", "v=0\r\no=- 1 1 IN IP4 192.0.2.2\r\ns=-\r\nt=0 0\r\n", BAD_FORMAT),
            ("a film", session + film, PARAMETER_ERROR),
            ("another rate", sdp[two].replace(str(RATE), str(48000 + 96000 - RATE)), PARAMETER_ERROR),
            ("another encoding", sdp[two].replace("L24", "opus"), PARAMETER_ERROR),
            ("too many channels", sdp[two].replace(f"{RATE}/2", f"{RATE}/9"), PARAMETER_ERROR),
            ("too long a packet", sdp[two].replace("ptime:1", "ptime:20"), PARAMETER_ERROR),
            ("another clock", sdp[two].replace("direct=0", "sender"), PARAMETER_ERROR)):
        refused = one.configure(INPUT, text)
        check(f"{what} is refused", refused == status, refused)
    time.sleep(2)
    for device in (one, two):
        counters = device.counters()
        check(f"device {device.number} has lost nothing", device.state(INPUT) == (RUNNING, 0) and counters[LOCKED] == 1
              and not any(counters[bad] for bad in (UNLOCKED, INTERRUPTED, GAPS, UNSUPPORTED, LATE, EARLY)), counters)

    # nor is a change of clock, which only the SDP shows
    check("without ptp4l, it follows no clock", one.ptp() == (UNSYNCHRONIZED, ""), one.ptp())
    ptp4l = Ptp4l(one.ptp4l, b"\x00\x1d\xc1\xff\xfe\x12\x34\x56")
    clock = "ptp=IEEE1588-2008:00-1D-C1-FF-FE-12-34-56:0"
    check("it asks ptp4l for its clock", soon(lambda: one.ptp() == (SYNCHRONIZING, clock)), one.ptp())
    check("but does not name it until it is synchronized", one.sdp() == sdp[one], one.sdp())
    ptp4l.state = Ptp4l.SLAVE
    check("then its SDP does", soon(lambda: f"a=ts-refclk:{clock}\r\n" in one.sdp()), one.sdp())
    check("and it says that it is synchronized", one.ptp() == (SYNCHRONIZED, clock), one.ptp())
    check("and the other device hears of that", soon(lambda: two.sources()["desk"] == one.sdp()), two.sources())

    one.do(INPUT, STOP)
    check("stopped, it is still joined", one.state(INPUT)[0] == CONNECTED and one.has_joined(two.group))
    time.sleep(0.5)
    one.do(INPUT, START)
    time.sleep(1)

    check("a notifier can be attached to a counter", one.attach(INTERRUPTED))
    one.controller.told[STREAMS].clear()
    two.do(OUTPUT, STOP)
    check("controllers are told that the stream was interrupted",
          one.controller.wait_until_told(lambda states: states[INPUT] == (RUNNING, 1)))
    time.sleep(1.3)
    counters = one.counters()
    check("and so does the notifier", one.controller.wait_until_counted(INTERRUPTED, 1))
    check("and it is counted", counters[INTERRUPTED] == 1 and counters[UNLOCKED] == 1, counters)
    two.do(OUTPUT, START)
    check("and that it is back", one.controller.wait_until_told(lambda states: states[INPUT] == (RUNNING, 0)))
    check("the output has counted its starts", (two.counters(OUTPUT)[1], two.counters(OUTPUT)[2]) == (2, 1))
    time.sleep(1)

    received = one.counters()[RECEIVED]
    check("another SDP is accepted", one.configure(INPUT, sdp[two]) == OK)
    check("and disconnects it", one.state(INPUT) == (READY, 0) and not one.has_joined(two.group))
    time.sleep(0.5)
    one.do(INPUT, CONNECT_AND_START)
    time.sleep(1)
    one.do(INPUT, STOP_AND_DISCONNECT)
    check("disconnected, it leaves the group", one.state(INPUT)[0] == READY and not one.has_joined(two.group))
    time.sleep(0.2)
    counters = one.counters()
    check("what is counted does not start again", counters[RECEIVED] >= received + 900 and counters[LOCKED] == 3, counters)
    check("no SDP forgets the stream", one.configure(INPUT, "") == OK and one.state(INPUT)[0] == NOT_READY)
    two.do(OUTPUT, DISCONNECT)
    check("an output that is not connected has no SDP", two.sdp() == "")
    check("and is not announced", soon(lambda: list(one.sources()) == ["desk"]), one.sources())

    check_played(one, (4, 1, 1, 1))
    check_played(two, (9,))


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1])))
