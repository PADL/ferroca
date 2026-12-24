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

void player_tick(void)
{
	if (IS_ENABLED(CONFIG_FERROCA_SOUND)) {
		sound_update();
	}
}
