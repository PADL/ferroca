/* SPDX-License-Identifier: MIT */

/* What is played goes to a file in this folder that is named after the device, such as
 * ferroca-aes67-01.raw, if there is one. */

#include <player.h>

#include <nsi_host_trampolines.h>

static int fd = -1;

void player_open(const char *name)
{
	const int for_writing = 1;

	fd = nsi_host_open(name, for_writing);
}

void player_write(const int32_t *samples, size_t channels)
{
	if (fd >= 0) {
		(void)nsi_host_write(fd, samples, channels * sizeof(*samples));
	}
}

/* A file has only samples in it, whatever their rate. */
int player_set_rate(uint32_t rate)
{
	(void)rate;
	return 0;
}

uint32_t player_lead(void)
{
	return 0;
}

uint32_t player_ticks(void)
{
	return 0;
}

void player_tick(const struct sound_time *now)
{
	(void)now;
}
