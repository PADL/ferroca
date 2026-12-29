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

The Milan example has been run on one, with sound, by the 100 Mb/s port. Zephyr 4.5 needs these first:

```sh
git -C $ZEPHYR_BASE apply $PWD/patches/0002-eth_nxp_enet-packet-references.patch
git -C $ZEPHYR_BASE apply $PWD/patches/0003-clock_control_mcux_ccm_rev2-sai-rates.patch
```

Without the first, packets are freed while they are in use, and a busy board soon stops. Without the
second, the codec is told the wrong clock, and there is no sound.

NXP's `blhost` can write the flash over USB, with the jumper J19 at 2-3. LinkServer needs Avnet's
`MaaXBoard_S26KS256.cfx`, instead of what it has for NXP's kit, which has not been tried.

These are still to be seen:

- the gigabit port.
- whether either Ethernet PHY has a reset or interrupt pin. The board is described without.
- the headset's microphone, which is not set up. The four on the board have their pins, but nothing
  uses them.

## Sound

`sound/sound.h` plays through the board's SGTL5000, whose driver is `drivers/sgtl5000.c`. The
processor gives the codec its clock, and adjusts it so that the codec is given each sample when the
media clock gets to it. That may be at 48 or 96 kHz, and changing it leaves the volume as it was. The
codec's clock is the same for both: 24.576 MHz.

On an i.MX RT1170 a timer counts the audio PLL, and is read together with the PTP clock. The PLL is
adjusted by how far apart the two say that the sample being played and the one that is due are.
`CONFIG_FERROCA_SOUND_QUEUE_US` is how much waits to be played. Sound is sent that long before it is
due, so it has to have come by then. The Milan example has it be 1 ms on a MaaXBoard RT, as Milan has
samples be played 2 ms after they are sent. What the codec itself takes is not allowed for, nor has the
delay to its output been measured.

The AES67 example does not say yet when samples are due. It goes by how much is waiting, of 4 ms, which
is less exact and has them be played that much later.

`sound/media_clock.h` says which sample it is at a given time. It goes by PTP's own time, as AES67
does, or by a CRF stream's timestamps, as Milan may. The Milan example uses it, and the AES67 one has
the same from its own engine.

Both play through `sound/player.h`, which does nothing where there is no codec. Built for Linux it is
`test/recorder.c` instead, and what is played goes to a file.

On a MaaXBoard RT, with a stream from another device, the two clocks settle to within a microsecond of
each other in about half a minute, by gPTP, by a CRF stream and by the sound's own timestamps.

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
| 8209 | Identify | lights the LED for 5 s |
| 8210 | Button | does the same, and tells controllers that it was pressed |

What a board does not have is left out, so a Nucleo has only the last three, and one with neither an LED
nor a button has only Identify of those. In the Milan example that is also the entity's `IDENTIFY` control:
whether OCA, an AVDECC controller or the button has it lit, all of them see that it is, and then is not.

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
