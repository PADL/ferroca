/* SPDX-License-Identifier: MIT */

#include "rate.h"

/* As a loop this is critically damped, with both poles at 0.2 rad/s and 74 degrees of phase margin.
 * It settles in half a minute, for which there is enough waiting, and hardly hears the jitter of
 * when sound is sent: twice the speed would let twice as much through. A frame too many is 1/48000
 * s. */
#define UPDATES_EVERY  100
#define UPDATE_SECONDS 0.1f
#define SPEED          0.2f
#define PER_FRAME      (2 * SPEED / 48000 * 1e9f)
#define PER_FRAME_LEARNT (SPEED * SPEED / 48000 * 1e9f * UPDATE_SECONDS)
/* two crystals are never this far apart */
#define MOST_PPB       300000.0f

static float limit(float ppb)
{
	return ppb > MOST_PPB ? MOST_PPB : ppb < -MOST_PPB ? -MOST_PPB : ppb;
}

bool rate_update(struct rate *rate, float excess, float *ppb)
{
	rate->sum += excess;
	if (++rate->count < UPDATES_EVERY) {
		return false;
	}
	const float mean = rate->sum / UPDATES_EVERY;

	rate_restart(rate);
	rate->learnt_ppb = limit(rate->learnt_ppb + mean * PER_FRAME_LEARNT);
	*ppb = limit(rate->learnt_ppb + mean * PER_FRAME);
	return true;
}

void rate_restart(struct rate *rate)
{
	rate->sum = 0;
	rate->count = 0;
}
