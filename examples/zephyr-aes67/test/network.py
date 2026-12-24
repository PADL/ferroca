"""A network for devices built for Linux to be on, in a namespace of its own: a bridge, a DHCP server,
and a PTP grandmaster over UDP whose time is nobody else's."""

import os, re, select, socket, struct, subprocess, threading, time

import two_devices

HERE = "192.0.2.1"
AHEAD_BY = 1700000000 * 10**9  # of the host's monotonic clock: see AHEAD_BY in zephyr-avb's clock.c
SO_TIMESTAMPNS = 35
SYNC, DELAY_REQ, FOLLOW_UP, DELAY_RESP, ANNOUNCE = 0, 1, 8, 9, 11


def run(command):
    subprocess.run(command.split(), check=True)


def clock():
    """The grandmaster's."""
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW) + AHEAD_BY


def stamp(ns):
    return struct.pack(">HII", ns // 10**9 >> 32, ns // 10**9 & 0xFFFFFFFF, ns % 10**9)


def multicast(port, group):
    """A socket for a group, on the bridge."""
    result = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    result.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    result.setsockopt(socket.SOL_SOCKET, SO_TIMESTAMPNS, 1)
    result.bind((group, port))
    here = socket.inet_aton(HERE)
    result.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton(group) + here)
    result.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_IF, here)
    result.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_LOOP, 0)
    return result


class Grandmaster(threading.Thread):
    GROUP = "224.0.1.129"

    def __init__(self, identity):
        super().__init__(daemon=True)
        self.identity, self.is_silent, self.ahead = identity, False, 0
        self.event, self.general = multicast(319, self.GROUP), multicast(320, self.GROUP)
        self.start()

    def now(self):
        return clock() + self.ahead

    def message(self, kind, sequence, body, control, interval, flags=0):
        return struct.pack(">BBHBBH12x", kind, 2, 34 + len(body), 0, 0, flags) + self.identity + struct.pack(
            ">HHBb", 1, sequence, control, interval) + body

    def send_sync(self, sequence):
        # when to send what is to be timed: see SENT_EVERY in clock.c
        every = 50_000_000
        time.sleep((every - self.now() % every) / 1e9)
        sent = self.now()
        self.event.sendto(self.message(SYNC, sequence, stamp(0), 0, -3, 0x200), (self.GROUP, 319))
        self.general.sendto(self.message(FOLLOW_UP, sequence, stamp(sent - sent % every), 2, -3), (self.GROUP, 320))

    def run(self):
        sequence, following = 0, time.monotonic()
        while True:
            wait = max(0, following - time.monotonic())
            for ready in select.select([self.event], [], [], wait)[0]:
                message, extra, _, _ = ready.recvmsg(1500, 64)
                if message[0] & 15 != DELAY_REQ or self.is_silent:
                    continue
                seconds, ns = struct.unpack("qq", extra[0][2])
                received = self.now() - (time.time_ns() - seconds * 10**9 - ns)
                body = stamp(received) + message[20:30]
                self.general.sendto(self.message(DELAY_RESP, struct.unpack_from(">H", message, 30)[0], body, 3, 0),
                                    (self.GROUP, 320))
            if time.monotonic() >= following:
                following += 0.125
                sequence = sequence + 1 & 0xFFFF
                if self.is_silent:
                    continue
                if sequence % 8 == 1:
                    # its time is not said to be TAI
                    body = stamp(0) + struct.pack(">hxBBBHB", 37, 100, 6, 0x21, 0x4E5D, 128) + self.identity + bytes([0, 0, 0xA0])
                    self.general.sendto(self.message(ANNOUNCE, sequence // 8, body, 5, 0), (self.GROUP, 320))
                self.send_sync(sequence)


class Dhcp(threading.Thread):
    """Gives out 192.0.2.<the last byte of the MAC address, and 10>."""

    def __init__(self):
        super().__init__(daemon=True)
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        self.socket.bind(("", 67))
        self.start()

    def run(self):
        while True:
            request = self.socket.recv(1500)
            options, asked = request[240:], None
            while options and options[0] != 255:
                if options[0] == 53:
                    asked = options[2]
                options = options[1:] if options[0] == 0 else options[2 + options[1]:]
            if asked not in (1, 3):  # DISCOVER, REQUEST
                continue
            here = socket.inet_aton(HERE)
            yours = socket.inet_aton(f"192.0.2.{10 + request[33]}")
            reply = bytes([2]) + request[1:12] + bytes(4) + yours + here + request[24:236] + b"\x63\x82\x53\x63"
            reply += bytes([53, 1, 2 if asked == 1 else 5, 54, 4]) + here + bytes([1, 4, 255, 255, 255, 0, 3, 4]) + here
            reply += bytes([51, 4]) + struct.pack(">I", 3600) + b"\xff"
            self.socket.sendto(reply.ljust(300, b"\0"), ("255.255.255.255", 68))


class Device:
    def __init__(self, number, program, *options):
        self.number, self.address, self.log = number, f"192.0.2.{10 + number}", []
        run(f"ip tuntap add zeth{number} mode tap")
        self.process = subprocess.Popen(
            [program, f"-eth-if=zeth{number}", f"-mac-addr=52:54:00:00:00:0{number}", *options],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        run(f"ip link set zeth{number} master br0 up")
        self.reader = threading.Thread(target=self.read_console, daemon=True)
        self.reader.start()

    def stop(self):
        self.process.terminate()
        self.reader.join()  # or it may be printing when Python ends, which aborts that

    def read_console(self):
        for line in self.process.stdout:
            text = line.decode(errors="replace").strip()
            self.log.append(text)
            if not text.startswith(("clock:", "launch: packets")):
                print(f"     {self.number}: {text[:200]}", flush=True)

    def wait_until_listening(self):
        until = time.monotonic() + 15
        while not any("listening" in line for line in list(self.log)):
            if time.monotonic() > until:
                raise SystemExit(f"device {self.number} does not listen")
            time.sleep(0.05)

    def error(self):
        """How far its clock is from this one's, in microseconds, as last said."""
        said = [int(found[1]) for found in (re.match(r"clock: (-?\d+)", line) for line in list(self.log)) if found]
        return said[-1] if said else None

    def has_launch_times(self):
        """Whether it was built with the examples' module's test/simulated/launch.conf."""
        return "launch: simulated" in self.log

    def check_launches(self):
        left = [int(found[1]) for found in (re.match(r"launch: packets came (-?\d+)", line) for line in list(self.log)) if found]
        if self.has_launch_times():
            two_devices.check(f"device {self.number} made packets before they were to go", len(left) > 5 and min(left) > 0, left)

    def next_error(self):
        """The first that it says from now on, which it does every second."""
        lines = [line for line in self.log if line.startswith("clock:")]
        while len([line for line in self.log if line.startswith("clock:")]) == len(lines):
            time.sleep(0.01)
        return self.error()


def start():
    for command in ("ip link set lo up", "ip link add br0 type bridge mcast_snooping 0 forward_delay 0",
                    f"ip address add {HERE}/24 dev br0", "ip link set br0 up",
                    "ip route add 255.255.255.255/32 dev br0"):
        run(command)
    return Dhcp()
