/* SPDX-License-Identifier: MIT */

#include "media_clock.h"

#include <math.h>

#define SECOND 1000000000ULL

/* How much of what is unexpected about a timestamp is believed: of when it is, and of how fast the
 * clock is, which are such that this is critically damped. At Milan's 500 a second it follows what
 * is slower than 2 Hz, of which rate.c lets the codec hear what is slower than 0.1 Hz. */
#define TIME_GAIN 0.02
#define RATE_GAIN (TIME_GAIN * TIME_GAIN / 4)
/* In nanoseconds. After more than the first, which sample a timestamp is for would be a guess. The
 * second is how far one may be from where it was expected. While the rate of a clock is learnt that
 * comes to 74 ns for every part in a million, and a clock and PTP's may be 200 of those apart. */
#define MOST_LOST  200e6
#define MOST_ERROR 20000

static uint64_t ptp_index(uint32_t rate, uint64_t time)
{
	return time / SECOND * rate + time % SECOND * rate / SECOND;
}

void media_clock_follow_ptp(struct media_clock *clock, uint32_t rate)
{
	*clock = (struct media_clock){.rate = rate};
}

static bool begin(struct media_clock *clock, uint64_t timestamp)
{
	clock->index = ptp_index(clock->rate, timestamp);
	clock->time = timestamp;
	clock->fraction = 0;
	clock->period = (double)SECOND / clock->rate;
	return false;
}

bool media_clock_follow_crf(struct media_clock *clock, uint64_t timestamp, uint32_t interval)
{
	const double since = (double)(int64_t)(timestamp - clock->time) - clock->fraction;
	const double expected = clock->period * interval;
	const double count = clock->period == 0 ? 0 : round(since / expected);

	if (clock->period != 0 && count == 0 && fabs(since) < MOST_ERROR) {
		return true; /* the last one again */
	}
	if (count < 1 || count * expected > MOST_LOST) {
		return begin(clock, timestamp);
	}
	const double error = since - count * expected;

	if (fabs(error) > MOST_ERROR) {
		return begin(clock, timestamp);
	}
	/* so that `fraction` stays small, whole nanoseconds go to `time` */
	const double on = clock->fraction + count * expected + error * TIME_GAIN;

	clock->index += (uint64_t)count * interval;
	clock->time += (uint64_t)on;
	clock->fraction = on - (uint64_t)on;
	clock->period += error * RATE_GAIN / (count * interval);
	return true;
}

uint64_t media_clock_position(const struct media_clock *clock, uint64_t time, double *fraction)
{
	if (clock->period == 0) {
		*fraction = (double)(time % SECOND * clock->rate % SECOND) / SECOND;
		return ptp_index(clock->rate, time);
	}
	const double since = (double)(int64_t)(time - clock->time) - clock->fraction;
	const double samples = since / clock->period;

	*fraction = samples - floor(samples);
	return clock->index + (int64_t)floor(samples);
}

uint64_t media_clock_index(const struct media_clock *clock, uint64_t time)
{
	double fraction;

	return media_clock_position(clock, time, &fraction);
}

uint64_t media_clock_time(const struct media_clock *clock, uint64_t index)
{
	if (clock->period == 0) {
		/* rounded up, so that it is that sample by then */
		return index / clock->rate * SECOND +
		       (index % clock->rate * SECOND + clock->rate - 1) / clock->rate;
	}
	const double since = (double)(int64_t)(index - clock->index) * clock->period;

	return clock->time + (int64_t)round(since + clock->fraction);
}

uint64_t media_clock_age(const struct media_clock *clock, uint64_t time)
{
	return clock->period == 0 || time < clock->time ? 0 : time - clock->time;
}
