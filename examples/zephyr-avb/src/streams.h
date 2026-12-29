/* What goes in the entity's streams: sound each way, and each way a clock to count samples by.
 * This does no I/O, and only one of these is to be called at a time, which audio.c sees to. Times
 * are nanoseconds of gPTP's, and `uptime` is milliseconds. */

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The entity has one of each as an input, and one as an output. */
enum stream_kind {
	/* AAF: 2 channels at 48 or 96 kHz, of 32-bit samples. An input takes others: see streams_listen() */
	STREAM_AUDIO,
	/* CRF: when every 96th of a 48 kHz clock's samples is, whichever sound has */
	STREAM_CLOCK,
	STREAM_KINDS,
};

/* What samples are counted by: AVDECC's clock sources, by the same numbers. */
enum stream_clock {
	STREAM_CLOCK_GPTP,
	/* the clock input's stream */
	STREAM_CLOCK_CRF,
	/* the timestamps of the stream of sound that is played */
	STREAM_CLOCK_SOUND,
	STREAM_CLOCKS,
};

/* The input whose stream a clock is, or STREAM_KINDS if it is gPTP's. */
static inline enum stream_kind stream_clock_input(enum stream_clock clock)
{
	return clock == STREAM_CLOCK_CRF ? STREAM_CLOCK : clock == STREAM_CLOCK_SOUND ? STREAM_AUDIO : STREAM_KINDS;
}

#define STREAM_FIRST_RATE 48000
#define STREAM_MOST_RATE  96000

/* Of what is sent and played, and the most that a stream which comes may have. */
#define STREAM_CHANNELS      2
#define STREAM_MOST_CHANNELS 8
/* What a channel that is played has in place of the stream's, if it is to be silent. */
#define STREAM_NO_CHANNEL    0xffff
/* How many samples of each channel an input has room for, at least, before they are to be played. */
#define STREAM_LEAST_KEPT 1024

/* What a frame of each has in it, from AVTP's header on: 125 us of sound, or one time. */
#define STREAM_AUDIO_SIZE(rate) (24 + (rate) / 8000 * STREAM_CHANNELS * 4)
#define STREAM_CLOCK_SIZE       (20 + 8)
#define STREAM_MOST_SIZE        STREAM_AUDIO_SIZE(STREAM_MOST_RATE)
/* The same of what may come. */
#define STREAM_MOST_RECEIVED    (24 + STREAM_MOST_RATE / 8000 * STREAM_MOST_CHANNELS * 4)

/* How a stream has been since the device started. An output only has the first three, `resets`,
 * which it has none of, `uncertain` and `frames`. */
struct stream_state {
	/* it is being sent, or arrives and is what was expected */
	bool is_running;
	uint64_t starts;
	uint64_t stops;
	/* those of `stops` that nobody asked for */
	uint64_t interruptions;
	/* frames that did not follow from the last */
	uint64_t gaps;
	uint64_t resets;
	uint64_t uncertain;
	uint64_t unsupported;
	/* that had a sample whose time to be played had passed, or was too far off to keep */
	uint64_t late;
	uint64_t early;
	uint64_t frames;
};

/* There is room for samples to be played `offset` after they are made. What is sent is 1 kHz, or samples that say
 * which they are. Frames are made `lead` before they are to go, for the hardware to keep until then, or
 * if that is zero, when they are to. What is played is given to the player `play_lead` before it is due. */
void streams_start(uint32_t offset, uint32_t lead, uint32_t play_lead, bool is_tone);

/* Has the clock count this many samples in a second, STREAM_FIRST_RATE or STREAM_MOST_RATE, which is
 * what is played. Sound that comes at another rate is let go by, and an output that has another is not
 * sent, until the two are the same. */
void streams_set_rate(uint32_t rate);

/* Has an input take the stream with an ID, or none if that is zero, which has this many samples in a
 * second, of each of so many channels. */
void streams_listen(enum stream_kind kind, uint64_t id, uint32_t rate, uint16_t channels);
/* Has each channel that is played be one of the stream's, or STREAM_NO_CHANNEL, from the next frame that
 * comes. To begin with all are silent, as is one that the stream does not have. */
void streams_set_sources(const uint16_t sources[STREAM_CHANNELS]);
/* Has samples be counted by one of these, STREAM_CLOCK_CRF to begin with. One that is a stream's is
 * gPTP's until something comes, and again once that input has none to take. If the stream goes silent,
 * they go on at the rate that it had. */
void streams_use_clock(enum stream_clock clock);
/* Which sample it is at a time, by that clock, how much of it has gone by, and which is the next that the
 * player is to be given. */
uint64_t streams_position(uint64_t now, double *fraction, uint64_t *next);
/* Has an output be sent, with an ID, or not if that is zero, whose samples are to be played `offset` after
 * they are made. */
void streams_talk(enum stream_kind kind, uint64_t id, uint32_t rate, uint32_t offset);

/* Takes what one frame had in it. `len` may be less than there was, which is `whole`, but only if
 * that is more than any of these streams has. */
void streams_receive(const uint8_t *avtp, size_t len, size_t whole, uint64_t now);
/* Sends and plays all that is due. Its clock is `is_certain` if gPTP has synchronized it. */
void streams_tick(uint64_t now, int64_t uptime, bool is_certain);

struct stream_state streams_get_input(enum stream_kind kind);
struct stream_state streams_get_output(enum stream_kind kind);

/* The application's: sends a frame with this in it, at `launch`, or at once if that is zero. What is
 * played goes to player.h. */
void streams_send(enum stream_kind kind, const uint8_t *avtp, size_t len, uint64_t launch);

#ifdef __cplusplus
}
#endif
