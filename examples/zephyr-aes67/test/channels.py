#!/usr/bin/env python3
"""Has the device, built for Linux, play streams of 1 to 8 channels, and OCA choose which of them it plays:

    unshare -rn test/channels.py /tmp/ferroca-aes67-linux
"""

import array, multiprocessing, os, statistics, struct, sys, tempfile, time

import audio, network
import two_devices  # which `audio` knows where to find
from two_devices import (CONNECT_AND_START, EARLY, GAPS, INPUT, LATE, OK, OUT_OF_RANGE, PARAMETER_ERROR, RECEIVED,
                         STOP_AND_DISCONNECT, STREAMS, UNSUPPORTED, check)

GROUP, RATE, SAMPLES = "239.69.9.9", 48000, 48
OUT = 2  # the direction of an input's ports, as the application sees them


class Sender(multiprocessing.get_context("fork").Process):
    """Sends packets of samples that say which they are, 1 ms after they were. It is a process, for a thread
    may wait 5 ms while another looks at what was played."""

    def __init__(self, grandmaster, channels):
        super().__init__(daemon=True)
        self.grandmaster, self.channels = grandmaster, channels
        self.sdp = (f"v=0\r\no=- {channels} 1 IN IP4 {network.HERE}\r\ns=Many\r\nt=0 0\r\nm=audio 5004 RTP/AVP 97\r\n"
                    f"c=IN IP4 {GROUP}/32\r\na=rtpmap:97 L24/{RATE}/{channels}\r\na=ptime:1\r\n"
                    f"a=ts-refclk:{audio.CLOCK}\r\na=mediaclk:direct=0\r\n")
        self.start()

    def run(self):
        socket = network.multicast(5004, GROUP)
        packet = self.grandmaster.now() // 10**6
        while True:
            time.sleep(max(0, ((packet + 1) * 10**6 - self.grandmaster.now()) / 1e9))
            index = packet * SAMPLES
            header = struct.pack(">BBHII", 0x80, 97, packet & 0xFFFF, index & 0xFFFFFFFF, self.channels)
            samples = [(index + i & 0xFFFFF) << 4 | channel for i in range(SAMPLES) for channel in range(self.channels)]
            socket.sendto(header + b"".join(sample.to_bytes(3, "big") for sample in samples), (GROUP, 5004))
            packet += 1


def look(device, sources):
    """Whether each of the two channels that are played is, for the next second, the one of the stream's in `sources`."""
    start = device.size()
    time.sleep(1)
    with open(device.recording, "rb") as file:
        file.seek(start)
        data = file.read()
    played = array.array("i", data[:len(data) // 8 * 8])
    for channel, source in enumerate(sources):
        values = [value >> 8 & 0xFFFFFF for value in played[channel::2]]
        if source is None:
            is_right = not any(values)
        else:
            is_right = all(value & 15 == source for value in values) and all(
                after >> 4 == (before >> 4) + 1 & 0xFFFFF for before, after in zip(values, values[1:]))
        check(f"and {'left' if channel == 0 else 'right'} is {'silent' if source is None else source + 1}",
              is_right and len(values) > 40000, (len(values), [hex(value) for value in values[:6]]))


def choose(device, *map):
    parameters = struct.pack(">IH", INPUT, len(map)) + b"".join(struct.pack(">HBH", *entry) for entry in map)
    return device.controller.call(STREAMS, (3, 30), 2, parameters)[0]


def set_offset(device, ms):
    """With nothing else in the endpoint's data."""
    data = struct.pack(">HBIfHHHfHHBH", 0, 0, 0, 0, 0, 0, 0, ms / 1000, 0, 0, 0, 0)
    return device.controller.call(STREAMS, (3, 33), 2, struct.pack(">IH", INPUT, len(data)) + data)[0]


def lateness(device, grandmaster):
    """How long after their own time samples are played, in ms, and by however long the recording is late."""
    all = []
    for _ in range(60):
        with open(device.recording, "rb") as file:
            file.seek(device.size() // 8 * 8 - 8)
            now = grandmaster.now() * RATE // 10**9
            played = struct.unpack("=i", file.read(4))[0] >> 12 & 0xFFFFF
        all.append(((now - played + 0x80000 & 0xFFFFF) - 0x80000) / 48)
        time.sleep(0.01)
    return statistics.median(all)


def check_offset(device, grandmaster):
    check("the first two channels again", choose(device, (1, OUT, 1), (2, OUT, 2)) == OK)
    time.sleep(0.1)
    first, before = lateness(device, grandmaster), device.counters()
    for ms in 10, 7, 5:
        check(f"the link offset can be {ms} ms", set_offset(device, ms) == OK)
        time.sleep(0.1)
        change = lateness(device, grandmaster) - first
        check("and sound is that much later than it was", abs(change - (ms - 5)) < 1, change)
        look(device, (0, 1))
    check("but not 11 ms, nor 2", set_offset(device, 11) == set_offset(device, 2) == OUT_OF_RANGE)
    now = device.counters()
    check("which no packet was late for", all(now[bad] == before[bad] for bad in (GAPS, LATE, EARLY)), (before, now))


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    network.start()
    grandmaster = network.Grandmaster(audio.FIRST)
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    device = audio.Device(1, program)
    try:
        device.wait_until_listening()
        device.connect()
        audio.check_follows(device, audio.CLOCK)
        time.sleep(1)
        for channels in 1, 2, 3, 4, 6, 8:
            before = device.counters()
            sender = Sender(grandmaster, channels)
            check(f"{channels} channels can be received", device.configure(INPUT, sender.sdp) == OK)
            device.do(INPUT, CONNECT_AND_START)
            time.sleep(0.5)
            look(device, (0, min(1, channels - 1)))
            if channels == 8:
                check("OCA chooses others", choose(device, (8, OUT, 1), (3, OUT, 2)) == OK)
                time.sleep(0.1)
                look(device, (7, 2))
                check("or one for both", choose(device, (5, OUT, 1), (5, OUT, 2)) == OK)
                time.sleep(0.1)
                look(device, (4, 4))
                check("or none", choose(device, (6, OUT, 2)) == OK)
                time.sleep(0.1)
                look(device, (None, 5))
                check("but not one that there is not", choose(device, (9, OUT, 1)) == OUT_OF_RANGE)
                check("nor two for one", choose(device, (1, OUT, 1), (2, OUT, 1)) == PARAMETER_ERROR)
                look(device, (None, 5))
            now = device.counters()
            check("every packet was in time", now[RECEIVED] > before[RECEIVED] + 1400 and all(
                now[bad] == before[bad] for bad in (GAPS, UNSUPPORTED, LATE, EARLY)), (before, now))
            if channels == 8:
                check_offset(device, grandmaster)
            device.do(INPUT, STOP_AND_DISCONNECT)
            sender.terminate()
            sender.join()
        sdp = sender.sdp.replace("/8\r", "/9\r")
        check("more than 8 are refused", device.configure(INPUT, sdp) == PARAMETER_ERROR)
    finally:
        device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
