/* The PTP clock that the Ethernet hardware times frames by, for gPTP to steer. */

#include <string.h>
#include <zephyr/drivers/ptp_clock.h>
#include <zephyr/kernel.h>
#include <zephyr/net/ethernet.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/net_pkt.h>
#include <zephyr/net/phy.h>

#include "avb.h"

/* The hardware takes microseconds. A peer waits this long at the most for its answer. */
#define SENT_TIMEOUT K_MSEC(10)

static K_SEM_DEFINE(is_sent, 0, 1);
static int64_t sent_at;

static const struct device *ptp_clock(void)
{
	return net_eth_get_ptp_clock(net_if_get_default());
}

int64_t clock_now(void)
{
	struct net_ptp_time time = {0};

	(void)ptp_clock_get(ptp_clock(), &time);
	return net_ptp_time_to_ns(&time);
}

/* Drivers only adjust() by less than a second, and the first step is of decades. What is
 * lost between reading and setting is little enough for the rate to make up. */
void clock_step(int64_t by)
{
	struct net_ptp_time time = ns_to_net_ptp_time(MAX(clock_now() + by, 0));

	if (ptp_clock_set(ptp_clock(), &time) < 0) {
		printk("the PTP clock cannot be set\n");
	}
}

void clock_set_rate(double rate)
{
	if (ptp_clock_rate_adjust(ptp_clock(), rate) < 0) {
		printk("the PTP clock cannot run at that rate\n");
	}
}

/* On the network's own thread. */
static void on_sent(struct net_pkt *packet)
{
	sent_at = net_pkt_timestamp_ns(packet);
	k_sem_give(&is_sent);
}

bool clock_send(const uint8_t *message, size_t len, int64_t *sent)
{
	static const uint8_t neighbour[] = {0x01, 0x80, 0xc2, 0x00, 0x00, 0x0e};
	static struct net_if_timestamp_cb callback;
	struct net_if *iface = net_if_get_default();
	/* the others only say when these went */
	bool is_event = (message[0] & 0x0f) < 8;
	struct net_pkt *packet =
		net_pkt_alloc_with_buffer(iface, len, AF_UNSPEC, 0, K_NO_WAIT);
	bool is_known = false;

	if (packet == NULL) {
		return false;
	}
	net_pkt_set_ll_proto_type(packet, NET_ETH_PTYPE_PTP);
	(void)net_linkaddr_set(net_pkt_lladdr_dst(packet), neighbour, sizeof(neighbour));
	if (net_pkt_write(packet, message, len) < 0) {
		net_pkt_unref(packet);
		return false;
	}
	if (!is_event) {
		net_if_queue_tx(iface, packet);
		return true;
	}

	/* kept until its time is known, so that no later packet is taken for it */
	net_pkt_ref(packet);
	net_pkt_set_tx_timestamping(packet, true);
	k_sem_reset(&is_sent);
	net_if_register_timestamp_cb(&callback, packet, iface, on_sent);
	net_if_queue_tx(iface, packet);
	if (k_sem_take(&is_sent, SENT_TIMEOUT) == 0) {
		*sent = sent_at;
		is_known = true;
	}
	net_if_unregister_timestamp_cb(&callback);
	net_pkt_unref(packet);
	return is_known;
}

uint32_t clock_link_speed(void)
{
	const struct device *phy = net_eth_get_phy(net_if_get_default());
	struct phy_link_state state;

	if (phy == NULL || phy_get_link_state(phy, &state) < 0) {
		return 0;
	}
	return PHY_LINK_IS_SPEED_1000M(state.speed)  ? 1000
	       : PHY_LINK_IS_SPEED_100M(state.speed) ? 100
						     : 10;
}
