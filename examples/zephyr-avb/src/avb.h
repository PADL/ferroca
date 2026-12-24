/* A Milan entity with one input stream and one output, on statusbar's AVB stack. It does no
 * I/O: it is given frames and the time, and hands frames to avb_send(). `now` is in
 * milliseconds, and the PTP clock's times in nanoseconds. Everything is called on one thread. `rust/src/avb.rs` says all this again. */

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
};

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
/* `received` is when by the PTP clock, or zero if that is not known. */
void avb_receive(const uint8_t *frame, size_t len, int64_t received, int64_t now);
/* Runs whatever timers are due: at least every 10 ms. */
void avb_tick(int64_t now);

/* These return an ACMP status, zero being success. */
uint8_t avb_bind(uint64_t talker, uint16_t talker_output, int64_t now);
uint8_t avb_unbind(int64_t now);
void avb_set_started(bool started);

struct avb_input avb_get_input(void);
struct avb_stream avb_get_output(void);
/* Whether a listener is ready for the output, and so whether it would be sent. */
bool avb_is_output_wanted(void);
struct avb_time avb_get_time(void);

/* The application's: puts a whole Ethernet frame on the network. */
void avb_send(const uint8_t *frame, size_t len);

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
