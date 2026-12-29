# AES67 on Zephyr

An AES67 device with one stream input, of 1 to 8 channels, and one output, of two, connected with OCA
(CM4) and kept in time by Zephyr's own PTP stack. It is the [Linux example](../aes67) on a
microcontroller: the engine, the OCA objects and the statusbar AES67 stack are the same, and
`src/platform.cpp` and `src/system.c` have what those need of Zephyr.

It sends samples that say which they are. What it receives it plays, on a board with a codec that
[the examples' module](../zephyr/module/README.md) has a driver for, which is the MaaXBoard RT.
There it also has a gain, a mute and meters. It plays two channels, which a controller
[chooses from the stream's](../aes67/README.md#channels). It has run on a MaaXBoard RT, receiving from other
makers' devices, but not for more than minutes at a time.

## Building

`STATUSBAR_DIR` has to have statusbar's `core` and `aes67` in it, as for the Linux example.

    export STATUSBAR_DIR=...
    west build -b nucleo_h753zi examples/zephyr-aes67

or `-b maaxboard_rt/mimxrt1176/cm7`, or `-b mimxrt1170_evk/mimxrt1176/cm7`, which has no sound. Any
board needs an Ethernet driver with a PTP clock, as the stack has no other way of timing packets,
and about 350 KB of RAM. QEMU's boards have no such clock.

It asks for an address by DHCP, and then controllers find it by mDNS. Its output goes to
239.69.x.y, the last two bytes of its Ethernet address, until a controller says otherwise.

## Time

The device follows whichever grandmaster PTP chooses in domain 0, whatever time that has: it need
not be TAI. Until its clock is within 0.1 ms of the grandmaster's, its SDP does not name one, and
others may refuse its stream. PTP and gPTP would both set the one clock, so this and the
[Milan example](../zephyr-avb) cannot be the same device.

Samples are played 5 ms after their own time (`CONFIG_FERROCA_LINK_OFFSET_US`), which a controller
[can change](../aes67/README.md#link-offset): to at most 10 ms, or 50 ms on a MaaXBoard RT
(`CONFIG_FERROCA_MOST_LINK_OFFSET_US`). The least is 3 ms, and as long as a board's sound waits to be played.

Packets go when the audio thread makes them, one for each millisecond. A MaaXBoard RT's gigabit port, with a
patched driver, sends them by its PTP clock instead: see
[launch times](../zephyr/module/README.md#launch-times).

## Testing

Zephyr can also be built for Linux, with a PTP clock that is made up:

    west build -b native_sim/native/64 -d /tmp/ferroca-aes67-linux examples/zephyr-aes67
    unshare -rn test/ptp.py /tmp/ferroca-aes67-linux
    unshare -rn test/audio.py /tmp/ferroca-aes67-linux
    unshare -rn test/rate.py /tmp/ferroca-aes67-linux
    unshare -rn test/channels.py /tmp/ferroca-aes67-linux

The first checks that it keeps to a grandmaster. The second connects two devices to each other
and checks every sample that they play, and when they send. The third does so at 48 kHz, 96 kHz and
48 kHz again. The fourth sends it streams of 1 to 8 channels, and changes which are played and the link
offset. None needs root or a network.

## Limits

- One stream each way, of 24-bit samples in packets of 1 ms, both at 48 or both at 96 kHz. A controller
  [chooses which](../aes67/README.md#sample-rate).
- It remembers 12 other sessions at most, of those that it hears of by SAP, or 64 on a MaaXBoard RT.
- If DHCP gives it another address, it has to be restarted.
- `src/unused` declares the POSIX sockets that the stack's headers mention. Nothing calls them.
