# An AES67 device

One stream input and one output, on the AES67 stack in
[statusbar-aes67](https://github.com/PADL/statusbar-aes67). It runs on Linux, needs neither root
nor a sound card, and is connected with OCA, by name or by SDP.

- `src/main.rs` is the OCA device: `ferroca::aes67` does CM4, and has the engine do the rest.
- `src/sources.rs` keeps the list of streams that are heard of by SAP, for controllers.
- `src/ptp.rs` asks `ptp4l` which clock it follows.
- `cpp/engine.cpp` puts the stack behind `cpp/engine.h`, with a thread for the audio.
- `cpp/audio.cpp` makes the audio that is sent, and keeps what is received until it is played.
- `cpp/linux/platform.cpp` has what they need of Linux: threads, clocks and sockets.
- `src/engine.rs` is `cpp/engine.h` in Rust, and the only unsafe code.
- `src/device.rs` is the device that controllers see. The [Zephyr example](../zephyr-aes67) shares
  it, `src/sources.rs` and the engine, but not the platform.
- `src/levels.rs` gives each channel a gain, a mute and a meter.
- `src/nmos.rs` has NMOS controllers find and connect it too, if it is built with that.
- `build.rs` compiles the engine and the 20 of statusbar's files that it needs.

## Build

It needs a C++23 compiler (it is tested with GCC 15), and statusbar's two packages side by side:

```sh
export STATUSBAR_DIR=<a new directory>
git clone https://github.com/PADL/statusbar-aes67 $STATUSBAR_DIR/aes67
git clone https://github.com/PADL/statusbar-core $STATUSBAR_DIR/core
git -C $STATUSBAR_DIR/aes67 checkout c97fcbbf3d04afb47aaf20a78afeca844a8686ca
git -C $STATUSBAR_DIR/core checkout 3b17831671ba1dbcb0b5a85c88ff79a2a93a0ea3
cargo build
```

## Test

This runs two of them on a cable between two network namespaces, connects them with OCA, and checks
that every sample is played, in its place:

```sh
unshare -rn test/two_devices.py target/debug/ferroca-aes67
unshare -rn test/ptp_offset.py target/debug/ferroca-aes67
unshare -rn test/launch_time.py target/debug/ferroca-aes67
unshare -rn test/rate.py target/debug/ferroca-aes67
unshare -rn test/levels.py target/debug/ferroca-aes67
```

The second is of the option `--ptp-offset` and the third of `--launch-lead`, for which see below. The
third needs the kernel's `sch_etf` module. The fourth changes the sample rate, and the last uses the
gains, mutes and meters. With `RATE=96000` before
them, the others are at that rate throughout.

With `--features nmos` it can be connected with NMOS instead, and tested with
[AMWA's tool](https://github.com/AMWA-TV/nmos-testing), which `test/amwa.py` says how to set up:

```sh
cargo build --features nmos
unshare -rn test/nmos.py target/debug/ferroca-aes67
test/amwa.py target/debug/ferroca-aes67 <nmos-testing>
```

## Use

On each of two machines, say `desk` and `stage`:

```sh
target/debug/ferroca-aes67 --name stage --send-to 239.69.70.2 eth0
```

Each is an OCA device on TCP port 65000, which controllers find by mDNS as `_oca._tcp`. With [`ocacli`](https://github.com/PADL/SwiftOCA), have
one of them send:

```sh
ocacli -h stage -c 'cd "AES67 Streams"' -c 'apply-endpoint-command Output connectAndStart'
```

It announces that by SAP, and the other can then receive it by name:

```sh
ocacli -h desk -c 'cd "AES67 Stream Sources"' -c get-registry
ocacli -h desk -c 'cd "AES67 Streams"' -c 'connect-endpoint Input stage true'
ocacli -h desk -c 'cd "AES67 Streams"' -c get-endpoints -c 'get-endpoint-counters 1'
```

Streams are announced as soon as they are connected, and then every 30 seconds, so a device that
starts later may have to wait that long to hear of them. Those from other makers' equipment are
listed too, if it uses SAP. One that does not can be received by its SDP, given in place of the name;
the SDP to give to such equipment is what the output prints when it is connected.

`disconnect-endpoint Input` ends it. An input whose stream stops coming has the error code 1 until it
is back. When a device refuses something, it prints why.

Rather than ask what a stream has counted, a controller can be told. This has it told of each of the
input's interruptions, which are its counter 3, for the next minute:

```sh
ocacli -h desk -c 'cd "AES67 Streams"' -c 'attach-endpoint-counter-notifier 1 3 "/Counter Notifier"' \
  -c 'cd "/Counter Notifier"' -c 'set-counter-filter delta=1' -c 'watch-counters 60'
```

`period=10` instead has it told every 10 seconds.

Run it with no arguments for its options. The streams are 24-bit, and those sent have 1 ms packets.
What is sent is samples that say which they are, for the test, or with `--tone`, 1 kHz.

To listen, record to a program that plays it:

```sh
target/debug/ferroca-aes67 --record >(aplay -t raw -f S32_LE -r 48000 -c 2) eth0
```

That program is not told if the rate is changed.

A sound card has its own clock, so this will click now and then as it and PTP drift apart.

## NMOS

Build it with `--features nmos` for controllers that use NMOS rather than OCA. It then serves the IS-04
Node API and the IS-05 Connection API on port 8080, or as `--nmos-port` says. Both kinds of controller see
the same streams, and what either does the other is shown.

It looks for a registry by mDNS, and registers with the best that it finds. While there is none, it is
advertised itself. A registry that mDNS does not find can be given:

```sh
target/debug/ferroca-aes67 --name stage --registry 192.0.2.10:8010 eth0
```

Without a controller, `curl` can connect two of them. First have `stage` send, and take its SDP:

```sh
stage=http://stage:8080/x-nmos/connection/v1.1/single/senders
sender=$(curl -s $stage | jq -r '.[0]')
curl -X PATCH $stage/${sender}staged \
  -d '{"master_enable": true, "activation": {"mode": "activate_immediate"}}'
curl -s $stage/${sender}transportfile > stage.sdp
```

Then have `desk` receive it:

```sh
desk=http://desk:8080/x-nmos/connection/v1.1/single/receivers
receiver=$(curl -s $desk | jq -r '.[0]')
jq -n --rawfile sdp stage.sdp '{master_enable: true, activation: {mode: "activate_immediate"},
  transport_file: {data: $sdp, type: "application/sdp"}}' |
  curl -X PATCH $desk/${receiver}staged -d @-
```

The output sends to where `--send-to` says, which NMOS cannot change. There is no HTTPS, and it asks
nobody who they are, so whoever can reach the port can connect the streams, as with OCA.

## Channels

The output has as many channels as `--channels` says, and that many are played. The input's stream may
have another number, from 1 to 8. The first of its channels are played, and the last of them again if there
are too few, until a controller changes the endpoint's channel map. One that nothing is mapped to is
silent. The map is kept until a stream with another number of channels is chosen.

## Gains, mutes and meters

Every channel of the input and of the output has them, in a block of its own:

```sh
ocacli -h stage -c 'cd "Output Channels/Channel 1"' -c 'set gain -6' -c 'set state muted'
ocacli -h desk -c 'cd "Input Channels/Channel 1/Level"' -c show
```

| Role | |
|---|---|
| Gain | -80 to 12 dB. It starts at 0, which leaves samples exactly as they were |
| Mute | |
| Level | the highest in the last 100 ms or so, in dBFS, down to -120 |

The meters are of what is on the network, so before an input's gain and mute, but after an output's.
A change takes some milliseconds, so as not to click. What is then too loud is clipped. None of this is
kept when the device is restarted. An input's gain is only heard in what is played with `--record`.

## Link offset

Samples are played 5 ms after their own time, or as `--link-offset` says. A controller can change it,
even while the input plays, by setting the input endpoint's adaptation data with another
`PresentationTimeOffset`: what else is there is to be as it was, or all of it left empty, and is refused
otherwise. AES70-21 has that field but does not say when it can be changed. It can be from 3 ms, which leaves
2 ms for a packet of 1 ms to come in, to 50 ms. Some sound is left out or heard again as it changes. It is
not kept when the device is restarted.

## Sample rate

This is 48 kHz to begin with, or 96 kHz with `--rate 96000`, and a controller can change it:

```sh
ocacli -h stage -c 'cd "Media Clock"' -c 'set-media-clock-rate 96000' -c get-media-clock-rate
```

It is the rate of the input and the output both. While either is connected a change is refused, as the
other end of a stream would not know of it, so disconnect them first. The input then forgets its
stream, which was of the old rate. The output has new SDP when it is next connected, and is announced
with that.

A packet of 1 ms has room for 5 channels at 96 kHz, and for 10 at 48 kHz. With more than 5, only 48 kHz
is offered. The rate is not kept when the device is restarted.

## Time

Samples are played by PTP time, a fixed `--link-offset` after they were sent, so both ends need the
same time. Between machines that wants [linuxptp](https://linuxptp.nwtime.org)'s `ptp4l`, and there
are three ways to take the time from it:

- From the system's TAI clock, if `ptp4l` sets it, or `phc2sys` does. This is what happens unless
  another is asked for.
- With `--ptp-clock /dev/ptp0`, from the network card's own clock, if `ptp4l` sets that. The system's
  clock is left as it is. Reading it may need root.
- With `--ptp-offset`, from what `ptp4l` measures without setting anything, for a card that has no
  clock:

  ```sh
  sudo ptp4l -S -4 -s -i eth0 --free_running 1
  ```

The last two are also for a grandmaster whose time is not TAI, as that of some audio equipment is not.

`ptp4l` cannot run on a bridge. If that is what has the machine's address, give it a port of its own,
here with an address on that network that nothing else has:

```sh
sudo ip link add ptp0 type veth peer name ptp0br
sudo ip link set ptp0br master br0 up
sudo ip address add <address>/32 dev ptp0
sudo ip link set ptp0 up
```

The device asks `ptp4l` which clock it follows, on the socket that it has for that. Once `ptp4l` is
synchronized, the SDP names the grandmaster, which other equipment may insist on; until then, it
names only this machine. The object `PTP` says which it is. If `ptp4l` is not in domain 0, say so with
`--ptp-domain`. The device takes its word for it: whether `phc2sys` is keeping up is not checked.
If `ptp4l` stops answering, the time goes on from what it was, and the SDP again names only this machine.

## Launch times

A packet goes when a thread that wakes every millisecond makes it, and so later if the machine is
busy. With `--launch-lead 3000` each is instead made 3 ms before it is to go, with that time on it,
for Linux to send it then. That has to be set up on the interface first, or packets go 3 ms early:

```sh
sudo tc qdisc replace dev eth0 root handle 1: prio bands 2 priomap 1 1 1 1 1 0 1 1 1 1 1 1 1 1 1 1
sudo tc qdisc replace dev eth0 parent 1:1 etf clockid CLOCK_TAI delta 300000
```

`delta` is how long before the time, in nanoseconds, Linux hands each packet to the network card. As
it is here the card sends it at once, so all go about 0.3 ms early, but evenly. Some cards, such as
Intel's I210, can keep each until its exact time. For those `etf` has the option `offload`, which has
not been tried here: see `man tc-etf`. It needs the card's own clock to have the same time.

This goes by the system's TAI clock, so not with `--ptp-clock` or `--ptp-offset`. The interface's
other packets are sent as before, but by the first of those commands in place of whatever it had.
`sudo tc qdisc del dev eth0 root` undoes them both.
