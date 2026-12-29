#include "audio.h"

#include <launch.h>
#include <player.h>
#include <zephyr/kernel.h>
#include <zephyr/net/ethernet.h>
#include <zephyr/sys/atomic.h>
#include <zephyr/sys/byteorder.h>

#include "avb.h"
#include "packet.h"

/* above every other thread but the network's own */
#define PRIORITY K_PRIO_COOP(CONFIG_NUM_COOP_PRIORITIES - 1)
#define PERIOD   K_USEC(CONFIG_FERROCA_AUDIO_PERIOD_US)
/* class A's, in a VLAN tag */
#define STREAM_PRIORITY 3
/* how often the clocks are read at the most, for the two to be this close: 2 us of a MaaXBoard RT's */
#define MOST_READS 4
#define MOST_TICKS 200

#if defined(CONFIG_PTP_CLOCK)

/* for streams.h, and `outputs` */
static K_MUTEX_DEFINE(lock);
static struct avb_stream outputs[STREAM_KINDS];
static atomic_t is_certain;
static bool is_started;

static K_THREAD_STACK_DEFINE(stack, CONFIG_FERROCA_AUDIO_STACK_SIZE);
static struct k_thread thread;

/* The time, and what the player's clock had counted by then. Some interrupts cannot be kept from coming
 * between the two, so it is seen how long they took. */
static uint64_t read_clocks(uint32_t *ticks)
{
	uint32_t least = UINT32_MAX;
	uint64_t time = 0;

	for (int i = 0; i < MOST_READS && least > MOST_TICKS; i++) {
		const unsigned int key = irq_lock();
		const uint32_t before = player_ticks();
		const uint64_t now = clock_now();
		const uint32_t took = player_ticks() - before;

		irq_unlock(key);
		if (took < least) {
			least = took;
			time = now;
			*ticks = before + took / 2;
		}
	}
	return time;
}

static void run(void *a, void *b, void *c)
{
	static struct k_timer timer;
	int64_t last = 0;

	k_timer_init(&timer, NULL, NULL);
	k_timer_start(&timer, PERIOD, PERIOD);
	while (true) {
		const int64_t uptime = k_uptime_get();

		k_mutex_lock(&lock, K_FOREVER);
		struct sound_time now;
		const bool is_due = uptime != last;
		const uint64_t time = is_due ? read_clocks(&now.ticks) : clock_now();

		streams_tick(time, uptime, atomic_get(&is_certain));
		if (is_due) {
			now.index = streams_position(time, &now.fraction, &now.next);
		}
		k_mutex_unlock(&lock);
		if (is_due) {
			last = uptime;
			player_tick(&now);
		}
		k_timer_status_sync(&timer);
	}
}

void audio_start(const char *recording)
{
	player_open(recording);
	/* a board may have headphones, and a test looks at which samples they are */
	k_mutex_lock(&lock, K_FOREVER);
	streams_start(AVB_PRESENTATION_OFFSET, launch_lead(), player_lead(), !IS_ENABLED(CONFIG_NATIVE_LIBC));
	is_started = true;
	k_mutex_unlock(&lock);
	if (audio_set_rate(avb_get_rate()) != 0) {
		printk("the sound cannot have the rate that was kept\n");
	}
	k_thread_create(&thread, stack, K_THREAD_STACK_SIZEOF(stack), run, NULL, NULL, NULL,
			PRIORITY, K_FP_REGS, K_NO_WAIT);
	k_thread_name_set(&thread, "audio");
}

int audio_set_rate(uint32_t rate)
{
	int error = 0;

	k_mutex_lock(&lock, K_FOREVER);
	if (is_started) { /* or audio_start() does it */
		error = player_set_rate(rate);
		if (error == 0) {
			streams_set_rate(rate);
		}
	}
	k_mutex_unlock(&lock);
	return error;
}

void audio_follow(void)
{
	uint16_t sources[STREAM_CHANNELS];

	avb_get_sources(sources);
	atomic_set(&is_certain, avb_get_time().is_synchronized);
	k_mutex_lock(&lock, K_FOREVER);
	streams_use_clock((enum stream_clock)avb_get_clock_source());
	streams_set_sources(sources);
	k_mutex_unlock(&lock);
	for (uint16_t i = 0; i < STREAM_KINDS; i++) {
		const struct avb_input input = avb_get_input(i);
		const struct avb_stream output = avb_get_output(i);
		const bool is_coming = input.started && input.progress == AVB_RESERVED;
		const bool is_wanted = avb_is_output_wanted(i);
		/* asked for before the audio thread is kept waiting */
		const uint32_t input_rate = avb_get_stream_rate(false, i);
		const uint32_t output_rate = avb_get_stream_rate(true, i);
		const uint16_t channels = avb_get_stream_channels(false, i);

		k_mutex_lock(&lock, K_FOREVER);
		outputs[i] = output;
		streams_listen(i, is_coming ? input.stream.id : 0, input_rate, channels);
		streams_talk(i, is_wanted ? output.id : 0, output_rate, output.offset);
		k_mutex_unlock(&lock);
	}
}

void audio_receive(const uint8_t *avtp, size_t len, size_t whole)
{
	k_mutex_lock(&lock, K_FOREVER);
	if (is_started) {
		streams_receive(avtp, len, whole, clock_now());
	}
	k_mutex_unlock(&lock);
}

/* On the audio thread, which has the lock. */
void streams_send(enum stream_kind kind, const uint8_t *avtp, size_t len, uint64_t launch)
{
	uint8_t tagged[4 + STREAM_MOST_SIZE];

	sys_put_be16(STREAM_PRIORITY << 13 | outputs[kind].vlan, tagged);
	sys_put_be16(NET_ETH_PTYPE_TSN, tagged + 2);
	memcpy(tagged + 4, avtp, len);
	packet_send(outputs[kind].mac, NET_ETH_PTYPE_VLAN, tagged, 4 + len, launch);
}

struct stream_state audio_get_input(uint16_t input)
{
	k_mutex_lock(&lock, K_FOREVER);
	const struct stream_state state = streams_get_input(input);

	k_mutex_unlock(&lock);
	return state;
}

struct stream_state audio_get_output(uint16_t output)
{
	k_mutex_lock(&lock, K_FOREVER);
	const struct stream_state state = streams_get_output(output);

	k_mutex_unlock(&lock);
	return state;
}

#else

void audio_start(const char *recording)
{
}

int audio_set_rate(uint32_t rate)
{
	return 0;
}

void audio_follow(void)
{
}

void audio_receive(const uint8_t *avtp, size_t len, size_t whole)
{
}

struct stream_state audio_get_input(uint16_t input)
{
	return (struct stream_state){0};
}

struct stream_state audio_get_output(uint16_t output)
{
	return (struct stream_state){0};
}

#endif
