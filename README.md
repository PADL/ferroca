# ferroca

The device side of [AES70](https://www.aes.org/standards/) (OCA) in Rust, for embedded Linux
and microcontrollers. For controllers, see [SwiftOCA](https://github.com/PADL/SwiftOCA).

```rust
let device = Device::new();
let gain = Gain::new("Main Gain");
gain.gain.set_range(-80.0, 10.0);
gain.gain.on_set(move |db| {
    let uart = uart.clone();
    // the controller is answered, and subscribers told, once this is done
    async move { uart.set_gain(db).await }
});
let gain = device.add(&device.root(), gain)?;

serve_tcp(&device, &TcpListener::bind("0.0.0.0:65000").await?).await?;
```

- **Async handlers.** Setting a property can wait for the hardware. If that fails, the
  controller is told why and nothing changes. A slow object holds up only itself.
- **`no_std`, with `alloc`.** Everything runs on one thread and nothing is spawned.
- **Standard classes and datatypes** are generated from the AES70-2 2024 model.
- **Transports:** TCP, UDP and Unix sockets on tokio. Others need only `embedded-io-async`'s
  `Read` and `Write`; the [Zephyr example](examples/zephyr) shows how.
- **Found by mDNS**, as `_oca._tcp`, with the `mdns` feature or Zephyr's own responder.
- **NMOS too, if wanted.** The `nmos` feature has broadcast controllers find a device's AES67 streams
  and connect them (IS-04 and IS-05). Without it there is none of that in the program.

## Try it

```sh
cargo run --features tokio --example actuators
ocacli -h localhost -p 65000 -c tree
```

SwiftOCA controllers need [PADL/SwiftOCA#239](https://github.com/PADL/SwiftOCA/pull/239).
Without it they fail the second time they look up an object whose class version is later than
theirs, such as a gain.

## Status

This is early work, and the API will change. Properties, locks, subscriptions (EV1 and EV2),
blocks, searches and counter notifiers work, and a device can refuse a controller whatever it likes
(`Device::on_access`). So does connection management (CM4), following drafts of its
adaptations:

- `ferroca::milan`, which the [Zephyr AVB example](examples/zephyr-avb) uses.
- `ferroca::aes67`, by SDP or from a list of streams. The [AES67 example](examples/aes67) uses it to
  send and receive audio, and [another](examples/zephyr-aes67) does on Zephyr, so far in simulation.

`ferroca::nmos` passes AMWA's own tests of a node, but for two that change where an output sends, which
AES70 has no way to do. It has been run on Linux only, though it builds without `std`.

Every other method answers `NotImplemented` unless the device handles it.
There is no TLS or WebSocket, for AES70 or NMOS, so who a controller is can only be told from its address or, on a Unix
socket, its user.

## The model

`cargo xtask gen --xmi <path>` writes `crates/ferroca/src/generated` from the AES70-2 XMI,
which is not included and must not be committed. Only changing the generator needs it.
`xtask/overrides.toml` holds what the model leaves out or gets wrong.

## Licence

MIT
