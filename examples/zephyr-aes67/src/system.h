/* What platform.cpp needs of Zephyr. It is C because on Linux, Zephyr's own socket headers and
 * the C library's, which the AES67 stack includes, cannot be in one file. */

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The processor's clock, in nanoseconds since about when it started. Something has to call this
 * at least once a second. */
uint64_t system_ns(void);
/* The same, and player_ticks() at that moment. */
uint64_t system_ns_and_ticks(uint32_t *ticks);
/* The clock that PTP keeps, since its epoch, or zero if there is none. */
uint64_t ptp_now(void);

/* The first interface's. */
void system_get_address(uint8_t address[4], uint8_t *prefix);
void system_get_mac(uint8_t mac[6]);

/* Null if there is no memory. */
void *lock_new(void);
void lock_free(void *lock);
/* False if it is taken, and this is not to wait for it. */
bool lock_take(void *lock, bool is_waiting);
void lock_give(void *lock);

/* Calls something every millisecond on a thread that others wait for. There is only one. */
void audio_start(void (*tick)(void *context), void *context);
void audio_stop(void);

/* These return a socket, or a negated errno. */
int udp_open_receiver(const uint8_t address[4], uint16_t port);
int udp_open_sender(uint8_t ttl, uint8_t dscp);
/* Also joins these, up to four in all, for what was opened with INADDR_ANY. */
int udp_join(int fd, const uint8_t group[4]);
void udp_close(int fd);
/* Neither waits. Returns the size of a datagram, which was cut short if it is `size`, or a
 * negated errno. */
int udp_receive(int fd, uint8_t *data, size_t size, uint8_t from[4], uint16_t *port);
/* It goes at `launch`, by the PTP clock, or if that is zero, at once. Only an interface that
 * launch_lead() is for can do the first. */
bool udp_send(int fd, const uint8_t *data, size_t size, const uint8_t to[4], uint16_t port,
	      uint64_t launch);

/* As configured, in microseconds: how long after its own time a sample is played, and the longest that
 * can be made. */
uint32_t system_link_offset(void);
uint32_t system_most_link_offset(void);

#ifdef __cplusplus
}
#endif
