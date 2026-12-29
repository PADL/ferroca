/* SPDX-License-Identifier: MIT */

/* Plays through sound.c and sgtl5000.c to an emulated codec and I2S, in simulated time. */

#include "codec.h"
#include "i2s.h"

#include <errno.h>
#include <sound.h>
#include <zephyr/audio/codec.h>
#include <zephyr/kernel.h>
#include <zephyr/ztest.h>

#define BLOCK  48

static const struct device *const codec = DEVICE_DT_GET(DT_NODELABEL(audio_codec));
/* the number of the next frame to send, which is also what is in it */
static int32_t next_frame = 1;
static int frames_per_ms = 48;

static uint16_t reg(uint8_t address)
{
	return codec_registers[address / 2];
}

/* Sends sound for some milliseconds, unevenly, as an engine that follows PTP does. */
static void send(int milliseconds, size_t channels)
{
	static const int uneven[] = {0, -1, 1, 0, 1, -1};
	struct k_timer tick;

	k_timer_init(&tick, NULL, NULL);
	k_timer_start(&tick, K_MSEC(1), K_MSEC(1));
	for (int i = 0; i < milliseconds; i++) {
		k_timer_status_sync(&tick);
		for (int n = frames_per_ms + uneven[i % ARRAY_SIZE(uneven)]; n > 0; n--, next_frame++) {
			const int32_t frame[] = {next_frame, -next_frame, 0x55555555};

			sound_write(frame, channels);
		}
		sound_update(NULL);
	}
	k_timer_stop(&tick);
}

static void *open_sound(void)
{
	codec_registers[0] = 0x1234;
	zassert_equal(sound_open(), -ENODEV, "that is not the codec");
	codec_registers[0] = 0xa011;
	zassert_ok(sound_open());
	return NULL;
}

static struct audio_codec_cfg good_settings(void)
{
	return (struct audio_codec_cfg){
		.mclk_freq = 512 * 48000,
		.dai_type = AUDIO_DAI_TYPE_I2S,
		.dai_route = AUDIO_ROUTE_PLAYBACK,
		.dai_cfg.i2s = {
			.word_size = 24,
			.channels = 2,
			.options = I2S_OPT_BIT_CLK_TARGET | I2S_OPT_FRAME_CLK_TARGET,
			.frame_clk_freq = 48000,
		},
	};
}

ZTEST(sound, test_a_registers_after_opening)
{
	zassert_equal(reg(0x02), 0x0021, "I2S in and the DAC have power");
	zassert_equal(reg(0x04), 0x000a, "48 kHz, from 512 times that");
	zassert_equal(reg(0x06), 0x0000, "32 bits, I2S, clocked by the processor");
	zassert_equal(reg(0x0a), 0x0010, "I2S goes to the DAC");
	zassert_equal(reg(0x0e) & 0x000c, 0, "the DAC is not muted");
	zassert_equal(reg(0x10), 0x3c3c, "0 dB");
	zassert_equal(reg(0x22), 0x4040, "-20 dB");
	zassert_equal(reg(0x24) & 0x0110, 0, "neither output is muted");
	zassert_equal(reg(0x30), 0x6aff);
}

/* From `begin` on, to the end or the frame after which there was a gap in what was sent. */
static size_t expect_unbroken(size_t begin, int side)
{
	size_t i = begin;

	for (; i < played_frames; i++) {
		zassert_equal(played[i][0], played[begin][0] + (int32_t)(i - begin),
			      "frame %zu, left: %d", i, played[i][0]);
		zassert_equal(played[i][1], side * played[i][0], "frame %zu, right: %d", i,
			      played[i][1]);
	}
	return i - begin;
}

ZTEST(sound, test_b_plays_all_that_is_sent)
{
	send(900, 2);
	zassert_equal(played[0][0], 1);
	/* four blocks wait, and what is not a whole one yet */
	zassert_between_inclusive(expect_unbroken(0, -1), next_frame - 1 - 6 * BLOCK,
				  next_frame - 1 - 3 * BLOCK, "%zu of %d", played_frames, next_frame);
	zassert_equal(sound_get_status().interruptions, 0);
	zassert_between_inclusive(sound_get_status().frames, 3 * BLOCK, 5 * BLOCK, "%u",
				  sound_get_status().frames);
	zassert_equal(starved, 0);
}

ZTEST(sound, test_c_begins_again_after_a_gap)
{
	int32_t last;

	k_sleep(K_MSEC(50));
	/* all that was whole */
	last = played[played_frames - 1][0];
	zassert_true(next_frame - last <= BLOCK, "%d of %d", last, next_frame);
	const size_t begin = played_frames;

	send(500, 2);
	zassert_equal(sound_get_status().interruptions, 1, "%u",
		      sound_get_status().interruptions);
	zassert_equal(starved, 1);
	/* it is not lost, but waits until there is enough again */
	zassert_equal(played[begin][0], last + 1);
	zassert_true(expect_unbroken(begin, -1) > 490 * BLOCK);
}

ZTEST(sound, test_d_survives_too_much)
{
	const size_t starved_before = starved;

	for (int i = 0; i < 48000; i++, next_frame++) {
		const int32_t frame[] = {next_frame, -next_frame};

		sound_write(frame, 2);
	}
	zassert_true(sound_get_status().interruptions > 1);
	send(20, 2);
	const uint32_t interruptions = sound_get_status().interruptions;
	const size_t begin = played_frames;

	send(500, 2);
	zassert_equal(sound_get_status().interruptions, interruptions);
	zassert_equal(starved, starved_before);
	zassert_true(expect_unbroken(begin, -1) > 490 * BLOCK);
}

ZTEST(sound, test_e_one_channel_and_three)
{
	send(20, 1);
	size_t begin = played_frames;

	send(100, 1);
	zassert_true(expect_unbroken(begin, 1) > 90 * BLOCK);
	send(20, 3);
	begin = played_frames;
	send(100, 3);
	zassert_true(expect_unbroken(begin, -1) > 90 * BLOCK);
}

ZTEST(sound, test_f_volume_and_mute)
{
	audio_property_value_t value = {.vol = -40};

	zassert_ok(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_VOLUME, AUDIO_CHANNEL_ALL,
					    value));
	zassert_equal(reg(0x22), 0x4040, "-20 dB");
	value.vol = 24;
	zassert_ok(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_VOLUME,
					    AUDIO_CHANNEL_FRONT_LEFT, value));
	zassert_equal(reg(0x22), 0x4000, "12 dB, on the left");
	value.vol = -103;
	zassert_ok(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_VOLUME,
					    AUDIO_CHANNEL_FRONT_RIGHT, value));
	zassert_equal(reg(0x22), 0x7f00, "-51.5 dB, on the right");
	value.vol = 25;
	zassert_equal(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_VOLUME,
					       AUDIO_CHANNEL_ALL, value), -EINVAL);
	value.vol = -104;
	zassert_equal(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_VOLUME,
					       AUDIO_CHANNEL_ALL, value), -EINVAL);

	const uint16_t before = reg(0x24);

	value.mute = true;
	zassert_ok(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_MUTE, AUDIO_CHANNEL_ALL,
					    value));
	zassert_equal(reg(0x24), before | 0x0110);
	value.mute = false;
	zassert_ok(audio_codec_set_property(codec, AUDIO_PROPERTY_OUTPUT_MUTE, AUDIO_CHANNEL_ALL,
					    value));
	zassert_equal(reg(0x24), before);
	zassert_ok(audio_codec_apply_properties(codec));
}

ZTEST(sound, test_g_another_rate)
{
	const uint16_t volume = reg(0x22), analogue = reg(0x24);

	zassert_equal(sound_set_rate(44100), -ENOTSUP);
	zassert_ok(sound_set_rate(48000), "it has that already");
	send(20, 2);
	for (int rate = 96000; rate >= 48000; rate -= 48000) {
		const uint32_t interruptions = sound_get_status().interruptions;

		zassert_ok(sound_set_rate(rate));
		zassert_equal(reg(0x04), rate == 96000 ? 0x000c : 0x000a, "from 24.576 MHz");
		zassert_equal(reg(0x22), volume, "it is as loud as it was");
		zassert_equal(reg(0x24), analogue);
		frames_per_ms = rate / 1000;

		const size_t begin = played_frames;
		const int32_t first = next_frame;

		send(300, 2);
		zassert_equal(played[begin][0], first, "nothing is left of the other rate");
		zassert_true(expect_unbroken(begin, -1) > 290 * frames_per_ms);
		zassert_equal(sound_get_status().interruptions, interruptions);
		zassert_between_inclusive(sound_get_status().frames, 3 * frames_per_ms,
					  5 * frames_per_ms);
	}
}

ZTEST(sound, test_h_settings)
{
	struct audio_codec_cfg settings = good_settings();

	zassert_ok(audio_codec_configure(codec, &settings));
	zassert_equal(reg(0x04), 0x000a, "512 times");
	zassert_equal(reg(0x06), 0x0010, "24 bits");
	zassert_equal(reg(0x24) & 0x0110, 0x0110, "muted until it is started");
	zassert_equal(800 + 25 * (reg(0x28) >> 4), 1550, "centred on half of 3.3 V, or just under");
	zassert_equal(800 + 25 * (reg(0x2c) & 0x3f), 1550, "and the line output");
	zassert_equal(reg(0x26) & 0x60, 0x60, "the charge pump runs from VDDIO");

	settings.dai_route = AUDIO_ROUTE_PLAYBACK_CAPTURE;
	settings.mclk_freq = 384 * 48000;
	settings.dai_cfg.i2s.word_size = 16;
	zassert_ok(audio_codec_configure(codec, &settings));
	zassert_equal(reg(0x02), 0x0063, "and I2S out and the ADC");
	zassert_equal(reg(0x04), 0x0009);
	zassert_equal(reg(0x06), 0x0030);

	settings = good_settings();
	settings.mclk_freq = 24000000;
	zassert_equal(audio_codec_configure(codec, &settings), -ENOTSUP);
	settings = good_settings();
	settings.mclk_freq = 384 * 96000;
	settings.dai_cfg.i2s.frame_clk_freq = 96000;
	zassert_equal(audio_codec_configure(codec, &settings), -ENOTSUP, "that is too fast for it");
	settings = good_settings();
	settings.dai_cfg.i2s.frame_clk_freq = 44100;
	zassert_equal(audio_codec_configure(codec, &settings), -ENOTSUP);
	settings = good_settings();
	settings.dai_cfg.i2s.options = I2S_OPT_BIT_CLK_CONTROLLER | I2S_OPT_FRAME_CLK_CONTROLLER;
	zassert_equal(audio_codec_configure(codec, &settings), -ENOTSUP);
	settings = good_settings();
	settings.dai_cfg.i2s.word_size = 8;
	zassert_equal(audio_codec_configure(codec, &settings), -ENOTSUP);
}

ZTEST_SUITE(sound, NULL, open_sound, NULL, NULL, NULL);
