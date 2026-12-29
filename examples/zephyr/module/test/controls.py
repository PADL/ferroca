#!/usr/bin/env python3
"""Uses the controls that the AES67 and Milan examples share, over OCA, on a board that is simulated:

    west build -b native_sim/native/64 -d /tmp/controls <either example> -- \\
        -DEXTRA_DTC_OVERLAY_FILE=<this folder>/simulated/board.overlay \\
        -DEXTRA_CONF_FILE=<this folder>/simulated/board.conf
    unshare -rn <this folder>/controls.py /tmp/controls

Its codec says on the console what its registers are set to, and its LED shines on its button.
A second one sends the first something to play.
"""

import os, re, select, struct, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path += [os.path.join(HERE, folder) for folder in (
    "../../../aes67/test", "../../../zephyr-aes67/test", "../../../zephyr-avb/test")]
import audio, avdecc, network, streams, two_devices
from two_devices import CONNECT_AND_START, INPUT, OK, OUTPUT, STOP_AND_DISCONNECT, Controller, check, soon

HEADPHONES, GAIN, MUTE, LEFT, RIGHT, CLOCK, INTERRUPTIONS = range(8192, 8199)
BOARD, IDENTIFY, BUTTON = range(8208, 8211)
GET, SET = (4, 1), (4, 2)
MUTED, UNMUTED = 1, 2
RATE, VOLUME, ANALOGUE = 0x04, 0x22, 0x24
BOTH_MUTED = 0x0110


class Board:
    def __init__(self, device):
        self.device, self.controller = device, None
        # Milan's listens before it has an address
        assert soon(self.is_connected, 15), "it does not answer"

    def is_connected(self):
        try:
            self.controller = Controller(self.device.address)
        except OSError:
            return False
        return True

    def register(self, address):
        said = [line for line in list(self.device.log) if f"register {address:02x}: " in line]
        return int(re.search(r": ([0-9a-f]{4})\b", said[-1])[1], 16) if said else None

    def set(self, target, kind, value):
        return self.controller.call(target, SET, 1, struct.pack(">" + kind, value))[0]

    def get(self, target, kinds, method=GET):
        """The value, and its range if it has one."""
        status, reader = self.controller.call(target, method, 0)
        assert status == OK, (target, status)
        return reader.take(kinds)

    def gain(self):
        return self.get(GAIN, "f" * 3)[0]

    def levels(self):
        return [self.get(target, "f" * 3)[0] for target in (LEFT, RIGHT)]


def try_gain(board):
    value, least, most = board.get(GAIN, "fff")
    check("the gain starts at -20 dB, of -51.5 to 12", (value, least, most) == (-20, -51.5, 12), (value, least, most))
    check("and so does the codec's", board.register(VOLUME) == 0x4040, board.register(VOLUME))
    for asked, result, register in ((-6, -6, 0x2424), (-6.3, -6.5, 0x2525), (12, 12, 0), (-51.5, -51.5, 0x7F7F), (0, 0, 0x1818)):
        check(f"{asked} dB can be set", board.set(GAIN, "f", asked) == OK)
        check(f"and is {result} dB", board.gain() == result, board.gain())
        check("in the codec too", soon(lambda: board.register(VOLUME) == register), board.register(VOLUME))
    for asked in 12.5, -60, float("nan"):
        check(f"{asked} dB cannot", board.set(GAIN, "f", asked) != OK and board.gain() == 0, board.gain())
    check("nor does it reach the codec", board.register(VOLUME) == 0x1818, board.register(VOLUME))


def try_mute(board):
    check("it is not muted", board.get(MUTE, "B") == UNMUTED and not board.register(ANALOGUE) & BOTH_MUTED)
    for state, bits in (MUTED, BOTH_MUTED), (UNMUTED, 0):
        check(f"mute state {state} can be set", board.set(MUTE, "B", state) == OK and board.get(MUTE, "B") == state)
        check("in the codec too", soon(lambda: board.register(ANALOGUE) & BOTH_MUTED == bits), board.register(ANALOGUE))


def try_identify(board):
    controller = board.controller
    controller.subscribe([(BUTTON, 4)])

    def events(seconds):
        controller.told[BUTTON] = []
        seen = []
        controller.wait_told(BUTTON, seen.append, seconds)  # which is never true
        return len(seen)

    count = events(1)
    check("and is not pressed", count == 0, count)
    since = time.monotonic()
    check("the LED can be lit", board.set(IDENTIFY, "B", 1) == OK and board.get(IDENTIFY, "B") == 1)
    count = events(4)
    check("and stays so, by which the button is pressed once", count == 1 and board.get(IDENTIFY, "B") == 1, count)
    check("for 5 s", soon(lambda: not board.get(IDENTIFY, "B"), 3) and 4.7 < time.monotonic() - since < 6,
          time.monotonic() - since)
    count = events(1.5)
    check("and is then out for good", count == 0 and not board.get(IDENTIFY, "B"), count)
    check("it can be lit again", board.set(IDENTIFY, "B", 1) == OK and events(0.5) == 1)
    check("and put out sooner", board.set(IDENTIFY, "B", 0) == OK and events(1) == 0 and not board.get(IDENTIFY, "B"))


def try_press(board):
    """That the button is pressed, Milan's controllers are told three times, whether they asked to be or not."""
    listener = avdecc.gptp.listen(board.device.port.name, False)
    board.set(IDENTIFY, "B", 1)
    heard, until = [], time.monotonic() + 1
    while (left := until - time.monotonic()) > 0:
        if select.select([listener], [], [], left)[0]:
            frame, _ = avdecc.gptp.receive(listener)
            if frame and frame[12:15] == bytes.fromhex("22f0fb") and int.from_bytes(frame[36:38]) & 0x7FFF == avdecc.IDENTIFIED:
                heard.append((frame[:6].hex(), frame[26:34].hex(), frame[34:36], frame[38:42].hex()))
    check("AVDECC is told of the button three times", len(heard) == 3 and len(set(heard)) == 1
          and heard[0][:2] == ("91e0f0010001", "90e0f0fffe010001") and heard[0][3] == "001a0000", heard)
    board.set(IDENTIFY, "B", 0)


def connect_aes67(devices):
    for device in devices:
        device.connect()
        audio.check_follows(device, audio.CLOCK)
    one, two = devices
    time.sleep(1)
    two.do(OUTPUT, CONNECT_AND_START)
    audio.connect(one, two)


def connect_milan(devices):
    one, two = devices
    for device in devices:
        device.connect()
    one.bind(streams.SOUND, two)


def disconnect(devices, is_aes67):
    one, two = devices
    if is_aes67:
        one.do(INPUT, STOP_AND_DISCONNECT)
        two.do(OUTPUT, STOP_AND_DISCONNECT)
    else:
        one.unbind(streams.SOUND)


def try_rate(boards):
    """Leaves them at 96 kHz."""
    board = boards[0]
    check("the codec is at 48 kHz", board.register(RATE) == 0x000A, board.register(RATE))
    check("another gain can be set", board.set(GAIN, "f", -10) == OK)
    check("and reaches the codec", soon(lambda: board.register(VOLUME) == 0x2C2C), board.register(VOLUME))
    for each in boards:
        check("it can have 96 kHz", each.device.set_rate(96000) == OK, each.device.rate())
        check("and so has its codec", soon(lambda: each.register(RATE) == 0x000C), each.register(RATE))
    check("whose gain is as it was", (board.gain(), board.register(VOLUME)) == (-10, 0x2C2C), board.register(VOLUME))
    check("and it is still not muted", not board.register(ANALOGUE) & BOTH_MUTED, board.register(ANALOGUE))


def set_stream_rates(devices):
    """Milan's streams have rates of their own."""
    for device in devices:
        for endpoint in streams.SOUND + 1, 1001 + streams.SOUND:
            # a talker first has to hear that nobody listens
            check("its sound can be sent so too", soon(lambda: device.set_mode(endpoint, 96000) == OK, 8), device.modes())


def try_sound(boards, within=10):
    """The second sends the first a ramp, which is all of full scale in 22 s, or half that at 96 kHz."""
    board = boards[0]
    check("the meters show it", soon(lambda: min(board.levels()) > -60, within), board.levels())
    before = board.get(INTERRUPTIONS, "III", (5, 1))[0]
    seen = []
    for _ in range(100):
        seen.append(board.levels())
        time.sleep(0.1)
    check("all the time", all(-60 < min(levels) and max(levels) <= 0 for levels in seen), seen[:5])
    # they are not asked for at once, so may be of different moments
    same = sum(abs(left - right) < 0.5 for left, right in seen)
    check("and mostly the same on both sides", same > 60, same)
    after = board.get(INTERRUPTIONS, "III", (5, 1))[0]
    check("without interruption, for 10 s", after == before, (before, after))
    check("the second plays silence", boards[1].levels() == [-120, -120], boards[1].levels())


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    with open(os.path.join(folder, "CMakeCache.txt")) as cache:
        is_aes67 = "/zephyr-aes67\n" in cache.read()
    network.start()
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    if is_aes67:
        network.Grandmaster(audio.FIRST)
        devices = [audio.Device(number, program) for number in (1, 2)]
    else:
        devices = [streams.Device(number, program) for number in (1, 2)]
        streams.Switch(devices)
    try:
        for device in devices:
            device.wait_until_listening()
        boards = [Board(device) for device in devices]
        board = boards[0]
        check("nothing is played yet", board.levels() == [-120, -120], board.levels())
        check("nor is the codec's clock adjusted", board.get(CLOCK, "fff", (5, 1)) == (0, -300, 300))
        try_gain(board)
        try_mute(board)
        try_identify(board)
        if not is_aes67:
            try_press(board)
        (connect_aes67 if is_aes67 else connect_milan)(devices)
        try_sound(boards)
        disconnect(devices, is_aes67)
        silent = [-120, -120]
        check("which silences it", soon(lambda: board.levels() == silent), board.levels())
        try_rate(boards)
        if not is_aes67:
            set_stream_rates(devices)
        (connect_aes67 if is_aes67 else connect_milan)(devices)
        try_sound(boards, 45)  # a Milan talker is slow to be declared again: see `avb_set_stream_rate`
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
