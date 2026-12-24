#!/usr/bin/env python3
"""Runs two of the device, built for Linux, on a switch that has a gPTP grandmaster:

    west build -b native_sim/native/64 -d /tmp/ferroca-avb-linux <this example>
    unshare -rn test/gptp.py /tmp/ferroca-avb-linux

This is the switch. As one does, it answers and originates gPTP on each port by itself, and
forwards the rest. Each device's console says how far its clock is from this one's.
"""

import os, re, select, signal, socket, struct, subprocess, sys, time

GRANDMASTER, ANOTHER = 0x02000000FFFE00AA, 0x02000000FFFE00BB
GPTP = 0x88F7
SO_TIMESTAMPNS = 35
SYNC, PDELAY_REQ, PDELAY_RESP, FOLLOW_UP, PDELAY_RESP_FOLLOW_UP, ANNOUNCE = 0, 2, 3, 8, 10, 11


def clock():
    """The grandmaster's: see AHEAD_BY in clock.c."""
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW) + 1700000000 * 10**9


def wait_to_send():
    """When to send what is to be timed: see SENT_EVERY in clock.c."""
    every = 50_000_000
    now = clock()
    if now % every > every // 25:
        time.sleep((every - now % every) / 1e9)
        now = clock()
    return now - now % every


def stamp(ns):
    return struct.pack(">HII", ns // 10**9 >> 32, ns // 10**9 & 0xFFFFFFFF, ns % 10**9)


def unstamp(data):
    high, low, ns = struct.unpack(">HII", data[:10])
    return (high << 32 | low) * 10**9 + ns


class Port:
    """One of the switch's, with a device on it."""

    def __init__(self, number, program):
        self.number, self.name = number, f"zeth{number}"
        self.mac = bytes([2, 0, 0, 0, 0, 0xA0 + number])
        self.grandmaster = GRANDMASTER
        self.console, self.log, self.delays, self.asked = b"", [], [], {}
        subprocess.run(["ip", "tuntap", "add", self.name, "mode", "tap"], check=True)
        self.entity = 0x525400FFFE000000 | number
        self.device = subprocess.Popen(
            [program, f"-eth-if={self.name}", f"-mac-addr=52:54:00:00:00:0{number}"],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        os.set_blocking(self.device.stdout.fileno(), False)
        subprocess.run(["ip", "link", "set", self.name, "up"], check=True)
        self.socket = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
        self.socket.setsockopt(socket.SOL_SOCKET, SO_TIMESTAMPNS, 1)
        self.socket.bind((self.name, 0))
        self.sequence = 0

    def send(self, kind, sequence, body, interval=0x7F, flags=0):
        header = struct.pack(">BBHBBHQIQHHBB", 0x10 | kind, 2, 34 + len(body), 0, 0, flags | 8, 0, 0,
                             0x02000000FFFE0001, self.number, sequence, 5, interval & 0xFF)
        frame = bytes.fromhex("0180c200000e") + self.mac + struct.pack(">H", GPTP) + header + body
        sent = wait_to_send() if kind < 8 else 0
        try:
            self.socket.send(frame)
        except OSError:
            pass  # the device is not up yet, or has gone
        return sent

    def every_eighth(self, count):
        if self.grandmaster is None:
            return
        self.sequence += 1
        sent = self.send(SYNC, self.sequence, bytes(10), -3, 0x200)
        rate = struct.pack(">HH3s3sIH12sI", 3, 28, b"\0\x80\xc2", b"\0\0\1", 0, 0, bytes(12), 0)
        self.send(FOLLOW_UP, self.sequence, stamp(sent) + rate, -3)
        if count % 8 == 0:
            quality = struct.pack(">HBBBBHBQHB", 37, 0, 1, 6, 0x21, 0x436A, 1, self.grandmaster, 0, 0x20)
            path = struct.pack(">HHQ", 8, 8, self.grandmaster)
            self.send(ANNOUNCE, self.sequence & 0xFFFF, bytes(10) + quality + path, 0)
            self.asked[self.sequence] = [self.send(PDELAY_REQ, self.sequence, bytes(20), 0)]

    def receive_gptp(self, message, received):
        kind, sequence = message[0] & 15, struct.unpack(">H", message[30:32])[0]
        if kind == PDELAY_REQ and self.grandmaster is not None:
            who = message[20:30]
            sent = self.send(PDELAY_RESP, sequence, stamp(received) + who, flags=0x200)
            self.send(PDELAY_RESP_FOLLOW_UP, sequence, stamp(sent) + who)
        elif kind == PDELAY_RESP and sequence in self.asked:
            self.asked[sequence] += [unstamp(message[34:]), received]
        elif kind == PDELAY_RESP_FOLLOW_UP and len(self.asked.get(sequence, [])) == 3:
            asked, heard, answered = self.asked.pop(sequence)
            self.delays.append((answered - asked - (unstamp(message[34:]) - heard)) / 2)

    def read_console(self):
        self.console += self.device.stdout.read() or b""
        *lines, self.console = self.console.split(b"\n")
        for line in lines:
            text = line.decode(errors="replace").strip()
            self.log.append(text)
            if not text.startswith("clock:") or VERBOSE:
                print(f"{time.time() - START:5.1f} {self.number}: {text[:150]}")

    def last(self, prefix):
        return next((line for line in reversed(self.log) if line.startswith(prefix)), "")

    def error(self):
        """How far its clock is from the switch's, in microseconds."""
        found = re.match(r"clock: (-?\d+)", self.last("clock:"))
        return int(found[1]) if found else None


class Switch:
    def __init__(self, program):
        self.ports = [Port(1, program), Port(2, program)]
        self.next, self.count = time.time(), 0
        self.is_joined = True

    def step(self):
        sockets = {port.socket: port for port in self.ports}
        consoles = {port.device.stdout: port for port in self.ports}
        ready, _, _ = select.select([*sockets, *consoles], [], [], max(0, self.next - time.time()))
        for item in ready:
            if item in consoles:
                consoles[item].read_console()
                continue
            port = sockets[item]
            frame, extra, _, address = item.recvmsg(2000, 64)
            # by the kernel's clock, as this may have been waiting to send something
            seconds, ns = struct.unpack("qq", extra[0][2])
            received = clock() - (time.time_ns() - seconds * 10**9 - ns)
            if address[2] == socket.PACKET_OUTGOING:
                continue
            if frame[12:14] == struct.pack(">H", GPTP):
                port.receive_gptp(frame[14:], received)
            elif self.is_joined:
                for other in self.ports:
                    if other is not port:
                        other.socket.send(frame)
        if time.time() >= self.next:
            self.next += 0.125
            for port in self.ports:
                port.every_eighth(self.count)
            self.count += 1

    def wait(self, what, seconds, condition):
        end, begun = time.time() + seconds, time.time()
        while not condition():
            if time.time() > end or any(port.device.poll() is not None for port in self.ports):
                raise SystemExit(f"FAILED: {what}, in {seconds} s")
            self.step()
        print(f"ok: {what}, after {time.time() - begun:.1f} s")

    def run(self, seconds):
        end = time.time() + seconds
        while time.time() < end:
            self.step()

    def command(self, kind, talker=0):
        """An AVDECC controller's, of the first device's input: BIND_RX is 6 and UNBIND_RX 8."""
        message = struct.pack(">BBHQQQQHH6sHHHHH", 0xFC, kind, 44, 0, 0x99, talker,
                              self.ports[0].entity, 0, 0, bytes(6), 0, 1, 0, 0, 0)
        self.ports[0].socket.send(bytes.fromhex("91e0f0010000 020000000099 22f0") + message)


VERBOSE = "-v" in sys.argv
START = time.time()
switch = Switch(os.path.join(sys.argv[1], "zephyr/zephyr.exe"))
one, two = switch.ports
try:
    hexed = f"{GRANDMASTER:x}"
    switch.wait("both are synchronized to the grandmaster", 15, lambda: all(
        hexed in port.last("time:") and "is_synchronized: true" in port.last("time:")
        and "is_capable: true" in port.last("time:") for port in switch.ports))
    switch.wait("both clocks are within 200 us of its", 15, lambda: all(
        port.error() is not None and abs(port.error()) < 200 for port in switch.ports))
    errors = []
    for _ in range(10):
        switch.run(1)
        errors += [port.error() for port in switch.ports]
    assert all(abs(error) < 200 for error in errors), errors
    print(f"ok: and stay so: {min(errors)} to {max(errors)} us over 10 s")
    delays = [delay / 1000 for delay in one.delays[2:]]
    assert delays and all(-2000 < delay < 5000 for delay in delays), delays
    print(f"ok: the switch measures the link too: {min(delays):.0f} to {max(delays):.0f} us")

    switch.command(6, two.entity)
    switch.wait("an input is connected to a talker that shares its grandmaster", 8,
                lambda: "Reserved" in one.last("input:"))
    switch.command(8)
    switch.wait("and disconnected", 3, lambda: one.last("input:").endswith("unbound"))

    # a bind probes at once, whoever's time the talker has, but one that turns up later has to
    # share a grandmaster
    switch.is_joined = False
    switch.command(6, two.entity)
    switch.wait("an input waits for a talker that does not answer", 5,
                lambda: "Awaiting" in one.last("input:"))
    two.grandmaster = ANOTHER
    switch.wait("a new grandmaster is noticed", 5, lambda: f"{ANOTHER:x}" in two.last("time:"))
    switch.is_joined = True
    switch.run(12)
    assert "Awaiting" in one.last("input:"), one.last("input:")
    print("ok: the input is not connected when it turns up with another grandmaster")
    two.grandmaster = GRANDMASTER
    switch.wait("but is once they share one", 12, lambda: "Reserved" in one.last("input:"))

    # what comes while it is paused is all there at once when it resumes
    one.device.send_signal(signal.SIGSTOP)
    switch.run(4)
    one.device.send_signal(signal.SIGCONT)
    heard = len(one.delays)
    switch.wait("one that was paused catches up", 15, lambda: len(one.delays) > heard + 3
                and "is_synchronized: true" in one.last("time:") and abs(one.error()) < 200
                and "Reserved" in one.last("input:"))

    two.grandmaster = None
    switch.wait("a grandmaster that goes silent is given up", 8, lambda:
                "grandmaster: 0" in two.last("time:") and "is_synchronized: false" in two.last("time:"))
finally:
    for port in switch.ports:
        port.device.terminate()
