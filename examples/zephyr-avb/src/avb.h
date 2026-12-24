/* A Milan entity whose inputs and outputs are what `enum stream_kind` has, on statusbar's AVB stack.
 * It does no I/O: it is given messages and the time, and hands messages to avb_send(). `now` is in
 * milliseconds, and the PTP clock's times in nanoseconds. Everything is called on one thread, and an
 * input or output is always one that there is. `rust/src/avb.rs` says some of this again. */

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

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

/* What the others need is called once, first, and then avb_set_link() when there is one.
 * Returns the entity's ID. */
uint64_t avb_start(const uint8_t mac[6], int64_t now);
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
void avb_set_started(uint16_t input, bool started);

/* Says that sound has this many samples in a second, where it had STREAM_FIRST_RATE, and so needs
 * more or less of the network. An output is not declared again until the bridge has forgotten what
 * it was, as IEEE 802.1Q has it: that takes 20 to 30 s, and nobody can listen meanwhile. */
void avb_set_rate(uint32_t rate, int64_t now);

struct avb_input avb_get_input(uint16_t input);
struct avb_stream avb_get_output(uint16_t output);
/* Whether a listener is ready for an output, and so whether it is to be sent. */
bool avb_is_output_wanted(uint16_t output);
struct avb_time avb_get_time(void);

/* The application's: sends an Ethernet frame, or not if there is no room. On any thread. */
void avb_send(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len);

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
