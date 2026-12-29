/* SPDX-License-Identifier: MIT */

/* Works out how far what is being played is behind the media clock, from a count of the codec's own
 * clock that is read at the same moment as PTP's. How much is waiting to be played says so too, but
 * only to a sample or worse: it is used once, to tell which sample a count is of. */

#pragma once

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct position {
	/* what the last was, and how far behind it has been seen to be since the first, in samples */
	uint64_t index;
	double fraction;
	uint32_t ticks;
	double behind;
	/* what is to be added to that, once this many have been averaged for it */
	double origin;
	int count;
	bool is_begun;
};

/* The media clock is at sample `index` and a `fraction` when the codec's clock has counted `ticks`, of
 * which there are `ticks_per_sample`, and `waiting` samples were then to be played before what is due.
 * This is to be told more often than the ticks go round. Returns how many samples what is being played
 * is behind. It is as `waiting` has it until that has been averaged for a second, or if either clock
 * has jumped. */
double position_update(struct position *position, uint64_t index, double fraction, uint32_t ticks,
		       double ticks_per_sample, double waiting);

/* It is no longer known which sample is played, as after an interruption. */
void position_restart(struct position *position);

#ifdef __cplusplus
}
#endif
