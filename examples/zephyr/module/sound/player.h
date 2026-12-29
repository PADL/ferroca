/* SPDX-License-Identifier: MIT */

/* Where the examples send what they play. player.c sends it to the board's codec, for which see
 * sound.h, or nowhere if there is none. Built for Linux, test/recorder.c writes it to a file. */

#pragma once

#include <stddef.h>
#include <stdint.h>

#include "sound.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Says what a file is to be called. */
void player_open(const char *name);
/* Plays one frame of 32-bit samples. */
void player_write(const int32_t *samples, size_t channels);
/* Has what is written from now on be of this many frames in a second, which is 48000 before this is
 * called. Nothing is to be written meanwhile. Returns zero, or a negated errno, and then it is as
 * it was. */
int player_set_rate(uint32_t rate);
/* These are sound_lead(), or zero if there is no sound, sound_ticks() and sound_update(). */
uint32_t player_lead(void);
uint32_t player_ticks(void);
void player_tick(const struct sound_time *now);

#ifdef __cplusplus
}
#endif
