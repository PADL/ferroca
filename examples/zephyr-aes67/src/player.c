/* Plays what the AES67 stream carries through the board's codec: see
 * ../zephyr/module/sound/sound.h. */

#include "system.h"

#include <sound.h>

void player_write(const int32_t *samples, size_t channels)
{
	sound_write(samples, channels);
}

void player_tick(void)
{
	sound_update();
}
