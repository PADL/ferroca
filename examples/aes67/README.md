# An AES67 device

One stream input and one output, on the AES67 stack in
[statusbar-aes67](https://github.com/PADL/statusbar-aes67). It runs on Linux, needs neither root
nor a sound card, and is connected with OCA, by SDP.

- `src/main.rs` is the OCA device: `ferroca::aes67` does CM4, and has the engine do the rest.
- `cpp/engine.cpp` puts the stack behind `cpp/engine.h`, with a thread for the audio.
- `cpp/audio.cpp` makes the audio that is sent, and keeps what is received until it is played.
- `src/engine.rs` is `cpp/engine.h` in Rust, and the only unsafe code.
- `build.rs` compiles the engine and the 17 of statusbar's files that it needs.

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

Each is an OCA device on TCP port 65000. With [`ocacli`](https://github.com/PADL/SwiftOCA), have
one of them send:

```sh
ocacli -h stage -c 'cd "AES67 Streams"' -c 'apply-endpoint-command Output connectAndStart'
```

It prints its SDP. Save that to a file, `stage.sdp`, and have the other receive it:

```sh
ocacli -h desk -c 'cd "AES67 Streams"' -c "connect-endpoint Input \"$(cat stage.sdp)\" true"
ocacli -h desk -c 'cd "AES67 Streams"' -c get-endpoints -c 'get-endpoint-counters 1'
```

`disconnect-endpoint Input` ends it. An input whose stream stops coming has the error code 1 until it
is back. When a device refuses something, it prints why.

Run it with no arguments for its options. The streams are 24-bit, at 48 kHz, and those sent have 1 ms
packets. What is sent is samples that say which they are, for the test, or with `--tone`, 1 kHz.

To listen, record to a program that plays it:

```sh
target/debug/ferroca-aes67 --record >(aplay -t raw -f S32_LE -r 48000 -c 2) eth0
```

A sound card has its own clock, so this will click now and then as it and PTP drift apart.

## Time

Samples are played by PTP time, a fixed `--link-offset` after they were sent, so both ends need the
same time. They take it from the system's TAI clock, which between machines wants `ptp4l`, and
`phc2sys` if the network card has a clock of its own. The SDP does not name the grandmaster yet,
only this machine.
