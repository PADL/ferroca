/* A PTP clock for Zephyr on Linux. It starts at zero and runs fast, as if by a poor crystal,
 * and can be set. Every second it says how far it is from the test's grandmaster, and so
 * whether gPTP has it right. */

#define DT_DRV_COMPAT ferroca_test_clock

#include <string.h>
#include <zephyr/device.h>
#include <zephyr/drivers/ptp_clock.h>
#include <zephyr/kernel.h>

#define FAST_BY 100e-6
/* the grandmaster's clock is this far ahead of the host's monotonic one, as in gptp.py */
#define AHEAD_BY (1700000000 * (int64_t)NSEC_PER_SEC)
/* The Ethernet driver looks for frames every millisecond, and reads the clock then. Hardware
 * would know to nanoseconds when one came. What has to be timed is only sent at multiples of
 * this, so rounding down to one says when that was. */
#define SENT_EVERY (50 * NSEC_PER_MSEC)

int ptp_clock_native_gettime(uint64_t *second, uint32_t *nanosecond);

/* what the clock said when the host's said `since`, and its rate from then */
static int64_t since, base;
static double rate = 1.0;

static int64_t host_now(void)
{
	uint64_t second = 0;
	uint32_t nanosecond = 0;

	(void)ptp_clock_native_gettime(&second, &nanosecond);
	return (int64_t)second * NSEC_PER_SEC + nanosecond;
}

static int64_t at(int64_t host)
{
	int64_t passed = host - since;

	return base + passed + (int64_t)(passed * (rate * (1.0 + FAST_BY) - 1.0));
}

static bool is_receiving(void)
{
	const char *name = k_thread_name_get(k_current_get());

	return name != NULL && strstr(name, "_rx") != NULL;
}

static int test_clock_get(const struct device *clock, struct net_ptp_time *time)
{
	int64_t host = host_now();

	if (is_receiving()) {
		host -= host % SENT_EVERY;
	}
	*time = ns_to_net_ptp_time(at(host));
	return 0;
}

static int test_clock_set(const struct device *clock, struct net_ptp_time *time)
{
	since = host_now();
	base = net_ptp_time_to_ns(time);
	return 0;
}

static int test_clock_adjust(const struct device *clock, int by)
{
	base += by;
	return 0;
}

static int test_clock_rate_adjust(const struct device *clock, double ratio)
{
	int64_t host = host_now();

	base = at(host);
	since = host;
	rate = ratio;
	return 0;
}

static void compare(struct k_timer *timer)
{
	int64_t host = host_now();

	printk("clock: %lld us out, rate %d ppb\n", (at(host) - host - AHEAD_BY) / 1000,
	       (int)((rate - 1.0) * 1e9));
}

static K_TIMER_DEFINE(comparison, compare, NULL);

static int test_clock_init(const struct device *clock)
{
	since = host_now();
	k_timer_start(&comparison, K_SECONDS(1), K_SECONDS(1));
	return 0;
}

static DEVICE_API(ptp_clock, api) = {
	.get = test_clock_get,
	.set = test_clock_set,
	.adjust = test_clock_adjust,
	.rate_adjust = test_clock_rate_adjust,
};

DEVICE_DT_INST_DEFINE(0, test_clock_init, NULL, NULL, NULL, POST_KERNEL,
		      CONFIG_PTP_CLOCK_INIT_PRIORITY, &api);

/* Rust's core library, as built for Linux, mentions this for unwinding, which nothing does. */
void rust_eh_personality(void)
{
}
