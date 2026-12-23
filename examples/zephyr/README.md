# ferroca on Zephyr

A mixer channel (gain, mute, polarity, delay, source) on TCP and UDP port 65000. `src/main.c`
wraps the parts of Zephyr that Rust cannot call; `rust/src/port.rs` is the executor, sockets
and clock; `rust/src/lib.rs` is the device.

In QEMU, which needs no board and no privileges:

```sh
rustup target add thumbv7m-none-eabi
west build -b mps2/an385 -d /tmp/ferroca-zephyr <path to this directory>
west build -d /tmp/ferroca-zephyr -t run      # ctrl-a x ends it
ocacli -h localhost -p 65000 -c tree
```

In QEMU the network stops after some tens of connections opened and dropped within a moment.
Zephyr's own `samples/net/sockets/echo` does the same.
