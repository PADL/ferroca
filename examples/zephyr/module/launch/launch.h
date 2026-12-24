/* Launch times: when the Ethernet hardware is to send each packet, by its PTP clock. A packet that
 * is made early and waits there goes when it should, whatever the processor was doing.
 *
 * A packet has its own in net_pkt_set_timestamp_ns(), or in SCM_TXTIME if it is sent by a socket. */

#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* How long before a packet is to go it should be made, in nanoseconds, or zero if the first
 * interface has no launch times and sends everything at once. */
uint32_t launch_lead(void);

#ifdef __cplusplus
}
#endif
