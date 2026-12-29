/* SPDX-License-Identifier: MIT */

/* Tests of rate.c, position.c and media_clock.c, on the machine that this is built on:
 *
 *     cc -Wall -Wextra -g -fsanitize=address,undefined -I../sound clocks.c ../sound/rate.c \
 *         ../sound/position.c ../sound/media_clock.c -lm -o /tmp/clocks && /tmp/clocks
 */

#include <math.h>
#include <stdio.h>
#include <stdlib.h>

#include "media_clock.h"
#include "position.h"
#include "rate.h"

#define RATE 48000
#define EPOCH 1700000000123456789ULL
/* Milan's, 500 times a second */
#define INTERVAL 96

static int failures;

static void check(bool is_right, const char *what, double value)
{
	printf("%s %s (%.3f)\n", is_right ? "ok  " : "FAIL", what, value);
	failures += !is_right;
}

static double jitter(double most)
{
	return most * (2.0 * rand() / RAND_MAX - 1);
}

/* When a talker's clock of `rate`, `ppm` fast, has sample `index`. */
static uint64_t talker(uint32_t rate, double ppm, uint64_t index)
{
	return EPOCH + (uint64_t)(index * (1e9 / rate) / (1 + ppm * 1e-6));
}

static void follows_ptp(void)
{
	struct media_clock clock;

	media_clock_follow_ptp(&clock, RATE);
	check(media_clock_index(&clock, 1000000000) == RATE, "PTP: a second is 48000 samples", 0);
	check(media_clock_index(&clock, 1700000000ULL * 1000000000 + 20834) == 1700000000ULL * RATE + 1,
	      "PTP: a sample begins on time", 0);
	check(media_clock_index(&clock, 20833) == 0, "PTP: and not before", 0);
	check(media_clock_age(&clock, EPOCH) == 0, "PTP: is always there", 0);
	int wrong = 0;

	for (uint64_t index = EPOCH / 1000000 * 48; index % 100000 != 0; index++) {
		const uint64_t time = media_clock_time(&clock, index);

		wrong += media_clock_index(&clock, time) != index || media_clock_index(&clock, time - 1) == index;
	}
	check(wrong == 0, "PTP: knows when a sample begins", wrong);
}

/* The talker's timestamps are 100 ns out, one in ten is lost and one in a hundred comes twice. */
static void follows_crf(uint32_t rate, double ppm)
{
	/* the times are as often whatever the rate */
	const uint32_t interval = INTERVAL * (rate / RATE);
	struct media_clock clock;
	double worst = 0;
	int jumps = 0;
	uint64_t first = 0, begun = 0;

	media_clock_follow_ptp(&clock, rate);
	for (uint64_t index = 0; index < 60 * rate; index += interval) {
		if (index != 0 && rand() % 10 == 0) {
			continue;
		}
		const uint64_t timestamp = talker(rate, ppm, index) + (int64_t)jitter(100);

		jumps += !media_clock_follow_crf(&clock, timestamp, interval);
		if (rand() % 100 == 0) {
			jumps += !media_clock_follow_crf(&clock, timestamp, interval);
		}
		if (index == 0) {
			first = clock.index;
			begun = index;
		}
		/* the middle of a sample some way on, so that only a whole sample's error shows */
		const uint64_t ahead = index + 480;
		const uint64_t middle = (talker(rate, ppm, ahead) + talker(rate, ppm, ahead + 1)) / 2;

		if (index > 5 * rate) {
			const double out = (double)(int64_t)(media_clock_index(&clock, middle) - first -
							     (ahead - begun));
			worst = fmax(worst, fabs(out));
		}
	}
	check(jumps == 1, "CRF: begins once", jumps);
	check(worst == 0, "CRF: every sample is where the talker has it", worst);
	const double learnt = (1e9 / rate / clock.period - 1) * 1e6;

	check(fabs(learnt - ppm) < 0.5, "CRF: learns the talker's rate, in ppm", learnt);

	const int64_t early = media_clock_time(&clock, first + 61 * rate) - talker(rate, ppm, 61 * rate);

	check(llabs(early) < 1000, "CRF: knows when one will be, within ns", early);

	/* it stops for 5 s: this goes on, less than half a sample out */
	const uint64_t later = 65 * rate;
	const uint64_t at = media_clock_index(&clock, talker(rate, ppm, later) + 500000000 / rate) - first;

	check(llabs((long long)(at - later)) <= 1, "CRF: goes on when the stream stops",
	      (double)(int64_t)(at - later));
	check(media_clock_age(&clock, talker(rate, ppm, later)) > 4900000000ULL, "CRF: knows that it has", 0);
	check(!media_clock_follow_crf(&clock, talker(rate, ppm, later) + 7000, interval),
	      "CRF: says when it may have jumped", 0);
}

/* Sound that comes by one clock, `sender` ppm fast, and is played by another. `most_late` is how
 * late the thread that sends it is, in seconds. */
static void keeps_level(double sender, double player, double most_late, bool is_crf)
{
	struct media_clock clock;
	struct rate rate = {0};
	const double tick = 0.001, target = 192;
	double played = 0, now = 0, ppb_now = 0, lowest = target, highest = target, settled = 0;
	uint64_t written = 0, start = 0, crf_index = 0;
	int interruptions = 0;

	media_clock_follow_ptp(&clock, RATE);
	for (long i = 0; i < 600000; i++) {
		const double last = now;

		now = i * tick + most_late * rand() / RAND_MAX;
		played += (now - last) * RATE * (1 + player * 1e-6) * (1 + ppb_now * 1e-9);

		const uint64_t time = EPOCH + (uint64_t)(now * 1e9);

		while (is_crf && talker(RATE, sender, crf_index) <= time) {
			media_clock_follow_crf(&clock, talker(RATE, sender, crf_index) + (int64_t)jitter(100),
					       INTERVAL);
			crf_index += INTERVAL;
		}
		const uint64_t index = media_clock_index(&clock, time);

		if (i == 0) {
			start = index;
			continue;
		}
		/* some microseconds go by before it is seen how much is waiting */
		const double seen = target + (index - start) - played - 2.0 * rand() / RAND_MAX;
		float ppb;

		if (rate_update(&rate, (float)((floor(seen) - target) / RATE), &ppb)) {
			ppb_now = ppb;
		}
		/* before this tick's came, less what a block that is not whole yet holds back */
		const double least = target + written - played - 47;

		written = index - start;
		interruptions += least <= 0 || seen > 384;
		lowest = fmin(lowest, least);
		highest = fmax(highest, seen);
		if (i > 300000) {
			settled = fmax(settled, fabs(ppb_now * 1e-3 - (sender - player)));
		}
	}
	printf("     sender %+.0f ppm, player %+.0f ppm, late %.1f ms, %s: %.0f to %.0f frames wait\n",
	       sender, player, most_late * 1e3, is_crf ? "CRF" : "PTP", lowest, highest);
	check(interruptions == 0, "level: never too little or too much", interruptions);
	check(settled < 5, "level: settles on the sender's rate, within ppm", settled);
}

/* The same, with a count of the player's clock that is read within `apart` seconds of PTP's. Tells how
 * far what is played strays from the media clock, in ns, and what the player's rate does, in ppb. */
static void keeps_time(double sender, double player, bool is_counted, double most, double most_ppb)
{
	const double tick = 0.001, target = 192, per_sample = 2048, apart = 200e-9, most_late = 0.0008;
	struct media_clock clock;
	struct position position = {0};
	struct rate rate = {0};
	double played = 0, now = 0, ppb_now = 0, low = 1e9, high = -1e9, slowest = 1e9, fastest = -1e9;
	uint64_t start = 0, crf_index = 0;

	media_clock_follow_ptp(&clock, RATE);
	for (long i = 0; i < 300000; i++) {
		const double last = now;

		now = i * tick + most_late * rand() / RAND_MAX;
		played += (now - last) * RATE * (1 + player * 1e-6) * (1 + ppb_now * 1e-9);
		const uint64_t time = EPOCH + (uint64_t)(now * 1e9);

		while (talker(RATE, sender, crf_index) <= time) {
			media_clock_follow_crf(&clock, talker(RATE, sender, crf_index) + (int64_t)jitter(100),
					       INTERVAL);
			crf_index += INTERVAL;
		}
		double fraction;
		const uint64_t index = media_clock_position(&clock, time, &fraction);

		if (i == 0) {
			start = index;
			continue;
		}
		const double truth = target + (now * RATE * (1 + sender * 1e-6)) - played;
		const double seen = floor(target + (index - start) - played - 2.0 * rand() / RAND_MAX);
		const uint32_t ticks = (uint32_t)(uint64_t)((played + jitter(apart) * RATE + 1) * per_sample);
		const double behind =
			is_counted ? position_update(&position, index, fraction, ticks, per_sample, seen) : seen;
		float ppb;

		if (rate_update(&rate, (float)((behind - target) / RATE), &ppb)) {
			ppb_now = ppb;
		}
		if (i > 200000) {
			low = fmin(low, truth);
			high = fmax(high, truth);
			slowest = fmin(slowest, ppb_now);
			fastest = fmax(fastest, ppb_now);
		}
	}
	const double strays = (high - low) / RATE * 1e9;

	printf("     sender %+.0f ppm, player %+.0f ppm, by %s: strays %.0f ns, %.0f ppb\n", sender, player,
	       is_counted ? "the count" : "what waits", strays, fastest - slowest);
	check(strays < most, "time: what is played keeps to the media clock, within ns", strays);
	check(fastest - slowest < most_ppb, "time: the player's rate is steady, within ppb", fastest - slowest);
}

/* Which sample is played is found again if a clock jumps, or something was not played. */
static void finds_position(void)
{
	struct position position = {0};
	double behind = 0;
	uint32_t ticks = 0xffff0000; /* it goes round */

	for (int i = 0; i < 1500; i++, ticks += 48 * 2048) {
		behind = position_update(&position, i * 48, 0.25, ticks, 2048, i % 2 ? 191 : 193);
	}
	check(fabs(behind - 192) < 0.01, "position: averages what waits", behind);
	behind = position_update(&position, 1500 * 48, 0.5, ticks, 2048, 191);
	check(fabs(behind - 192.25) < 0.01, "position: then goes by the clocks", behind);
	ticks += 48 * 2048;
	behind = position_update(&position, 1501 * 48 + 1000, 0.75, ticks, 2048, 190);
	check(behind == 190 && position.count == 0, "position: begins again if a clock jumps", behind);
	for (int i = 1502; i < 3000; i++) {
		ticks += 48 * 2048;
		behind = position_update(&position, i * 48 + 1000, 0.75, ticks, 2048, 192);
	}
	check(fabs(behind - 192) < 0.01, "position: and finds it", behind);
	ticks += 48 * 2048;
	behind = position_update(&position, 3000 * 48 + 1000, 0.75, ticks, 2048, 60);
	check(behind == 60 && !position.is_begun, "position: or if far less waits", behind);
}

int main(void)
{
	follows_ptp();
	for (uint32_t rate = RATE; rate <= 2 * RATE; rate += RATE) {
		printf("     %u samples a second\n", rate);
		follows_crf(rate, 0);
		follows_crf(rate, 87);
		follows_crf(rate, -100);
		/* as far apart as two clocks may be that are each 100 out */
		follows_crf(rate, 200);
		follows_crf(rate, -200);
	}
	keeps_level(0, 0, 0, false);
	keeps_level(0, 50, 0.0002, false);
	keeps_level(0, -100, 0.0008, false);
	keeps_level(100, -100, 0.0002, true);
	keeps_level(-60, 40, 0.0008, true);
	finds_position();
	keeps_time(100, -100, false, 1e9, 1e9);
	keeps_time(100, -100, true, 1000, 1000);
	keeps_time(0, 32, true, 1000, 1000);
	printf("%d failed\n", failures);
	return failures != 0;
}
