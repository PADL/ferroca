# ferroca on Zephyr

A mixer channel (gain, mute, polarity, delay, source) on TCP and UDP port 65000. `rust/src/lib.rs` is
the device. `port/` is what it needs of Zephyr, for any device: `port.c` wraps the parts that
Rust cannot call, and the crate beside it is the executor, sockets and clock.

In QEMU, which needs no board and no privileges:

```sh
rustup target add thumbv7m-none-eabi
west build -b mps2/an385 -d /tmp/ferroca-zephyr <path to this directory>
west build -d /tmp/ferroca-zephyr -t run      # ctrl-a x ends it
ocacli -h localhost -p 65000 -c tree
```

In QEMU the network stops after some tens of connections opened and dropped within a moment.
Zephyr's own `samples/net/sockets/echo` does the same.
