/* Ethernet for the AVB stack, beside Zephyr's own IP. */

#include "packet.h"

#include <errno.h>
#include <zephyr/kernel.h>
#include <zephyr/net/dhcpv4.h>
#include <zephyr/net/ethernet.h>
#include <zephyr/net/net_core.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/net_mgmt.h>
#include <zephyr/net/ptp_time.h>
#include <zephyr/sys/byteorder.h>
#include <zephyr/sys/sys_io.h>
#include <zephyr/zvfs/eventfd.h>

#include "audio.h"
#include "avb.h"

#define PTYPE_MSRP 0x22ea
#define PTYPE_MVRP 0x88f5
#define TAG_SIZE   4
/* AVTP's subtypes from here on are for control, such as ADP and ACMP, and those below are streams */
#define FIRST_CONTROL_SUBTYPE 0xf0
/* Those that wait hold on to the buffers that everything is received in. */
#define MOST_WAITING 16

/* what is not a stream, for the stack's thread, which waits on `event` */
K_MSGQ_DEFINE(waiting, sizeof(struct net_pkt *), MOST_WAITING, sizeof(void *));
static int event = -1;

/* AVB's own addresses are multicast, which a MAC passes on only when told to. */
static void accept_multicast(struct net_if *iface)
{
#if defined(CONFIG_ETH_SMSC911X)
	/* Zephyr's driver for QEMU's board has no way of asking, so set its MAC_CR register's
	 * "pass all multicast" here. The driver itself uses these registers only to start. */
	const uintptr_t base = DT_REG_ADDR(DT_INST(0, smsc_lan9220));
	const uint32_t busy = BIT(31), read = BIT(30), mac_cr = 1, all_multicast = BIT(19);
	uint32_t value;

	sys_write32(busy | read | mac_cr, base + 0xa4);
	while (sys_read32(base + 0xa4) & busy) {
	}
	value = sys_read32(base + 0xa8);
	sys_write32(value | all_multicast, base + 0xa8);
	sys_write32(busy | mac_cr, base + 0xa4);
	while (sys_read32(base + 0xa4) & busy) {
	}
#else
	int error = net_eth_promisc_mode(iface, true);

	if (error < 0) {
		printk("this board's Ethernet driver may not pass on multicast: %d\n", error);
	}
#endif
}

static void got_address(struct net_mgmt_event_callback *callback, uint64_t event,
			struct net_if *iface)
{
	char text[NET_IPV4_ADDR_LEN];
	struct in_addr *address = &iface->config.dhcpv4.requested_ip;

	printk("address %s\n", net_addr_ntop(AF_INET, address, text, sizeof(text)));
}

/* Leaves it for the stack's thread, which then has the packet. */
static enum net_verdict queue(struct net_if *iface, uint16_t type, struct net_pkt *packet)
{
	/* these protocols all say things again, so one there is no room for is not missed */
	if (k_msgq_put(&waiting, &packet, K_NO_WAIT) < 0) {
		return NET_DROP;
	}
	(void)zvfs_eventfd_write(event, 1);
	return NET_OK;
}

/* Streams go straight to where they are played, there being thousands of their frames a second. */
static enum net_verdict receive_avtp(struct net_if *iface, uint16_t type, struct net_pkt *packet)
{
	const size_t tag = type == NET_ETH_PTYPE_VLAN ? TAG_SIZE : 0;
	const size_t whole = net_pkt_get_len(packet);
	uint8_t data[TAG_SIZE + MAX(STREAM_AUDIO_SIZE, STREAM_CLOCK_SIZE)];
	const size_t len = MIN(whole, tag + sizeof(data) - TAG_SIZE);

	net_pkt_cursor_init(packet);
	if (len <= tag || net_pkt_read(packet, data, len) < 0 ||
	    (tag != 0 && sys_get_be16(data + 2) != NET_ETH_PTYPE_TSN)) {
		return NET_DROP;
	}
	if (tag == 0 && data[0] >= FIRST_CONTROL_SUBTYPE) {
		return queue(iface, type, packet);
	}
	audio_receive(data + tag, len - tag, whole - tag);
	net_pkt_unref(packet);
	return NET_OK;
}

ETH_NET_L3_REGISTER(avtp, NET_ETH_PTYPE_TSN, receive_avtp);
ETH_NET_L3_REGISTER(tagged, NET_ETH_PTYPE_VLAN, receive_avtp);
ETH_NET_L3_REGISTER(msrp, PTYPE_MSRP, queue);
ETH_NET_L3_REGISTER(mvrp, PTYPE_MVRP, queue);
ETH_NET_L3_REGISTER(gptp, NET_ETH_PTYPE_PTP, queue);

int packet_open(uint8_t mac[6])
{
	static struct net_mgmt_event_callback callback;
	struct net_if *iface = net_if_get_default();

	memcpy(mac, net_if_get_link_addr(iface)->addr, 6);
	event = zvfs_eventfd(0, ZVFS_EFD_NONBLOCK);
	if (event < 0) {
		return -errno;
	}
	accept_multicast(iface);
	net_mgmt_init_event_callback(&callback, got_address, NET_EVENT_IPV4_DHCP_BOUND);
	net_mgmt_add_event_callback(&callback);
	net_dhcpv4_start(iface);
	return event;
}

static void follow_link(int64_t now)
{
	static bool was_up;
	const bool is_up = net_if_is_up(net_if_get_default());

	if (is_up != was_up) {
		was_up = is_up;
		avb_set_link(is_up, now);
	}
}

int packet_receive(void)
{
	/* the longest of these protocols' */
	static uint8_t payload[NET_ETH_MTU];
	const int64_t now = k_uptime_get();
	struct net_pkt *packet;
	zvfs_eventfd_t count;

	if (k_msgq_get(&waiting, &packet, K_NO_WAIT) < 0) {
		/* one may have come just before this */
		(void)zvfs_eventfd_read(event, &count);
		if (k_msgq_get(&waiting, &packet, K_NO_WAIT) < 0) {
			return -EAGAIN;
		}
	}
	const size_t len = net_pkt_get_len(packet);

	follow_link(now);
	net_pkt_cursor_init(packet);
	if (len <= sizeof(payload) && net_pkt_read(packet, payload, len) == 0) {
		int64_t received = 0;

#if defined(CONFIG_PTP_CLOCK)
		if (net_pkt_is_rx_timestamping(packet)) {
			received = net_pkt_timestamp_ns(packet);
		}
#endif
		avb_receive(net_pkt_lladdr_src(packet)->addr, net_pkt_ll_proto_type(packet),
			    payload, len, received, now);
	}
	net_pkt_unref(packet);
	return 0;
}

void packet_tick(void)
{
	const int64_t now = k_uptime_get();

	follow_link(now);
	avb_tick(now);
	audio_follow();
}

struct net_pkt *packet_make(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len)
{
	struct net_if *iface = net_if_get_default();
	struct net_pkt *packet =
		net_pkt_alloc_with_buffer(iface, len, AF_UNSPEC, 0, K_NO_WAIT);

	if (packet == NULL) {
		return NULL;
	}
	net_pkt_set_ll_proto_type(packet, type);
	(void)net_linkaddr_set(net_pkt_lladdr_dst(packet), to, 6);
	(void)net_linkaddr_copy(net_pkt_lladdr_src(packet), net_if_get_link_addr(iface));
	if (net_pkt_write(packet, payload, len) < 0) {
		net_pkt_unref(packet);
		return NULL;
	}
	return packet;
}

void packet_send(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len,
		 uint64_t launch)
{
	struct net_pkt *packet = packet_make(to, type, payload, len);

	if (packet != NULL) {
		if (launch != 0) {
			net_pkt_set_timestamp_ns(packet, launch);
		}
		net_if_queue_tx(net_if_get_default(), packet);
	}
}

void avb_send(const uint8_t to[6], uint16_t type, const uint8_t *payload, size_t len)
{
	packet_send(to, type, payload, len, 0);
}
