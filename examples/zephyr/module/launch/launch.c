#include "launch.h"

#include <zephyr/net/ethernet.h>
#include <zephyr/net/net_if.h>

uint32_t launch_lead(void)
{
#if defined(CONFIG_FERROCA_LAUNCH_TIMES)
	if (net_eth_get_hw_capabilities(net_if_get_default()) & ETHERNET_TXTIME) {
		return CONFIG_FERROCA_LAUNCH_LEAD_US * NSEC_PER_USEC;
	}
#endif
	return 0;
}
