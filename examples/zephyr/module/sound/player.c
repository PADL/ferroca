/* SPDX-License-Identifier: MIT */

#include "player.h"

#include <zephyr/kernel.h>

#include "sound.h"

void player_open(const char *name)
{
	ARG_UNUSED(name);
}

void player_write(const int32_t *samples, size_t channels)
{
	if (IS_ENABLED(CONFIG_FERROCA_SOUND)) {
		sound_write(samples, channels);
	}
}

int player_set_rate(uint32_t rate)
{
	return IS_ENABLED(CONFIG_FERROCA_SOUND) ? sound_set_rate(rate) : 0;
}

uint32_t player_lead(void)
{
	return IS_ENABLED(CONFIG_FERROCA_SOUND) ? sound_lead() : 0;
}

uint32_t player_ticks(void)
{
	return IS_ENABLED(CONFIG_FERROCA_SOUND) ? sound_ticks() : 0;
}

void player_tick(const struct sound_time *now)
{
	if (IS_ENABLED(CONFIG_FERROCA_SOUND)) {
		sound_update(now);
	}
}
