# A Milan device on Zephyr

An endpoint that sends and receives sound, and the clock that its samples go by, whose connections
are made over OCA (AES70's CM4, as adapted to Milan). It runs beside [statusbar](https://github.com/PADL/statusbar-avb)'s
AVB stack, which does ADP, ACMP, AECP, MSRP, MVRP and, on a board with a PTP clock, gPTP.

| Stream | | |
|---|---|---|
| 0 | Input, Output | AAF: 2 channels at 48 or 96 kHz, of 32-bit samples. The input can have 1, 2, 4, 6 or 8 |
| 1 | Clock Input, Clock Output | CRF at 48 kHz, whichever the clock is at |

An AVDECC controller chooses what samples are counted by, with `SET_CLOCK_SOURCE`:

| Clock source | | |
|---|---|---|
| 0 | gPTP | |
| 1 | Clock Input | the CRF stream's times. This is what it is to begin with |
| 2 | Input | the timestamps of the sound that comes |

A stream's is gPTP's while its input has none, and if it goes silent they go on at the rate that it had.
Two devices that play each other's sound are not both to go by it, as neither would then have a clock. What is sent is 1 kHz at -20 dBFS and, built for
Linux, samples that say which they are. What is received is played by a board that has a codec: see
[the examples' module](../zephyr/module/README.md), which has the controls of its sound too.

No AVDECC controller is needed. The device is itself the Milan listener, so OCA can ask of it what an
AVDECC controller would:

| OCA | | Milan |
|---|---|---|
| Session agent | `ConfigureConnection` | `BIND_RX`, waiting to be started |
| | `SetStreamingEnabled` | `START_STREAMING`, `STOP_STREAMING` |
| | `ResetSession` | `UNBIND_RX` |
| Media clock | `SetCurrentRate` | `SET_SAMPLING_RATE`, of the audio unit |
| Streams | `SetEndpointMediaStreamMode` | `SET_STREAM_FORMAT` |
| | `GetEndpointCounterSet` | `GET_COUNTERS` |

AVDECC controllers can do so too, at the same time. Whichever kind makes a change, both are told of it,
except that an entity which an AVDECC controller has locked refuses OCA's changes.

- `src/avb.cpp` puts the AVB stack behind `src/avb.h`. It does no I/O.
- `src/model.cpp` is what AVDECC controllers read of the device: its descriptors.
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

The media clock, by which sound is played and recorded, has a rate, and so has each sound stream. All
are 48 kHz to begin with. The input goes with the clock. The output does not, and sends nothing while its
rate is not the clock's. To have a device at 96 kHz, change the clock and the output, from an AVDECC
controller or by OCA, where this changes the clock:

```sh
ocacli -h localhost -p 65010 -c 'cd "Media Clock"' -c 'set-media-clock-rate 96000'
```

The clock's, and so the input's, can be changed while the input is not connected, and the output's while
nobody listens. After that the output cannot be listened to for up to half a minute, as it needs another
amount of the network: IEEE 802.1Q has the bridges forget what was reserved before they are asked
again. Rates are kept when the device is restarted, if it has somewhere to keep them.

## Which channels are played

An AVDECC controller chooses which of the input's channels is played as each of the two that there are,
with `ADD_AUDIO_MAPPINGS` and `REMOVE_AUDIO_MAPPINGS`, while sound is playing too. To begin with they are
the first two in order. One that has none is silent, and one of the stream's can be played as both. OCA
only says which they are, as the endpoint's channel map. Like all that is set, this is kept.

As Milan has it, while any channel is mapped the input cannot have another rate than the clock, nor a
format without a channel that is mapped, which are refused with `BAD_ARGUMENTS`. So for a talker that sends
one channel:

1. disconnect the input
2. remove the mapping of the stream's second channel
3. set the format, which has one
4. map its first channel to the second that is played, or only the first is heard

With none mapped the input can have either rate, though it cannot be mapped again until it has the clock's.
The output's channels are always in order: its port has an `AUDIO_MAP`, and refuses these commands.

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
is 80 ppm fast, and every sample that they play is looked at. `test/rate.py` does that at 96 kHz, and
while rates differ. `test/avdecc.py` is an AVDECC controller of two.

On a NUCLEO-H753ZI, plugged into an AVB switch or another grandmaster:

```sh
rustup target add thumbv7em-none-eabihf
west build -b nucleo_h753zi -d /tmp/ferroca-avb-nucleo <path to this directory>
west flash -d /tmp/ferroca-avb-nucleo
```

Its console, at 115200 baud, says its address and how far its clock is from the grandmaster's. It
also builds for NXP's i.MX RT1170 EVK (`mimxrt1170_evk/mimxrt1176/cm7`) and the MaaXBoard RT
(`maaxboard_rt/mimxrt1176/cm7`: see [the examples' module](../zephyr/module/README.md)).

Of these, it has been run on the MaaXBoard RT, by its 100 Mb/s port: it plays a stream of eight channels
through an AVB switch, with about a quarter of the processor. What is set, connections included, is kept
in the last megabyte of its flash. **Zephyr 4.5 needs two of the patches there first.** Without them it
soon stops when a stream comes, and has no sound.

## What it is not

- It follows a gPTP grandmaster and cannot be one, so two of them on their own have no common time.
- AVDECC controllers cannot have it identify itself.
- The output's address is made from the MAC address, where MAAP should find a free one.
- The output is always declared, where Milan waits for a listener to ask.
- A talker that goes silent is noticed when the bridge withdraws it. With no bridge between
  them, as here, it is not.
- Sound is only played properly if its talker goes by the same clock. Otherwise samples are lost
  each time that the two have drifted another two apart.
- Each input takes the one format that it is set to. What is in another is counted as unsupported.
- A frame of each stream goes every 125 us, by the kernel's timer, or on a MaaXBoard RT's gigabit port,
  with a patched driver, by the Ethernet hardware's: see
  [launch times](../zephyr/module/README.md#launch-times). A Nucleo has only the first.
- Only the input has been tried on hardware, and only at 48 kHz. The rest has run in simulation alone.
