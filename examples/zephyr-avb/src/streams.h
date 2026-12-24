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
	/* AAF: 2 channels at 48 or 96 kHz, of 32-bit samples */
	STREAM_AUDIO,
	/* CRF: when every 96th of a 48 kHz clock's samples is, whichever sound has */
	STREAM_CLOCK,
	STREAM_KINDS,
};

#define STREAM_FIRST_RATE 48000
#define STREAM_MOST_RATE  96000

/* What a frame of each has in it, from AVTP's header on: 125 us of sound, or one time. */
#define STREAM_AUDIO_SIZE(rate) (24 + (rate) / 8000 * 2 * 4)
#define STREAM_CLOCK_SIZE       (20 + 8)
#define STREAM_MOST_SIZE        STREAM_AUDIO_SIZE(STREAM_MOST_RATE)

/* How a stream has been since the device started. An output only has the first three and `frames`. */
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

/* Samples are to be played `offset` after they are made. What is sent is 1 kHz, or samples that say
 * which they are. Frames are made `lead` before they are to go, for the hardware to keep until then, or
 * if that is zero, when they are to. */
void streams_start(uint32_t offset, uint32_t lead, bool is_tone);

/* Has the clock count this many samples in a second, STREAM_FIRST_RATE or STREAM_MOST_RATE, which is
 * what is played. Sound that comes at another rate is let go by, and an output that has another is not
 * sent, until the two are the same. */
void streams_set_rate(uint32_t rate);

/* Has an input take the stream with an ID, or none if that is zero, which has this many samples in a
 * second. Samples are counted by gPTP's own clock until something comes for STREAM_CLOCK, and again
 * once it has none to take. If that goes silent, they go on at the rate that it had. */
void streams_listen(enum stream_kind kind, uint64_t id, uint32_t rate);
/* Or they always go by gPTP's own clock, if this is false. */
void streams_use_clock_input(bool is_used);
/* Has an output be sent, with an ID, or not if that is zero. */
void streams_talk(enum stream_kind kind, uint64_t id, uint32_t rate);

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
