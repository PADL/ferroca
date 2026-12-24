/* SPDX-License-Identifier: MIT */

#include "sound.h"

#include <zephyr/audio/codec.h>
#include <zephyr/drivers/clock_control.h>
#include <zephyr/drivers/dma.h>
#include <zephyr/drivers/i2s.h>
#include <zephyr/kernel.h>
#include <zephyr/logging/log.h>

#include "rate.h"

LOG_MODULE_REGISTER(sound, CONFIG_AUDIO_CODEC_LOG_LEVEL);

#define I2S_NODE  DT_ALIAS(i2s_codec_tx)
#define RATE      48000
#define CHANNELS  2
/* a millisecond, by which DMA is told of it */
#define FRAMES    48
/* How many of those are to be waiting, which is for a thread that is most of a millisecond late
 * while the rate is still being learnt, and room for as many again, one that is being filled and
 * one that has just been played. */
#define WAITING   4
#define BLOCKS    (2 * WAITING + 2)
#define BLOCK_SIZE (FRAMES * CHANNELS * sizeof(int32_t))

BUILD_ASSERT(CONFIG_I2S_TX_BLOCK_COUNT >= BLOCKS);

/* DMA goes past the cache */
K_MEM_SLAB_DEFINE_IN_SECT_STATIC(slab, __nocache, BLOCK_SIZE, BLOCKS, 32);

static const struct device *const i2s = DEVICE_DT_GET(I2S_NODE);
static const struct device *const codec = DEVICE_DT_GET(DT_NODELABEL(audio_codec));
static struct rate rate;
static struct sound_status status;
static atomic_t peaks[CHANNELS];
/* what is being filled, if anything, and with how many frames so far */
static int32_t *block;
static size_t filled;
static bool is_open;
static bool is_playing;

#if defined(CONFIG_SOC_SERIES_IMXRT11XX)
#include <fsl_anatop_ai.h>

#define PLL(part) DT_PHA_BY_NAME(I2S_NODE, pll_clocks, part, value)

BUILD_ASSERT(PLL(den) >= 1000000, "the audio PLL's steps are too coarse: see maaxboard_rt's sai2");

/* The PLL makes 24 MHz * (lp + num / den). Its numerator can be changed while it runs. */
static void steer(float ppb)
{
	const double by = (double)ppb * 1e-9 * ((double)PLL(lp) * PLL(den) + PLL(num));

	ANATOP_AI_Write(kAI_Itf_Audio, kAI_PLLAUDIO_CTRL2, (uint32_t)(PLL(num) + by));
	status.ppb = (int32_t)ppb;
}
#else
static void steer(float ppb)
{
	ARG_UNUSED(ppb);
}
#endif

static uint32_t mclk_rate(void)
{
	uint32_t hz = 256 * RATE;

#if DT_NODE_HAS_PROP(I2S_NODE, clocks)
	(void)clock_control_get_rate(
		DEVICE_DT_GET(DT_CLOCKS_CTLR(I2S_NODE)),
		(clock_control_subsys_t)(uintptr_t)DT_CLOCKS_CELL(I2S_NODE, name), &hz);
#endif
	return hz;
}

int sound_open(void)
{
	struct i2s_config stream = {
		.word_size = 32,
		.channels = CHANNELS,
		.format = I2S_FMT_DATA_FORMAT_I2S,
		.options = I2S_OPT_BIT_CLK_CONTROLLER | I2S_OPT_FRAME_CLK_CONTROLLER,
		.frame_clk_freq = RATE,
		.mem_slab = &slab,
		.block_size = BLOCK_SIZE,
		.timeout = 0,
	};
	struct audio_codec_cfg settings = {
		.mclk_freq = mclk_rate(),
		.dai_type = AUDIO_DAI_TYPE_I2S,
		.dai_route = AUDIO_ROUTE_PLAYBACK,
		.dai_cfg.i2s = stream,
	};
	int error;

	if (!device_is_ready(i2s) || !device_is_ready(codec)) {
		return -ENODEV;
	}
	settings.dai_cfg.i2s.options = I2S_OPT_BIT_CLK_TARGET | I2S_OPT_FRAME_CLK_TARGET;
	error = i2s_configure(i2s, I2S_DIR_TX, &stream);
	if (error == 0) {
		error = audio_codec_configure(codec, &settings);
	}
	if (error == 0) {
		error = sound_set_gain(SOUND_GAIN_FIRST);
	}
	if (error == 0) {
		audio_codec_start_output(codec);
		is_open = true;
	}
	return error;
}

/* How many frames of the block that is being played are left, or all if there is no telling. */
static uint32_t left_of_block(void)
{
#if DT_NODE_HAS_PROP(I2S_NODE, nxp_tx_dma_channel)
	struct dma_status dma;

	if (dma_get_status(DEVICE_DT_GET(DT_DMAS_CTLR_BY_NAME(I2S_NODE, tx)),
			   DT_PROP(I2S_NODE, nxp_tx_dma_channel), &dma) == 0 &&
	    dma.busy) {
		return dma.pending_length / (CHANNELS * sizeof(int32_t));
	}
#endif
	return FRAMES;
}

/* Has it begin again once there is enough to play. */
static void interrupt(void)
{
	(void)i2s_trigger(i2s, I2S_DIR_TX, I2S_TRIGGER_DROP);
	is_playing = false;
	rate_restart(&rate);
	++status.interruptions;
}

static void send(void)
{
	if (is_playing && k_mem_slab_num_used_get(&slab) == 1) {
		interrupt(); /* it has played all but this */
	}
	if (i2s_write(i2s, block, BLOCK_SIZE) < 0) {
		k_mem_slab_free(&slab, block);
		interrupt();
		return;
	}
	const uint32_t blocks = k_mem_slab_num_used_get(&slab);

	if (!is_playing && blocks >= WAITING) {
		is_playing = i2s_trigger(i2s, I2S_DIR_TX, I2S_TRIGGER_START) == 0;
	}
}

/* Only one thread makes a peak higher, and another may take it. */
static void meter(size_t channel, int32_t sample)
{
	const int32_t height = sample == INT32_MIN ? INT32_MAX : sample < 0 ? -sample : sample;

	if (height > atomic_get(&peaks[channel])) {
		atomic_set(&peaks[channel], height);
	}
}

int32_t sound_take_peak(size_t channel)
{
	return channel < CHANNELS ? (int32_t)atomic_clear(&peaks[channel]) : 0;
}

int sound_set_gain(int half_decibels)
{
	return audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_VOLUME, AUDIO_CHANNEL_ALL,
					(audio_property_value_t){.vol = half_decibels});
}

int sound_set_mute(bool is_muted)
{
	return audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_MUTE, AUDIO_CHANNEL_ALL,
					(audio_property_value_t){.mute = is_muted});
}

void sound_write(const int32_t *samples, size_t channels)
{
	if (!is_open) {
		return;
	}
	if (filled == 0 && k_mem_slab_alloc(&slab, (void **)&block, K_NO_WAIT) < 0) {
		interrupt(); /* far too much has come, so what is waiting goes */
		return;
	}
	for (size_t channel = 0; channel < CHANNELS; channel++) {
		const int32_t sample = samples[channel < channels ? channel : 0];

		block[CHANNELS * filled + channel] = sample;
		meter(channel, sample);
	}
	if (++filled == FRAMES) {
		filled = 0;
		send();
	}
}

void sound_update(void)
{
	uint32_t blocks, left;
	float ppb;

	if (!is_playing) {
		return;
	}
	do {
		blocks = k_mem_slab_num_used_get(&slab);
		left = left_of_block();
	} while (blocks != k_mem_slab_num_used_get(&slab)); /* one ended meanwhile */

	blocks -= filled > 0 ? 1 : 0; /* which is not whole yet */
	status.frames = (blocks == 0 ? 0 : (blocks - 1) * FRAMES + left) + filled;
	if (rate_update(&rate, (float)status.frames - WAITING * FRAMES, &ppb)) {
		steer(ppb);
	}
}

struct sound_status sound_get_status(void)
{
	return status;
}
