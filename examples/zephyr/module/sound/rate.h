/* SPDX-License-Identifier: MIT */

/* Works out how much faster or slower to play sound, so that as much is always waiting to be
 * played. The player's clock is then the clock of whatever sends the sound. */

#pragma once

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

struct rate {
	/* how much faster it has turned out that the player has to be */
	float learnt_ppb;
	float sum;
	int count;
};

/* Given how much too much is waiting, in seconds, every millisecond: it is tuned for that. True if
 * there is a new rate, as there is every tenth of a second: `ppb` faster than the player would be
 * by itself. */
bool rate_update(struct rate *rate, float excess, float *ppb);

/* After an interruption: what it has learnt still holds. */
void rate_restart(struct rate *rate);

#ifdef __cplusplus
}
#endif
