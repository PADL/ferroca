/* What the device has when it is built for Linux and there is no board. */

#include "system.h"

#include <nsi_host_trampolines.h>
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

/* What is played goes to a file in this folder that is named after the device, such as
 * ferroca-aes67-01.raw, if there is one. */
static int fd = -1;

void player_open(const char *name)
{
	const int for_writing = 1;

	fd = nsi_host_open(name, for_writing);
}

void player_write(const int32_t *samples, size_t count)
{
	if (fd >= 0) {
		(void)nsi_host_write(fd, samples, count * sizeof(*samples));
	}
}
