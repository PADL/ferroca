#!/usr/bin/env python3
"""As audio.py does, connects two of the device, built for Linux, whose sample rate it has OCA change and
change back:

    unshare -rn test/rate.py /tmp/ferroca-aes67-linux
"""

import os, sys, tempfile, time

import audio, network
import two_devices  # which `audio` knows where to find
from two_devices import (CONNECT_AND_START, EARLY, GAPS, INPUT, INVALID_REQUEST, LATE, NOT_READY, OK, OUTPUT, RECEIVED,
                         STOP_AND_DISCONNECT, UNSUPPORTED, check)


def exchange(devices, grandmaster, rate, seconds):
    """Has each play what the other sends, and looks at every sample."""
    for device in devices:
        device.do(OUTPUT, CONNECT_AND_START)
        check("its SDP says so", f"a=rtpmap:96 L24/{rate}/2\r\n" in device.sdp(), device.sdp())
    for device, other in zip(devices, reversed(devices)):
        check(f"device {device.number} accepts that", device.configure(INPUT, other.sdp()) == OK)
        device.do(INPUT, CONNECT_AND_START)
    time.sleep(0.5)
    before = [(device.size(), device.counters()) for device in devices]
    for device in devices:
        delays, missing = audio.packets(device.group, grandmaster, rate=rate)
        print(f"     device {device.number} sends each packet {min(delays):.2f} to {max(delays):.2f} ms after its time")
        check("which is when it should", 0.9 < min(delays) and max(delays) < 4 and not missing, missing)
    time.sleep(seconds)
    for device, (start, counted) in zip(devices, before):
        audio.is_unbroken(device, seconds, start, rate)
        now = device.counters()
        check("and it had every packet in time", now[RECEIVED] - counted[RECEIVED] > 950 * seconds and not any(
            now[bad] for bad in (GAPS, UNSUPPORTED, LATE, EARLY)), now)


def main(folder):
    program = os.path.abspath(os.path.join(folder, "zephyr/zephyr.exe"))
    network.start()
    grandmaster = network.Grandmaster(audio.FIRST)
    folder = tempfile.TemporaryDirectory(prefix="ferroca-")  # until this ends
    os.chdir(folder.name)
    one, two = devices = [audio.Device(number, program) for number in (1, 2)]
    try:
        for device in devices:
            device.wait_until_listening()
            device.connect()
        for device in devices:
            audio.check_follows(device, audio.CLOCK)
        time.sleep(1)
        check("it has the first of its rates", (one.rate(), one.rates()) == (48000, [48000, 96000]), (one.rate(), one.rates()))
        exchange(devices, grandmaster, 48000, 3)
        for rate in 96000, 48000:
            status = one.set_rate(rate)
            check("the rate cannot be changed while streams are connected", status == INVALID_REQUEST, status)
            for device in devices:
                device.do(INPUT, STOP_AND_DISCONNECT)
                device.do(OUTPUT, STOP_AND_DISCONNECT)
            # what was made before that still goes at its launch time: see FERROCA_LAUNCH_LEAD_US in launch.conf
            time.sleep(0.1)
            for device in devices:
                check(f"device {device.number} can have {rate} Hz", (device.set_rate(rate), device.rate()) == (OK, rate), device.rate())
                check("and its input has forgotten its stream", device.state(INPUT)[0] == NOT_READY, device.state(INPUT))
            exchange(devices, grandmaster, rate, 5)
        for device in devices:
            device.check_launches()
    finally:
        for device in devices:
            device.stop()
    print(f"{two_devices.failures} failed" if two_devices.failures else "all passed")
    return two_devices.failures != 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
