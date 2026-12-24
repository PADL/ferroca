/* What Zephyr's PTP stack is doing, and its clock. */

#include <string.h>
#include <zephyr/drivers/ptp_clock.h>
#include <zephyr/kernel.h>
#include <zephyr/net/dhcpv4.h>
#include <zephyr/net/ethernet.h>
#include <zephyr/net/net_if.h>
#include <zephyr/net/net_mgmt.h>

#include "system.h"

#include "ptp/clock.h"
#include "ptp/port.h"

/* as `Status` in lib.rs */
struct ptp_status {
	uint8_t grandmaster[8];
	uint8_t domain;
	/* whether it is following a grandmaster */
	bool is_following;
	/* whether how far the clock is from this grandmaster's has been measured */
	bool is_measured;
	/* and how far, in nanoseconds */
	int64_t offset;
};

/* The stack's own thread changes these, and this may read them as it does. It is asked again,
 * several times a second. */
void ptp_get_status(struct ptp_status *status)
{
	/* The stack leaves its last measurement there when it changes grandmaster or sets the
	 * clock, so what was there then is not one. */
	static uint8_t grandmaster[8];
	static int64_t stale;
	sys_slist_t *ports = ptp_clock_ports_list();
	sys_snode_t *first = sys_slist_peek_head(ports);
	const struct ptp_parent_ds *parent = ptp_clock_parent_ds();

	memset(status, 0, sizeof(*status));
	memcpy(status->grandmaster, &parent->gm_id, sizeof(status->grandmaster));
	status->domain = ptp_clock_default_ds()->domain;
	status->offset = ptp_clock_current_ds()->offset_from_tt >> 16;
	if (first != NULL) {
		struct ptp_port *port = CONTAINER_OF(first, struct ptp_port, node);

		status->is_following = ptp_port_state(port) == PTP_PS_TIME_RECEIVER;
	}
	/* it forgets the delay when it sets the clock */
	if (!status->is_following || ptp_clock_current_ds()->mean_delay == 0 ||
	    memcmp(grandmaster, status->grandmaster, sizeof(grandmaster)) != 0) {
		memcpy(grandmaster, status->grandmaster, sizeof(grandmaster));
		stale = status->offset;
	}
	status->is_measured = status->offset != stale;
}

uint64_t ptp_now(void)
{
	const struct device *clock = net_eth_get_ptp_clock(net_if_get_default());
	struct net_ptp_time time = {0};

	if (clock == NULL || ptp_clock_get(clock, &time) < 0) {
		return 0;
	}
	return net_ptp_time_to_ns(&time);
}

static void got_address(struct net_mgmt_event_callback *callback, uint64_t event,
			struct net_if *iface)
{
	char text[NET_IPV4_ADDR_LEN];
	struct in_addr *address = &iface->config.dhcpv4.requested_ip;

	printk("address %s\n", net_addr_ntop(AF_INET, address, text, sizeof(text)));
}

void address_start(void)
{
	static struct net_mgmt_event_callback callback;

	net_mgmt_init_event_callback(&callback, got_address, NET_EVENT_IPV4_DHCP_BOUND);
	net_mgmt_add_event_callback(&callback);
	net_dhcpv4_start(net_if_get_default());
}
