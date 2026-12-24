# A Milan device on Zephyr

An endpoint that sends and receives sound, and the clock that its samples go by, whose connections
are made over OCA (AES70's CM4, as adapted to Milan). It runs beside [statusbar](https://github.com/PADL/statusbar-avb)'s
AVB stack, which does ADP, ACMP, MSRP, MVRP and, on a board with a PTP clock, gPTP.

| Stream | | |
|---|---|---|
| 0 | Input, Output | AAF: 2 channels at 48 or 96 kHz, of 32-bit samples |
| 1 | Clock Input, Clock Output | CRF at 48 kHz, whichever the sound is at |

Samples are counted by gPTP's own clock, or by a CRF stream's while the clock input has one. If that
goes silent they go on at the rate that it had. What is sent is 1 kHz at -20 dBFS and, built for
Linux, samples that say which they are. What is received is played by a board that has a codec: see
[the examples' module](../zephyr/module/README.md), which has the controls of its sound too.

No AVDECC controller is involved. The device is itself the Milan listener, so what OCA asks of it
is what an AVDECC controller would have:

| OCA, of the session agent | Milan |
|---|---|
| `ConfigureConnection` | `BIND_RX`, waiting to be started |
| `SetStreamingEnabled` | `START_STREAMING`, `STOP_STREAMING` |
| `ResetSession` | `UNBIND_RX` |

AVDECC controllers can bind it too, and OCA controllers are told when one does.

- `src/avb.cpp` puts the AVB stack behind `src/avb.h`. It does no I/O.
- `src/streams.cpp` is what the streams carry, and which sample is which. Nor does it do any I/O.
- `src/audio.c` has the thread that sends and plays, every 125 us.
- `src/packet.c` is raw Ethernet, beside Zephyr's own IP.
- `src/clock.c` is the board's PTP clock, which gPTP sets to the grandmaster's time.
- `rust/src/lib.rs` joins that to `ferroca::milan`, on one thread.

## Try it

This wants statusbar's `core` and `avb` side by side in one directory, from
[Codeberg](https://codeberg.org/statusbar) or [PADL](https://github.com/PADL/statusbar-core)
(December 2026 or later), and runs two of the device in QEMU on one Ethernet:

```sh
export STATUSBAR_DIR=<that directory>
west build -b mps2/an385 -d /tmp/ferroca-avb <path to this directory>
./pair.sh /tmp/ferroca-avb        # ctrl-c ends it
```

There is no PTP clock there, so streams are connected but nothing is sent. They are on ports 65010
and 65011. Connect the first's input to the second's output, whose
`get-endpoints` says what it is called:

```sh
ocacli -h localhost -p 65011 -c 'cd "Milan Streams"' -c get-endpoints
ocacli -h localhost -p 65010 -c 'cd "Milan Sessions"' \
  -c 'configure-connection 1 525400fffe000002:0' -c 'set-streaming-enabled 1 true'
ocacli -h localhost -p 65010 -c 'cd "Milan Sessions"' -c get-sessions
ocacli -h localhost -p 65010 -c 'cd "Milan Sessions"' -c 'reset-session 1'
```

Session 2 is the clock input's, to be connected to a stream 1 such as `525400fffe000002:1`.

Sound is at 48 kHz to begin with, both ways, and a controller can change that:

```sh
ocacli -h localhost -p 65010 -c 'cd "Media Clock"' -c 'set-media-clock-rate 96000'
```

While either sound stream is connected this is refused, so disconnect them first. After a change the
output cannot be listened to for up to half a minute, as it needs another amount of the network: IEEE
802.1Q has the bridges forget what was reserved before they are asked again. The rate is not kept when
the device is restarted.

Controllers find a device by mDNS, as `_oca._tcp`, but not on QEMU's own network. To
have them on this machine's, join them to a bridge, by QEMU's `qemu-bridge-helper`:

```sh
echo "allow br0" | sudo tee -a /etc/qemu/bridge.conf
sudo setcap cap_net_admin+ep /usr/lib/qemu/qemu-bridge-helper
BRIDGE=br0 ./pair.sh /tmp/ferroca-avb
```

Their addresses are then from that network's DHCP server, and their port is 65000. All that they send
goes there, AVB's traffic included.

## With a grandmaster

QEMU's board has no PTP clock. Built for Linux, the device has a simulated one that starts at zero
and runs 100 ppm fast, and `test/gptp.py` is a switch with a grandmaster for two of them:

```sh
west build -b native_sim/native/64 -d /tmp/ferroca-avb-linux <path to this directory>
unshare -rn test/gptp.py /tmp/ferroca-avb-linux
```

`test/streams.py` runs three. Two send each other sound, by gPTP's clock and then by the third's, which
is 80 ppm fast, and every sample that they play is looked at. `test/rate.py` does that at 96 kHz.

On a NUCLEO-H753ZI, plugged into an AVB switch or another grandmaster:

```sh
rustup target add thumbv7em-none-eabihf
west build -b nucleo_h753zi -d /tmp/ferroca-avb-nucleo <path to this directory>
west flash -d /tmp/ferroca-avb-nucleo
```

Its console, at 115200 baud, says its address and how far its clock is from the grandmaster's. It
also builds for NXP's i.MX RT1170 EVK (`mimxrt1170_evk/mimxrt1176/cm7`) and the MaaXBoard RT
(`maaxboard_rt/mimxrt1176/cm7`: see [the examples' module](../zephyr/module/README.md)). It has not
been run on any of them.

## What it is not

- It follows a gPTP grandmaster and cannot be one, so two of them on their own have no common time.
- There is no AECP, so AVDECC controllers see it but cannot read its descriptors.
- The output's address is made from the MAC address, where MAAP should find a free one.
- The output is always declared, where Milan waits for a listener to ask.
- A talker that goes silent is noticed when the bridge withdraws it. With no bridge between
  them, as here, it is not.
- Sound is only played properly if its talker goes by the same clock. Otherwise samples are lost
  each time that the two have drifted another two apart.
- Each input takes one format, which for sound has the rate that the device is at. What is in another
  is counted as unsupported.
- A frame of each stream goes every 125 us, by the kernel's timer, or on a MaaXBoard RT's gigabit port,
  with a patched driver, by the Ethernet hardware's: see
  [launch times](../zephyr/module/README.md#launch-times). A Nucleo has only the first.
- It has run only in simulation, and nothing here has been tried on hardware.
