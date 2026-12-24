# An AES67 device

One stream input and one output, on the AES67 stack in
[statusbar-aes67](https://github.com/PADL/statusbar-aes67). It runs on Linux, needs neither root
nor a sound card, and is connected with OCA, by name or by SDP.

- `src/main.rs` is the OCA device: `ferroca::aes67` does CM4, and has the engine do the rest.
- `src/sources.rs` keeps the list of streams that are heard of by SAP, for controllers.
- `src/ptp.rs` asks `ptp4l` which clock it follows.
- `cpp/engine.cpp` puts the stack behind `cpp/engine.h`, with a thread for the audio.
- `cpp/audio.cpp` makes the audio that is sent, and keeps what is received until it is played.
- `src/engine.rs` is `cpp/engine.h` in Rust, and the only unsafe code.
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

Run it with no arguments for its options. The streams are 24-bit, at 48 kHz, and those sent have 1 ms
packets. What is sent is samples that say which they are, for the test, or with `--tone`, 1 kHz.

To listen, record to a program that plays it:

```sh
target/debug/ferroca-aes67 --record >(aplay -t raw -f S32_LE -r 48000 -c 2) eth0
```

A sound card has its own clock, so this will click now and then as it and PTP drift apart.

## Time

Samples are played by PTP time, a fixed `--link-offset` after they were sent, so both ends need the
same time. They take it from the system's TAI clock, which between machines wants
[linuxptp](https://linuxptp.nwtime.org): `ptp4l`, and `phc2sys` if the network card has a clock of
its own.

The device asks `ptp4l` which clock it follows, on the socket that it has for that. Once `ptp4l` is
synchronized, the SDP names the grandmaster, which other equipment may insist on; until then, it
names only this machine. The object `PTP` says which it is. If `ptp4l` is not in domain 0, say so with
`--ptp-domain`. The device takes its word for it: whether `phc2sys` is keeping up is not checked.
