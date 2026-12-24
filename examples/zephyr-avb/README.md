# A Milan device on Zephyr

An endpoint with one stream input and one output, whose connections are made over OCA (AES70's
CM4, as adapted to Milan). It runs beside [statusbar](https://github.com/PADL/statusbar-avb)'s
AVB stack, which does ADP, ACMP, MSRP and MVRP.

No AVDECC controller is involved. The device is itself the Milan listener, so what OCA asks of it
is what an AVDECC controller would have:

| OCA, of the session agent | Milan |
|---|---|
| `ConfigureConnection` | `BIND_RX`, waiting to be started |
| `SetStreamingEnabled` | `START_STREAMING`, `STOP_STREAMING` |
| `ResetSession` | `UNBIND_RX` |

AVDECC controllers can bind it too, and OCA controllers are told when one does.

- `src/avb.cpp` puts the AVB stack behind `src/avb.h`. It does no I/O.
- `src/packet.c` is raw Ethernet, beside Zephyr's own IP.
- `rust/src/lib.rs` joins that to `ferroca::milan`, on one thread.

## Try it

This wants [statusbar-core](https://github.com/PADL/statusbar-core) as `core` and statusbar-avb as
`avb`, side by side in one directory, and runs two of the device
in QEMU on one Ethernet:

```sh
export STATUSBAR_DIR=<that directory>
west build -b mps2/an385 -d /tmp/ferroca-avb <path to this directory>
./pair.sh /tmp/ferroca-avb        # ctrl-c ends it
```

They are on ports 65010 and 65011. Connect the first's input to the second's output, whose
`get-endpoints` says what it is called:

```sh
ocacli -h localhost -p 65011 -c 'cd "Milan Streams"' -c get-endpoints
ocacli -h localhost -p 65010 -c 'cd "Milan Sessions"' \
  -c 'configure-connection 1 525400fffe000002:0' -c 'set-streaming-enabled 1 true'
ocacli -h localhost -p 65010 -c 'cd "Milan Sessions"' -c get-sessions
ocacli -h localhost -p 65010 -c 'cd "Milan Sessions"' -c 'reset-session 1'
```

## What it is not

This manages connections and carries no audio.

- There is no gPTP, so it does not bind to a talker that has a grandmaster.
- There is no AECP, so AVDECC controllers see it but cannot read its descriptors.
- The output's address is made from the MAC address, where MAAP should find a free one.
- The output is always declared, where Milan waits for a listener to ask.
- A talker that goes silent is noticed when the bridge withdraws it. With no bridge between
  them, as here, it is not.
- It has run only in QEMU. There, a device that was paused may stop receiving.
