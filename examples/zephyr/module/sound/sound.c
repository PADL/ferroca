/* SPDX-License-Identifier: MIT */

#include "sound.h"

#include <zephyr/audio/codec.h>
#include <zephyr/drivers/clock_control.h>
#include <zephyr/drivers/dma.h>
#include <zephyr/drivers/i2s.h>
#include <zephyr/kernel.h>
#include <zephyr/logging/log.h>

#include "position.h"
#include "rate.h"

LOG_MODULE_REGISTER(sound, CONFIG_AUDIO_CODEC_LOG_LEVEL);

#define I2S_NODE  DT_ALIAS(i2s_codec_tx)
#define FIRST_RATE  48000
#define MOST_RATE   96000
/* what the codec wants of 96 kHz, and one of those that it takes for 48 kHz */
#define LIKELY_MCLK (256 * MOST_RATE)
#define CHANNELS    2
#define FRAME_SIZE  (CHANNELS * sizeof(int32_t))
/* DMA is given blocks, of which this many are to be waiting. That is for a thread that is most of one
 * late while the rate is still being learnt, and there is room for as many again, one that is being
 * filled and one that has just been played. */
#define WAITING     4
#define BLOCK_FRAMES(rate) ((rate) / 1000 * CONFIG_FERROCA_SOUND_QUEUE_US / WAITING / 1000)
/* and half of the one that is being filled, as it is on the whole */
#define LEAD_US     (CONFIG_FERROCA_SOUND_QUEUE_US + CONFIG_FERROCA_SOUND_QUEUE_US / WAITING / 2)
#define BLOCKS      (2 * WAITING + 2)

BUILD_ASSERT(CONFIG_I2S_TX_BLOCK_COUNT >= BLOCKS);
BUILD_ASSERT(BLOCK_FRAMES(FIRST_RATE) * 1000 * WAITING == FIRST_RATE / 1000 * CONFIG_FERROCA_SOUND_QUEUE_US);

/* DMA goes past the cache */
K_MEM_SLAB_DEFINE_IN_SECT_STATIC(slab, __nocache, BLOCK_FRAMES(MOST_RATE) * FRAME_SIZE, BLOCKS, 32);

static const struct device *const i2s = DEVICE_DT_GET(I2S_NODE);
static const struct device *const codec = DEVICE_DT_GET(DT_NODELABEL(audio_codec));
static struct rate rate;
static struct position position;
static struct sound_status status;
static atomic_t peaks[CHANNELS];
static uint32_t rate_now;
static uint32_t frames_per_block;
/* what is being filled, if anything, and with how many frames so far */
static int32_t *block;
static size_t filled;
static bool is_open;
static bool is_playing;

#if defined(CONFIG_SOC_SERIES_IMXRT11XX)
#include <fsl_anatop_ai.h>
#include <fsl_clock.h>

#define PLL(part) DT_PHA_BY_NAME(I2S_NODE, pll_clocks, part, value)

BUILD_ASSERT(PLL(den) >= 1000000, "the audio PLL's steps are too coarse: see maaxboard_rt's sai2");

/* The PLL makes 24 MHz * (lp + num / den). Its numerator can be changed while it runs. */
static void steer(float ppb)
{
	const double by = (double)ppb * 1e-9 * ((double)PLL(lp) * PLL(den) + PLL(num));

	ANATOP_AI_Write(kAI_Itf_Audio, kAI_PLLAUDIO_CTRL2, (uint32_t)(PLL(num) + by));
	status.ppb = (int32_t)ppb;
}

/* GPT2 counts what leaves the PLL, which has divided it by a power of two, divided again to 98.304 MHz: a
 * tick is 10 ns, and it goes round in 43 s. */
#define COUNTED_DIV 4
#define TICKS_PER_SECOND                                                                           \
	(24000000.0 * (PLL(lp) + (double)PLL(num) / PLL(den)) / (1 << PLL(pd)) / COUNTED_DIV)

static void start_count(void)
{
	const clock_root_config_t root = {.mux = kCLOCK_GPT2_ClockRoot_MuxAudioPllOut, .div = COUNTED_DIV};

	CLOCK_SetRootClock(kCLOCK_Root_Gpt2, &root);
	CLOCK_EnableClock(kCLOCK_Gpt2);
	GPT2->CR = 0;
	GPT2->PR = 0;
	/* from its root clock, without end, and while the processor is idle too */
	GPT2->CR = GPT_CR_CLKSRC(1) | GPT_CR_FRR_MASK | GPT_CR_ENMOD_MASK | GPT_CR_WAITEN_MASK |
		   GPT_CR_DOZEEN_MASK | GPT_CR_DBGEN_MASK;
	GPT2->CR |= GPT_CR_EN_MASK;
}

uint32_t sound_ticks(void)
{
	return GPT2->CNT;
}
#else
#define TICKS_PER_SECOND 0

static void start_count(void)
{
}

uint32_t sound_ticks(void)
{
	return 0;
}

static void steer(float ppb)
{
	ARG_UNUSED(ppb);
}
#endif

static uint32_t mclk_rate(void)
{
	uint32_t hz = LIKELY_MCLK;

#if DT_NODE_HAS_PROP(I2S_NODE, clocks)
	(void)clock_control_get_rate(
		DEVICE_DT_GET(DT_CLOCKS_CTLR(I2S_NODE)),
		(clock_control_subsys_t)(uintptr_t)DT_CLOCKS_CELL(I2S_NODE, name), &hz);
#endif
	return hz;
}

/* The codec comes to life if it was not, and otherwise only its rate is changed. */
static int configure(uint32_t sample_rate)
{
	struct i2s_config stream = {
		.word_size = 32,
		.channels = CHANNELS,
		.format = I2S_FMT_DATA_FORMAT_I2S,
		.options = I2S_OPT_BIT_CLK_CONTROLLER | I2S_OPT_FRAME_CLK_CONTROLLER,
		.frame_clk_freq = sample_rate,
		.mem_slab = &slab,
		.block_size = BLOCK_FRAMES(sample_rate) * FRAME_SIZE,
		.timeout = 0,
	};
	struct audio_codec_cfg settings = {
		.mclk_freq = mclk_rate(),
		.dai_type = AUDIO_DAI_TYPE_I2S,
		.dai_route = AUDIO_ROUTE_PLAYBACK,
		.dai_cfg.i2s = stream,
	};

	if (!device_is_ready(i2s) || !device_is_ready(codec)) {
		return -ENODEV;
	}
	settings.dai_cfg.i2s.options = I2S_OPT_BIT_CLK_TARGET | I2S_OPT_FRAME_CLK_TARGET;
	const int error = i2s_configure(i2s, I2S_DIR_TX, &stream);

	return error < 0 ? error : audio_codec_configure(codec, &settings);
}

int sound_open(void)
{
	int error = configure(FIRST_RATE);

	if (error == 0) {
		error = sound_set_gain(SOUND_GAIN_FIRST);
	}
	if (error == 0) {
		start_count();
		audio_codec_start_output(codec);
		rate_now = FIRST_RATE;
		frames_per_block = BLOCK_FRAMES(FIRST_RATE);
		is_open = true;
	}
	return error;
}

/* How many frames are in the I2S's own FIFO, if there is telling. */
static uint32_t left_in_fifo(void)
{
#if defined(CONFIG_SOC_SERIES_IMXRT11XX)
	const uint32_t fifo = ((I2S_Type *)DT_REG_ADDR(I2S_NODE))->TFR[0];
	const uint32_t words = ((fifo & I2S_TFR_WFP_MASK) >> I2S_TFR_WFP_SHIFT) - (fifo & I2S_TFR_RFP_MASK);

	/* each pointer has a bit more than a place in it needs */
	return (words & (I2S_TFR_RFP_MASK >> I2S_TFR_RFP_SHIFT)) / CHANNELS;
#else
	return 0;
#endif
}

/* How many frames of the block that is being played are left, or all if there is no telling. */
static uint32_t left_of_block(void)
{
#if DT_NODE_HAS_PROP(I2S_NODE, nxp_tx_dma_channel)
	struct dma_status dma;

	if (dma_get_status(DEVICE_DT_GET(DT_DMAS_CTLR_BY_NAME(I2S_NODE, tx)),
			   DT_PROP(I2S_NODE, nxp_tx_dma_channel), &dma) == 0 &&
	    dma.busy) {
		return dma.pending_length / FRAME_SIZE;
	}
#endif
	return frames_per_block;
}

/* It begins again once there is enough to play. */
static void stop(void)
{
	(void)i2s_trigger(i2s, I2S_DIR_TX, I2S_TRIGGER_DROP);
	is_playing = false;
	rate_restart(&rate);
	position_restart(&position);
}

static void interrupt(void)
{
	stop();
	++status.interruptions;
}

int sound_set_rate(uint32_t sample_rate)
{
	if (sample_rate != FIRST_RATE && sample_rate != MOST_RATE) {
		return -ENOTSUP;
	}
	if (!is_open || sample_rate == rate_now) {
		return 0;
	}
	stop();
	if (filled > 0) {
		k_mem_slab_free(&slab, block);
		filled = 0;
	}
	/* the codec is only for exact multiples of the rate, so the PLL is not to be steered meanwhile */
	const int32_t ppb = status.ppb;

	steer(0);
	const int error = configure(sample_rate);

	if (error < 0) {
		(void)configure(rate_now);
	}
	steer(ppb);
	if (error < 0) {
		return error;
	}
	rate_now = sample_rate;
	frames_per_block = BLOCK_FRAMES(sample_rate);
	return 0;
}

static void send(void)
{
	if (is_playing && k_mem_slab_num_used_get(&slab) == 1) {
		interrupt(); /* it has played all but this */
	}
	if (i2s_write(i2s, block, frames_per_block * FRAME_SIZE) < 0) {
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
	if (++filled == frames_per_block) {
		filled = 0;
		send();
	}
}

uint32_t sound_lead(void)
{
	return LEAD_US * 1000;
}

/* How many frames too many are to be played before what is due, of which `status.frames` were waiting
 * when the codec's clock had counted `ticks`. */
static double excess(const struct sound_time *now, uint32_t ticks)
{
	const double per_frame = (double)TICKS_PER_SECOND / rate_now;

	if (now == NULL || per_frame == 0) {
		return status.frames - (double)rate_now * LEAD_US / 1000000;
	}
	const double since = (uint32_t)(ticks - now->ticks) / per_frame;
	const double ahead = (double)(int64_t)(now->next - now->index) - now->fraction;

	return position_update(&position, now->index, now->fraction, now->ticks, per_frame,
			       status.frames + since - ahead);
}

void sound_update(const struct sound_time *now)
{
	uint32_t blocks, left, ticks;
	float ppb;

	if (!is_playing) {
		return;
	}
	do {
		blocks = k_mem_slab_num_used_get(&slab);
		left = left_of_block() + left_in_fifo();
		ticks = sound_ticks();
	} while (blocks != k_mem_slab_num_used_get(&slab)); /* one ended meanwhile */

	blocks -= filled > 0 ? 1 : 0; /* which is not whole yet */
	status.frames = (blocks == 0 ? 0 : (blocks - 1) * frames_per_block + left) + filled;
	if (rate_update(&rate, (float)(excess(now, ticks) / rate_now), &ppb)) {
		steer(ppb);
	}
}

struct sound_status sound_get_status(void)
{
	return status;
}
