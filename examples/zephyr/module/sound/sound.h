/* SPDX-License-Identifier: MIT */

/* Plays sound through the board's codec, which is the devicetree's `audio_codec`, on the I2S of its
 * alias `i2s-codec-tx`.
 *
 * It is an SGTL5000's headphone output.
 *
 * Send it sound at the rate that the media clock runs at, whatever that follows: PTP, gPTP or a
 * CRF stream, for which see media_clock.h. The codec has a clock of its own, which this keeps to
 * the media clock, on processors where it knows how to: see steer() in sound.c. On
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

/* When it is, by the media clock and by the codec's. */
struct sound_time {
	/* which sample it is, and how much of that has gone by: see media_clock_position() */
	uint64_t index;
	double fraction;
	/* the first that has not been sent */
	uint64_t next;
	/* sound_ticks(), read as soon as the time was that those are for */
	uint32_t ticks;
};

/* How long before a sample is to be heard it is to be sent, in nanoseconds. */
uint32_t sound_lead(void);

/* A count of the codec's own clock, or zero where there is none to be had. */
uint32_t sound_ticks(void);

/* Has the codec be given each sample when the media clock gets to it. The thread that sends sound is to
 * call this about every millisecond, when it has sent what it is to. If it cannot say when it is, or the
 * codec's clock is not counted, this only keeps sound_lead() waiting to be played, by how much there
 * seems to be, which is far less exact. What the codec itself takes is not allowed for. */
void sound_update(const struct sound_time *now);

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
