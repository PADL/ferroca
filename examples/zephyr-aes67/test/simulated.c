/* What the device has when it is built for Linux and there is no board. */

#include <stdint.h>
#include <zephyr/init.h>

/* Zephyr's simulator only waits for the real time every 10 ms, by default, and does all that is
 * due until then at once. In microseconds. */
#define WAITS_EVERY 250

void hwtimer_set_rt_period(uint64_t period);

static int keep_time(void)
{
	hwtimer_set_rt_period(WAITS_EVERY);
	return 0;
}

SYS_INIT(keep_time, PRE_KERNEL_1, 0);
