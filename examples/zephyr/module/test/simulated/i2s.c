/* SPDX-License-Identifier: MIT */

/* Plays blocks of a millisecond, as NXP's driver does: a write never waits, a block is free when it
 * has been played, and if there is no other then it stops until it is told to start. */

#define DT_DRV_COMPAT ferroca_test_i2s

#include "i2s.h"

#include <errno.h>
#include <string.h>
#include <zephyr/drivers/i2s.h>
#include <zephyr/kernel.h>

int32_t played[6 * 48000][2];
size_t played_frames;
size_t starved;

K_MSGQ_DEFINE(queue, sizeof(void *), CONFIG_I2S_TX_BLOCK_COUNT, sizeof(void *));

static struct i2s_config config;
static bool is_running;

static void end_block(struct k_timer *timer);
K_TIMER_DEFINE(timer, end_block, NULL);

static void end_block(struct k_timer *t)
{
	const size_t frames = config.block_size / sizeof(played[0]);
	void *block;

	if (k_msgq_get(&queue, &block, K_NO_WAIT) == 0) {
		if (played_frames + frames <= ARRAY_SIZE(played)) {
			memcpy(played[played_frames], block, config.block_size);
			played_frames += frames;
		}
		k_mem_slab_free(config.mem_slab, block);
	}
	if (k_msgq_num_used_get(&queue) == 0) {
		k_timer_stop(t);
		is_running = false;
		++starved;
	}
}

static int configure(const struct device *dev, enum i2s_dir dir, const struct i2s_config *wanted)
{
	ARG_UNUSED(dev);
	config = *wanted;
	return dir == I2S_DIR_TX && config.timeout == 0 ? 0 : -EINVAL;
}

static int write(const struct device *dev, void *block, size_t size)
{
	ARG_UNUSED(dev);
	if (size != config.block_size || k_msgq_put(&queue, &block, K_NO_WAIT) != 0) {
		return -EIO;
	}
	return 0;
}

static int trigger(const struct device *dev, enum i2s_dir dir, enum i2s_trigger_cmd command)
{
	void *block;

	ARG_UNUSED(dev);
	ARG_UNUSED(dir);
	switch (command) {
	case I2S_TRIGGER_START:
		if (is_running || k_msgq_num_used_get(&queue) == 0) {
			return -EIO;
		}
		is_running = true;
		k_timer_start(&timer, K_MSEC(1), K_MSEC(1));
		return 0;
	case I2S_TRIGGER_DROP:
		k_timer_stop(&timer);
		is_running = false;
		while (k_msgq_get(&queue, &block, K_NO_WAIT) == 0) {
			k_mem_slab_free(config.mem_slab, block);
		}
		return 0;
	default:
		return -EINVAL;
	}
}

static DEVICE_API(i2s, api) = {.configure = configure, .write = write, .trigger = trigger};

DEVICE_DT_INST_DEFINE(0, NULL, NULL, NULL, NULL, POST_KERNEL, CONFIG_I2S_INIT_PRIORITY, &api);
