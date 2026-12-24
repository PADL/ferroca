# What the Zephyr examples share

A Zephyr module that each example adds for itself. It has a board, a codec's driver, and sound that
follows the network's clock.

## The MaaXBoard RT

Avnet's MaaXBoard RT has an i.MX RT1176, which Zephyr supports, but Zephyr has no definition of the
board. `boards/avnet/maaxboard_rt` is one, for the Cortex-M7:

```sh
west build -b maaxboard_rt/mimxrt1176/cm7 <an example>
```

That uses the 100 Mb/s port. For the gigabit one, add
`-- -DEXTRA_DTC_OVERLAY_FILE=<this directory>/boards/avnet/maaxboard_rt/gigabit.overlay`.

**It has not been run on a board yet.** What it says of the pins, the flash and the SDRAM is from
Avnet's guide and its own programs. These are still to be seen:

- the flash. LinkServer needs Avnet's `MaaXBoard_S26KS256.cfx` to write it, instead of what it has
  for NXP's kit. NXP-MCUBootUtility can write it over USB with the jumper J19 at 2-3.
- whether either Ethernet PHY has a reset or interrupt pin. The board is described without.
- the headset's microphone, which is not set up. The four on the board have their pins, but nothing
  uses them.

## Sound

`sound/sound.h` plays through the board's SGTL5000, whose driver is `drivers/sgtl5000.c`. The
processor gives the codec its clock, and adjusts it so that as much sound is always waiting. The
codec then runs at the rate that the sound comes at, whatever clock that is by. This waits for 4 ms
of sound. That may be at 48 or 96 kHz, and changing it leaves the volume as it was. The codec's clock
is the same for both: 24.576 MHz.

`sound/media_clock.h` says which sample it is at a given time. It goes by PTP's own time, as AES67
does, or by a CRF stream's timestamps, as Milan may. The Milan example uses it, and the AES67 one has
the same from its own engine.

Both play through `sound/player.h`, which does nothing where there is no codec. Built for Linux it is
`test/recorder.c` instead, and what is played goes to a file.

That the PLL can be adjusted while it runs, and without a click, is also still to be seen on a
board.

## Controls

The AES67 and Milan examples both have these, from `../port/src/controls.rs`:

| Number | Role | |
|---|---|---|
| 8192 | Headphones | |
| 8193 | Gain | -51.5 to 12 dB, by halves. It starts at -20 |
| 8194 | Mute | |
| 8195, 8196 | Left Level, Right Level | peaks, before the gain |
| 8197 | Clock Adjustment (ppm) | how much faster the codec's clock has been made |
| 8198 | Interruptions | times that too little sound came, or too much |
| 8208 | Board | |
| 8209 | Identify | blinks the LED |
| 8210 | Button | tells controllers when it is pressed |

What a board does not have is left out, so a Nucleo has only the last three.

## Launch times

The examples' streams are to go at even intervals, but the processor may be busy when a packet is due.
Hardware that has launch times is given each packet early, and sends it when its PTP clock gets to the
time that it was given. `launch/launch.h` says how early that is. Of the boards here, only the i.MX
RT1170's gigabit port can do this, which is `ENET_1G`: the 10/100 one cannot, and nor can a Nucleo's.
There packets are sent when they are made, as they are on any board whose driver lacks this.

Zephyr's driver for that port does not have it, so `patches` has a change to it, for Zephyr 4.5:

```sh
git -C $ZEPHYR_BASE apply $PWD/patches/0001-eth_nxp_enet-launch-times.patch
```

The examples need nothing else, and build and run without it. `CONFIG_FERROCA_LAUNCH_LEAD_US` is how
early packets are made. **This has been built, but not run on a board.** NXP says little about how the
hardware behaves, so the driver timestamps one packet in 16, and logs a warning if one goes early.

## Testing

None of these needs a board. The arithmetic of the clocks, on the machine itself: see
`test/clocks.c`. The driver and the sound, with a codec and an I2S that are simulated:

```sh
west build -b native_sim/native/64 -d /tmp/ferroca-sound test/sound && /tmp/ferroca-sound/zephyr/zephyr.exe
```

Launch times, with a thread that keeps packets as the hardware would, are in either example's own tests
if it is built with `-DEXTRA_CONF_FILE=<this folder>/test/simulated/launch.conf`. That shows that the
examples give packets the right times in time, but says nothing of the driver.

And the controls, over OCA, in either example: see `test/controls.py`.
