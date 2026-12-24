/* Ethernet for the AVB stack. What it receives goes to avb_receive() and audio_receive(). */

#pragma once

#include <stddef.h>
#include <stdint.h>
#include <zephyr/net/net_pkt.h>

/* Has the interface's address. Returns what can be read when packet_receive() has something, or a
 * negated errno. avb_start() is to be called straight after. */
int packet_open(uint8_t mac[6]);
/* Gives the stack one message, or returns -EAGAIN if none is waiting. */
int packet_receive(void);
/* Has the stack do what is due: at least every 10 ms. */
void packet_tick(void);

/* A packet for the first interface to send, or null if there is no memory. */
struct net_pkt *packet_make(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len);
/* Sends one when the PTP clock gets to `launch`, if the interface has launch times, or at once if
 * that is zero. */
void packet_send(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len,
		 uint64_t launch);
