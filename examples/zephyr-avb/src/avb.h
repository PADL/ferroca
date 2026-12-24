/* A Milan entity with one input stream and one output, on statusbar's AVB stack. It does no
 * I/O: it is given frames and the time, and hands frames to avb_send(). Times are in
 * milliseconds. Everything is called on one thread. `rust/src/avb.rs` says all this again. */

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

/* What the others need is called once, first. Returns the entity's ID. */
uint64_t avb_start(const uint8_t mac[6], int64_t now);
void avb_receive(const uint8_t *frame, size_t len, int64_t now);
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

/* The application's: puts a whole Ethernet frame on the network. */
void avb_send(const uint8_t *frame, size_t len);

#ifdef __cplusplus
}
#endif
