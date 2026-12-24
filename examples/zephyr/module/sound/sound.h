/* SPDX-License-Identifier: MIT */

/* Plays sound through the board's codec, which is the devicetree's `audio_codec`, on the I2S of its
 * alias `i2s-codec-tx`.
 *
 * It is an SGTL5000's headphone output.
 *
 * Send it sound at the rate that the media clock runs at, whatever that follows: PTP, gPTP or a
 * CRF stream, for which see media_clock.h. The codec has a clock of its own, which this keeps to
 * the rate that sound comes at, on processors where it knows how to: see steer() in sound.c. On
 * others there is a gap of a few milliseconds whenever the two have drifted that far apart. */

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Returns zero, or a negated errno. This waits for nearly half a second while the codec starts. */
int sound_open(void);

/* The headphones', in half decibels. It starts low, so that nobody is deafened by what is connected
 * first. */
#define SOUND_GAIN_MIN   (-103)
#define SOUND_GAIN_MAX   24
#define SOUND_GAIN_FIRST (-40)

/* These wait for the codec, which takes a fraction of a millisecond. */
int sound_set_gain(int half_decibels);
int sound_set_mute(bool is_muted);

/* Has what is sent from now on be at 48000 frames a second, as it is to begin with, or 96000. What
 * is waiting to be played is not. Nothing is to be sent meanwhile. Returns zero, also if there is
 * no sound open, or a negated errno. */
int sound_set_rate(uint32_t rate);

/* Sends a frame of 32-bit samples. Its first two channels are played, or the only one on
 * both sides. This never waits, and does nothing if there is no sound open. */
void sound_write(const int32_t *samples, size_t channels);

/* Keeps the codec to the rate that sound comes at. The thread that sends it is to call this about
 * every millisecond, when it has sent all that there is by then. */
void sound_update(void);

struct sound_status {
	/* of the codec's clock, by which it was made faster */
	int32_t ppb;
	/* waiting to be played */
	uint32_t frames;
	/* times that too little sound came, or too much */
	uint32_t interruptions;
};

struct sound_status sound_get_status(void);

/* The highest that a channel has been since this was last asked, before the gain. Full scale is
 * INT32_MAX. */
int32_t sound_take_peak(size_t channel);

#ifdef __cplusplus
}
#endif
