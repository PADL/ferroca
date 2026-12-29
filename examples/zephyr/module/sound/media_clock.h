/* SPDX-License-Identifier: MIT */

/* The clock that samples are counted by, in terms of the time that PTP or gPTP keeps. That may be
 * PTP's own, as in AES67, or another that a talker describes with a CRF stream, as Milan has it. */

#pragma once

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct media_clock {
	uint32_t rate;
	/* when the sample `index` was, in nanoseconds: `time` and a fraction */
	uint64_t index;
	uint64_t time;
	double fraction;
	/* nanoseconds from one sample to the next, or zero if this is PTP's own clock */
	double period;
};

/* Counts by PTP's own clock, which had its first sample when its time was zero. */
void media_clock_follow_ptp(struct media_clock *clock, uint32_t rate);

/* Counts by a CRF stream's. Give it every timestamp: the time of a sample, `interval` samples after
 * the last one's. Any that are lost are made up for. False if this one does not follow from the
 * last: the count has begun again from it, and is likely to have jumped. */
bool media_clock_follow_crf(struct media_clock *clock, uint64_t timestamp, uint32_t interval);

/* Which sample it is at a time. If a CRF stream stops, this goes on at the rate that it had. */
uint64_t media_clock_index(const struct media_clock *clock, uint64_t time);

/* The same, and how much of that sample has gone by: from 0 to 1. */
uint64_t media_clock_position(const struct media_clock *clock, uint64_t time, double *fraction);

/* When a sample is, to the nearest nanosecond: the reverse. It may be one that is still to come. */
uint64_t media_clock_time(const struct media_clock *clock, uint64_t index);

/* How long since the last timestamp, in nanoseconds, or zero if this is PTP's own clock. */
uint64_t media_clock_age(const struct media_clock *clock, uint64_t time);

#ifdef __cplusplus
}
#endif
