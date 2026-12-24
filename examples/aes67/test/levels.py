#!/usr/bin/env python3
"""As two_devices.py does, tests two of the device, by the gains, mutes and meters of their channels:

    unshare -rn test/levels.py target/debug/ferroca-aes67

Both send a tone, whose loudness is looked at in what the first one plays.
"""

import array, math, os, struct, sys, time
from two_devices import *

INPUTS, OUTPUTS = 12288, 12544
GAIN, MUTE, LEVEL = 1, 2, 3
GET, SET = (4, 1), (4, 2)
MUTED, UNMUTED = 1, 2
TONE, SILENCE = -20, -120


def number(channels, channel, what):
    """An object's, for a channel counted from zero."""
    return channels + 8 * (channel + 1) + what


def get(device, target, kinds="fff"):
    status, reader = device.controller.call(target, GET, 0)
    assert status == OK, (target, status)
    return reader.take(kinds)


def set_gain(device, channels, channel, db):
    return device.controller.call(number(channels, channel, GAIN), SET, 1, struct.pack(">f", db))[0]


def set_mute(device, channels, channel, state):
    return device.controller.call(number(channels, channel, MUTE), SET, 1, struct.pack(">B", state))[0]


def meters(device, channels):
    return [get(device, number(channels, channel, LEVEL))[0] for channel in range(CHANNELS)]


def record(device, seconds):
    """What it plays in that time from now, by channel."""
    start = os.path.getsize(device.recording) // (4 * CHANNELS) * 4 * CHANNELS
    time.sleep(seconds)
    samples = array.array("i")
    with open(device.recording, "rb") as file:
        file.seek(start)
        data = file.read()
    samples.frombytes(data[:len(data) // (4 * CHANNELS) * 4 * CHANNELS])
    return [samples[channel::CHANNELS] for channel in range(CHANNELS)]


def loudness(samples):
    peak = max(map(abs, samples), default=0)
    return 20 * math.log10(peak / 2**31) if peak else SILENCE


def are_near(levels, expected):
    return all(abs(level - wanted) < 0.1 for level, wanted in zip(levels, expected))


def check_levels(what, one, two, sent, played):
    """`sent` is what the second device's output is to be, and `played` what the first makes of that."""
    time.sleep(0.4)  # for what is on its way, and for the meters
    for name, levels, expected in (("the output's meters", meters(two, OUTPUTS), sent), ("the input's", meters(one, INPUTS), sent),
                                   ("what is played", list(map(loudness, record(one, 0.3))), played)):
        check(f"{what}: {name}", are_near(levels, expected), (levels, expected))


def test(one, two):
    for device in one, two:
        device.connect()
        for channels in INPUTS, OUTPUTS:
            check("nothing is heard yet", meters(device, channels) == [SILENCE] * CHANNELS, meters(device, channels))
            for channel in range(CHANNELS):
                gain, state = get(device, number(channels, channel, GAIN)), get(device, number(channels, channel, MUTE), "B")
                check("a gain is 0 dB, of -80 to 12, and is not muted", (gain, state) == ((0, -80, 12), UNMUTED), (gain, state))
    for db in 12.5, -81, float("nan"):
        check(f"{db} dB is refused", set_gain(one, INPUTS, 0, db) == OUT_OF_RANGE or math.isnan(db)
              and set_gain(one, INPUTS, 0, db) != OK)
    check("and changes nothing", get(one, number(INPUTS, 0, GAIN))[0] == 0)

    two.do(OUTPUT, CONNECT)
    check("the input accepts the other's stream", one.configure(INPUT, two.sdp()) == OK)
    one.do(INPUT, CONNECT_AND_START)
    # muted before it starts, so none of it is to be heard
    check("an output can be muted", set_mute(two, OUTPUTS, 1, MUTED) == OK)
    before = os.path.getsize(one.recording)
    two.do(OUTPUT, START)
    check_levels("one channel is muted", one, two, (TONE, SILENCE), (TONE, SILENCE))
    with open(one.recording, "rb") as file:
        file.seek(before // 8 * 8)
        data = file.read()
    samples = array.array("i", data[:len(data) // 8 * 8])
    check("and was from the start", not any(samples[1::2]), max(map(abs, samples[1::2])))

    set_mute(two, OUTPUTS, 1, UNMUTED)
    check_levels("neither is", one, two, (TONE, TONE), (TONE, TONE))
    check("an output's gain can be set", set_gain(two, OUTPUTS, 0, -10) == OK)
    check("and an input's", set_gain(one, INPUTS, 1, 6) == OK)
    check("they say so", (get(two, number(OUTPUTS, 0, GAIN))[0], get(one, number(INPUTS, 1, GAIN))[0]) == (-10, 6))
    check_levels("each has its own gain", one, two, (TONE - 10, TONE), (TONE - 10, TONE + 6))
    set_mute(one, INPUTS, 0, MUTED)
    check_levels("a muted input still has its meter", one, two, (TONE - 10, TONE), (SILENCE, TONE + 6))
    set_mute(one, INPUTS, 0, UNMUTED)
    check_levels("and its gain when it no longer is", one, two, (TONE - 10, TONE), (TONE - 10, TONE + 6))

    # 24 dB more is 4 dB too much, unless it is clipped
    set_gain(two, OUTPUTS, 1, 12)
    set_gain(one, INPUTS, 1, 12)
    check_levels("too loud", one, two, (TONE - 10, TONE + 12), (TONE - 10, 0))
    signs = record(one, 0.2)[1]
    turns = sum(a < 0 <= b for a, b in zip(signs, signs[1:]))
    check("it is clipped, and is still 1 kHz", abs(turns / len(signs) * RATE - 1000) < 20, turns)

    # the most that a tone of this loudness itself changes by, from one sample to the next, and a little
    for gains in ((two, OUTPUTS), (one, INPUTS)):
        for device, channels in (two, OUTPUTS), (one, INPUTS):
            set_gain(device, channels, 0, 0)
        time.sleep(0.3)
        first = os.path.getsize(one.recording) // 8 * 8
        set_mute(*gains, 0, MUTED)
        time.sleep(0.2)
        set_mute(*gains, 0, UNMUTED)
        time.sleep(0.3)
        with open(one.recording, "rb") as file:
            file.seek(first)
            data = file.read()
        samples = array.array("i", data[:len(data) // 8 * 8])[::2]
        steps = max(abs(b - a) for a, b in zip(samples, samples[1:])) / (0.1 * 2**31)
        check("it was muted", 0.1 * RATE < sum(not sample for sample in samples) < 0.4 * RATE)
        check("without a click", steps < 2 * math.pi * 1000 / RATE * 1.1, steps)

    two.do(OUTPUT, STOP)
    time.sleep(0.4)
    check("nothing is heard at the end", (meters(two, OUTPUTS), meters(one, INPUTS)) == ([SILENCE] * 2,) * 2)
    for device in one, two:
        device.process.terminate()
        check(f"device {device.number} ends", device.process.wait(5) == 0)


if __name__ == "__main__":
    sys.exit(main(os.path.abspath(sys.argv[1]), test, ["--tone"]))
