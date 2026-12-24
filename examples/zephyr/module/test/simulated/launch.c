/* SPDX-License-Identifier: MIT */

/* Keeps each packet that has a launch time until then, as hardware would, but by a thread. The
 * linker has what calls these functions of Zephyr's call those here, and theirs are `__real`. */

#include <zephyr/drivers/ptp_clock.h>
#include <zephyr/kernel.h>
#include <zephyr/net/ethernet.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/net_pkt.h>

#define MOST_WAITING 256
#define SAID_EVERY   500
/* a packet with longer left was made before the clock was set to another time, and goes at once */
#define MOST_LEFT    ((int64_t)NSEC_PER_SEC / 2)

K_MSGQ_DEFINE(launch_waiting, sizeof(struct net_pkt *), MOST_WAITING, sizeof(void *));

void __real_net_if_try_queue_tx(struct net_if *iface, struct net_pkt *pkt, k_timeout_t timeout);
enum net_verdict __real_net_if_try_send_data(struct net_if *iface, struct net_pkt *pkt,
					     k_timeout_t timeout);

/* How long it is until a packet is to go, in nanoseconds. */
static int64_t time_left(struct net_pkt *pkt)
{
	struct net_ptp_time now = {0};

	(void)ptp_clock_get(net_eth_get_ptp_clock(net_pkt_iface(pkt)), &now);
	return net_pkt_timestamp_ns(pkt) - net_ptp_time_to_ns(&now);
}

static bool keep(struct net_pkt *pkt)
{
	static int64_t least = INT64_MAX;
	static int count;
	int64_t left;

	if (net_pkt_timestamp_ns(pkt) == 0 || net_pkt_is_tx_timestamping(pkt)) {
		return false;
	}
	left = time_left(pkt);
	if (left < -MOST_LEFT || left > MOST_LEFT) {
		return false;
	}
	least = MIN(least, left);
	if (++count % SAID_EVERY == 0) {
		printk("launch: packets came %lld us before they were to go\n", least / 1000);
		least = INT64_MAX;
	}
	return k_msgq_put(&launch_waiting, &pkt, K_NO_WAIT) == 0;
}

void __wrap_net_if_try_queue_tx(struct net_if *iface, struct net_pkt *pkt, k_timeout_t timeout)
{
	if (!keep(pkt)) {
		__real_net_if_try_queue_tx(iface, pkt, timeout);
	}
}

enum net_verdict __wrap_net_if_try_send_data(struct net_if *iface, struct net_pkt *pkt,
					     k_timeout_t timeout)
{
	return keep(pkt) ? NET_OK : __real_net_if_try_send_data(iface, pkt, timeout);
}

static void launch(void *a, void *b, void *c)
{
	struct net_pkt *pkt;

	printk("launch: simulated\n");
	while (true) {
		int64_t left;

		k_msgq_get(&launch_waiting, &pkt, K_FOREVER);
		while ((left = time_left(pkt)) > 0 && left <= MOST_LEFT) {
			k_sleep(K_NSEC(left));
		}
		/* what is made of a UDP datagram has no link address yet, and a frame has */
		if (net_pkt_family(pkt) == AF_INET) {
			if (__real_net_if_try_send_data(net_pkt_iface(pkt), pkt, K_NO_WAIT) == NET_DROP) {
				net_pkt_unref(pkt);
			}
		} else {
			__real_net_if_try_queue_tx(net_pkt_iface(pkt), pkt, K_NO_WAIT);
		}
	}
}

K_THREAD_DEFINE(launcher, 4096, launch, NULL, NULL, NULL, K_PRIO_COOP(1), 0, 0);
