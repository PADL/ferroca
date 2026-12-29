/* A Milan entity whose inputs and outputs are what `enum stream_kind` has, on statusbar's AVB
 * stack. It does no I/O: it is given messages and the time, hands messages to avb_send(), and has
 * the application's clock_*() and audio_*() do what AVDECC controllers ask. `now` is in
 * milliseconds, and the PTP clock's times in nanoseconds. Everything is called on one thread, and
 * an input or output is always one that there is. `rust/src/avb.rs` says some of this again. */

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "streams.h"

#ifdef __cplusplus
extern "C" {
#endif

enum avb_progress {
	AVB_UNBOUND,
	AVB_AWAITING_TALKER,
	AVB_PROBING,
	AVB_UNRESERVED,
	AVB_RESERVED,
};

struct avb_stream {
	uint64_t id;
	uint8_t mac[6];
	uint16_t vlan;
	/* how long after samples are made they are to be played, in nanoseconds, if that is known */
	uint32_t offset;
};

/* What it is for the outputs. */
#define AVB_PRESENTATION_OFFSET (CONFIG_FERROCA_PRESENTATION_OFFSET_US * 1000U)

struct avb_input {
	uint64_t talker;
	uint64_t failure_bridge;
	/* all zero unless unreserved or reserved */
	struct avb_stream stream;
	uint32_t latency;
	uint16_t talker_output;
	uint8_t progress;
	uint8_t acmp_status;
	uint8_t failure_code;
	bool started;
};

/* How gPTP is doing. All zero where there is no PTP clock. */
struct avb_time {
	uint64_t grandmaster;
	int64_t offset;
	int64_t link_delay;
	/* whether the neighbour does gPTP too */
	bool is_capable;
	bool is_synchronized;
};

/* What the others need is called once, first, and then avb_set_link() when there is one. AVDECC
 * controllers see the name. Returns the entity's ID. */
uint64_t avb_start(const uint8_t mac[6], const char *name, int64_t now);
void avb_set_link(bool is_up, int64_t now);
/* Takes what an Ethernet frame of a `type` had in it. `received` is when by the PTP clock, or zero if
 * that is not known. */
void avb_receive(const uint8_t from[6], uint16_t type, const uint8_t *payload, size_t len,
		 int64_t received, int64_t now);
/* Runs whatever timers are due: at least every 10 ms. */
void avb_tick(int64_t now);

/* These return an ACMP status, zero being success. */
uint8_t avb_bind(uint16_t input, uint64_t talker, uint16_t talker_output, int64_t now);
uint8_t avb_unbind(uint16_t input, int64_t now);

/* These return an AECP status, zero being success, and tell AVDECC controllers what is new. While one
 * of those has the entity locked, they are refused. */
uint8_t avb_set_started(uint16_t input, bool started);
/* How many samples in a second the device's own clock has: an AVDECC audio unit's sampling rate. It is
 * STREAM_FIRST_RATE to begin with, or can be STREAM_MOST_RATE. The input of sound goes with it, so this
 * is refused while that is bound. The output stays as it is, and is only sent while it has the same rate. */
uint8_t avb_set_rate(uint32_t rate, int64_t now);
/* The same of a stream of sound, which is an AVDECC stream's format. This is refused while an input is
 * bound, or has a channel that is played, which is to have the clock's rate, or while somebody listens to
 * an output. An output with another rate needs more or less of the
 * network, and is not declared again until the bridge has forgotten what it was, as IEEE 802.1Q has it:
 * that takes 20 to 30 s, and nobody can listen meanwhile. */
uint8_t avb_set_stream_rate(bool is_output, uint16_t index, uint32_t rate, int64_t now);
/* The status that the others here would return if an AVDECC controller has the entity locked, or zero. */
uint8_t avb_get_lock(void);

/* Whether an AVDECC controller has asked since the last time for the entity to identify itself, or to
 * stop, which `is_active` then says. To ask for what is already so is not to ask. How it does, and that
 * it stops after a while, is for others. */
bool avb_take_identify(bool *is_active);
/* Tells AVDECC controllers that it is, or no longer is, unless they know. This is never refused, as it is
 * already so. */
void avb_set_identifying(bool is_active, int64_t now);
/* Tells every AVDECC controller there is that somebody at the device wants it found. */
void avb_report_press(int64_t now);

uint32_t avb_get_rate(void);
uint32_t avb_get_stream_rate(bool is_output, uint16_t index);
/* How many channels it has, or none if it is of a clock's times. Only AVDECC controllers can have an
 * input take other than STREAM_CHANNELS. */
uint16_t avb_get_stream_channels(bool is_output, uint16_t index);
/* Which of the stream's channels each of the STREAM_CHANNELS that are played is, or STREAM_NO_CHANNEL.
 * AVDECC controllers choose, and to begin with they are the first two in order. */
void avb_get_sources(uint16_t sources[STREAM_CHANNELS]);
/* Which `enum stream_clock` the clock is to go by, which AVDECC controllers choose with SET_CLOCK_SOURCE. To begin with it is
 * the clock input's stream. A stream's is gPTP's while that input has none. */
uint16_t avb_get_clock_source(void);
struct avb_input avb_get_input(uint16_t input);
struct avb_stream avb_get_output(uint16_t output);
/* Whether a listener is ready for an output, and so whether it is to be sent. */
bool avb_is_output_wanted(uint16_t output);
struct avb_time avb_get_time(void);

/* The application's: sends an Ethernet frame, or not if there is no room. On any thread. */
void avb_send(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len);

/* The application's: keeps something for when the device next starts, by a number, or forgets it if
 * there is nothing of it. Milan has it keep what inputs are bound to, names, and whatever else
 * controllers set. */
void avb_save(uint16_t key, const void *data, size_t len);
/* False if there is none of just this length. */
bool avb_load(uint16_t key, void *data, size_t len);

/* The application's too, if CONFIG_PTP_CLOCK: the clock that frames are timed by. */
int64_t clock_now(void);
void clock_step(int64_t by);
/* How fast to run it, one being as it would by itself. */
void clock_set_rate(double rate);
/* Sends a gPTP message and waits for when it went. False if that is not known. */
bool clock_send(const uint8_t *message, size_t len, int64_t *sent);
/* Megabits per second, or zero. */
uint32_t clock_link_speed(void);

#ifdef __cplusplus
}
#endif
