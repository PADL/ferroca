/* Whole Ethernet frames, for the AVB stack: IP goes on having its own. */

#include <errno.h>
#include <zephyr/kernel.h>
#include <zephyr/net/ethernet.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/dhcpv4.h>
#include <zephyr/net/net_mgmt.h>
#include <zephyr/net/ptp_time.h>
#include <zephyr/net/socket.h>
#include <zephyr/sys/sys_io.h>

#include "avb.h"

static int packet_fd;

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

/* A socket for every frame that arrives, and the interface's address. */
int packet_open(uint8_t mac[6])
{
	static struct net_mgmt_event_callback callback;
	struct net_if *iface = net_if_get_default();
	struct sockaddr_ll address = {
		.sll_family = AF_PACKET,
		.sll_protocol = htons(ETH_P_ALL),
		.sll_ifindex = net_if_get_by_iface(iface),
	};

	memcpy(mac, net_if_get_link_addr(iface)->addr, 6);
	accept_multicast(iface);
	net_mgmt_init_event_callback(&callback, got_address, NET_EVENT_IPV4_DHCP_BOUND);
	net_mgmt_add_event_callback(&callback);
	net_dhcpv4_start(iface);

	packet_fd = zsock_socket(AF_PACKET, SOCK_RAW, htons(ETH_P_ALL));
	if (packet_fd < 0 ||
	    zsock_bind(packet_fd, (struct sockaddr *)&address, sizeof(address)) < 0) {
		return -errno;
	}
#if defined(CONFIG_PTP_CLOCK)
	uint8_t timestamping = ZSOCK_SOF_TIMESTAMPING_RX_HARDWARE;

	if (zsock_setsockopt(packet_fd, SOL_SOCKET, SO_TIMESTAMPING, &timestamping,
			     sizeof(timestamping)) < 0) {
		return -errno;
	}
#endif
	return packet_fd;
}

bool packet_is_link_up(void)
{
	return net_if_is_up(net_if_get_default());
}

/* A frame, if one is waiting, and when it came by the PTP clock, or zero if unknown. */
int packet_receive(uint8_t *frame, size_t size, int64_t *received)
{
	uint8_t control[CMSG_SPACE(sizeof(struct net_ptp_time))] __aligned(8);
	struct iovec data = {.iov_base = frame, .iov_len = size};
	struct msghdr message = {
		.msg_iov = &data,
		.msg_iovlen = 1,
		.msg_control = control,
		.msg_controllen = sizeof(control),
	};
	int len = zsock_recvmsg(packet_fd, &message, ZSOCK_MSG_DONTWAIT);

	*received = 0;
	if (len < 0) {
		return -errno;
	}
	for (struct cmsghdr *part = CMSG_FIRSTHDR(&message); part != NULL;
	     part = CMSG_NXTHDR(&message, part)) {
		if (part->cmsg_level == SOL_SOCKET && part->cmsg_type == SO_TIMESTAMPING) {
			struct net_ptp_time time;

			memcpy(&time, CMSG_DATA(part), sizeof(time));
			*received = net_ptp_time_to_ns(&time);
		}
	}
	return len;
}

void avb_send(const uint8_t *frame, size_t len)
{
	struct sockaddr_ll address = {
		.sll_family = AF_PACKET,
		.sll_ifindex = net_if_get_by_iface(net_if_get_default()),
	};

	/* these protocols all say things again, so one that does not go is not missed */
	(void)zsock_sendto(packet_fd, frame, len, ZSOCK_MSG_DONTWAIT,
			   (struct sockaddr *)&address, sizeof(address));
}
