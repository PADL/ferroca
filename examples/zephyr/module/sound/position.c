/* SPDX-License-Identifier: MIT */

#include "position.h"

#include <math.h>

#define AVERAGED 1000
/* In samples: from one time to the next the clocks do not come this far apart, and what is waiting is
 * never seen to be this far from what it is. */
#define MOST_STEP  0.5
#define MOST_APART 96

double position_update(struct position *position, uint64_t index, double fraction, uint32_t ticks,
		       double ticks_per_sample, double waiting)
{
	const double due = (double)(int64_t)(index - position->index) + fraction - position->fraction;
	const double played = (uint32_t)(ticks - position->ticks) / ticks_per_sample;
	const bool is_next = position->is_begun && fabs(due - played) < MOST_STEP;

	position->index = index;
	position->fraction = fraction;
	position->ticks = ticks;
	if (!is_next) {
		position_restart(position);
		position->is_begun = true;
		return waiting;
	}
	position->behind += due - played;
	if (position->count < AVERAGED) {
		position->origin += (waiting - position->behind) / AVERAGED;
		position->count++;
		return waiting;
	}
	if (fabs(position->behind + position->origin - waiting) > MOST_APART) {
		position_restart(position);
		return waiting;
	}
	return position->behind + position->origin;
}

void position_restart(struct position *position)
{
	position->behind = 0;
	position->origin = 0;
	position->count = 0;
	position->is_begun = false;
}
