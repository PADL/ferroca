/* SPDX-License-Identifier: MIT */

/* Where the examples send what they play. player.c sends it to the board's codec, for which see
 * sound.h, or nowhere if there is none. Built for Linux, test/recorder.c writes it to a file. */

#pragma once

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Says what a file is to be called. */
void player_open(const char *name);
/* Plays one frame of 32-bit samples. */
void player_write(const int32_t *samples, size_t channels);
/* For the thread that writes to call about every millisecond, when it has written all there is. */
void player_tick(void);

#ifdef __cplusplus
}
#endif
