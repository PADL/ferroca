#!/usr/bin/env python3
"""Runs two of the device on a cable between them, and checks every sample each one plays:

    unshare -rn test/two_devices.py target/debug/ferroca-aes67

Each is in a network namespace of its own, so this needs neither root nor a network. The samples
that they send say which they are, so one that is lost, repeated, late or in the wrong channel
shows. The two share this machine's clock, as PTP would have two machines do.
"""

import array, os, re, subprocess, sys, tempfile, time

RATE, CHANNELS = 48000, 2
LINK_OFFSET = 20  # ms: generous, as the machine may be busy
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


class Device:
    def __init__(self, number, program, folder, inside=()):
        self.number, self.folder, self.inside = number, folder, list(inside)
        self.recording = f"{folder}/{number}.raw"
        self.group = f"239.69.70.{number}"
        for command in (f"ip address add 192.0.2.{number}/24 dev cable{number}",
                        f"ip link set cable{number} up"):
            subprocess.run(self.inside + command.split(), check=True)
        self.process = subprocess.Popen(
            self.inside + [program, "--send-to", self.group, "--channels", str(CHANNELS), "--link-offset",
                           str(LINK_OFFSET), "--record", self.recording, f"cable{number}"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
        self.start = int(re.search(r"\d+", self.process.stdout.readline())[0])
        self.started_at = now()
        assert self.process.stdout.readline() == "ready\n"

    def ask(self, command):
        self.process.stdin.write(command + "\n")
        lines = []
        while True:
            line = self.process.stdout.readline()
            assert line, f"device {self.number} has gone"
            if line == "ok\n" or line.startswith("error"):
                return line.strip(), "".join(lines)
            lines.append(line)

    def do(self, *commands):
        for command in commands:
            answer, _ = self.ask(command)
            check(f"device {self.number}: {command.replace(self.folder + '/', '')}", answer == "ok", answer)

    def is_refused(self, command, why):
        answer, _ = self.ask(command)
        check(f"device {self.number}: {command.replace(self.folder + '/', '')} is refused: {why}",
              answer.startswith(f"error: {why}"), answer)

    def status(self, end="input"):
        text = self.ask(f"{end} status")[1]
        return {name: float(value) if value[0].isdigit() else value == "true"
                for name, value in re.findall(r"(\w+): ([\w.]+)", text)}

    def is_in(self, group):
        groups = subprocess.run(self.inside + ["cat", "/proc/net/igmp"], capture_output=True, text=True).stdout
        return bytes(reversed([int(byte) for byte in group.split(".")])).hex().upper() in groups

    def write(self, name, text):
        with open(f"{self.folder}/{name}", "w", newline="") as file:
            file.write(text)
        return f"{self.folder}/{name}"

    def close(self):
        """Ends it, and returns what it played as runs of silence and of the right samples, each
        with the index it starts at. A run of anything else is a failure."""
        self.process.stdin.close()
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


def main(program):
    with tempfile.TemporaryDirectory() as folder:
        other = subprocess.Popen(["unshare", "-n", "sleep", "infinity"])
        try:
            here = os.readlink("/proc/self/ns/net")
            while os.readlink(f"/proc/{other.pid}/ns/net") == here:
                time.sleep(0.01)
            subprocess.run("ip link add cable1 type veth peer name cable2 netns".split() + [str(other.pid)], check=True)
            run(Device(1, program, folder), Device(2, program, folder, ["nsenter", "-n", "-t", str(other.pid)]))
        finally:
            other.kill()
    print(f"{failures} failed" if failures else "all passed")
    return failures != 0


def run(one, two):
    behind = one.started_at - one.start
    check("it plays the link offset behind the time", 0 <= behind - LINK_OFFSET * 48 < 50 * 48, behind)

    one.is_refused("input connect", "not ready")
    one.is_refused("input start", "not ready")
    one.is_refused("output start", "not ready")

    for device in (one, two):
        device.do("output connect")
    sdp = {device: device.ask("output sdp")[1] for device in (one, two)}
    check("the SDP says where and what", all(line in sdp[one] for line in (
        "c=IN IP4 239.69.70.1", "a=rtpmap:96 L24/48000/2", "a=ptime:1", "a=mediaclk:direct=0")), sdp[one])

    # each to receive the other
    for device, sender in ((one, two), (two, one)):
        path = device.write(f"{sender.number}.sdp", sdp[sender])
        device.do(f"input configure {path}")
        check("the group is not joined yet", not device.is_in(sender.group))
        device.do("input connect")
        check("the group is joined", device.is_in(sender.group))
        sender.do("output start")
    time.sleep(1)
    status = one.status()
    check("connected, it hears the stream and plays none of it",
          status["is_receiving"] and not status["is_started"] and status["peak"] == 0, status)

    one.do("input start")
    two.do("input start")
    time.sleep(2)

    # neither these nor what is refused is to disturb what is playing
    bad = {"not.sdp": ("What?", "bad SDP"),
           "empty.sdp": ("v=0\r\no=- 1 1 IN IP4 192.0.2.2\r\ns=-\r\nt=0 0\r\n", "bad SDP"),
           "rate.sdp": (sdp[two].replace("48000", "96000"), "unsupported"),
           "channels.sdp": (sdp[two].replace("48000/2", "48000/8"), "unsupported"),
           "clock.sdp": (sdp[two].replace("direct=0", "sender"), "unsupported")}
    for name, (text, why) in bad.items():
        one.is_refused(f"input configure {one.write(name, text)}", why)
    time.sleep(2)
    for device in (one, two):
        status = device.status()
        check(f"device {device.number} has lost nothing", status["is_receiving"] and not any(
            status[name] for name in ("lost", "dropped", "late", "early", "missing", "interruptions", "unrecorded")),
              status)

    one.do("input stop")
    check("stopped, it is still joined", one.is_in(two.group))
    time.sleep(0.5)
    one.do("input start")
    time.sleep(1)

    two.do("output stop")
    time.sleep(1.5)
    status = one.status()
    check("it says that the stream was interrupted", not status["is_receiving"] and status["interruptions"] == 1, status)
    two.do("output start")
    time.sleep(1)
    check("and that it is back", one.status()["is_receiving"], one.status())

    one.do(f"input configure {one.folder}/2.sdp")
    check("given an SDP, it disconnects", not one.is_in(two.group) and not one.status()["is_connected"])
    time.sleep(0.5)
    one.do("input connect", "input start")
    time.sleep(1)
    one.do("input disconnect")
    check("disconnected, it leaves the group", not one.is_in(two.group))

    for device, seconds in ((one, (4, 1, 1, 1)), (two, (9,))):
        runs = device.close()
        shape = [(kind, length) for kind, _, length in runs]
        played = [length / RATE for kind, length in shape if kind == "right"]
        check(f"device {device.number}: every sample is the right one, in its place", all(
            kind != "wrong" for kind, _ in shape), shape)
        check(f"device {device.number}: it played {len(seconds)} times without a break", len(played) == len(seconds) and all(
            is_for > least * 0.9 for is_for, least in zip(played, seconds)), shape)
        print("    ", ", ".join(f"{length / RATE:.3f} s {'of audio' if kind == 'right' else kind}" for kind, length in shape))


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1])))
