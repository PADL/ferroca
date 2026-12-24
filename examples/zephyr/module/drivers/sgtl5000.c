/* SPDX-License-Identifier: MIT */

/* NXP's SGTL5000 codec: from I2S to its headphone and line outputs, and from its line input or
 * microphone to I2S. It is given both I2S clocks, and answers on I2C only while it has SYS_MCLK.
 * VDDA and VDDIO are taken to be 3.3 V.
 *
 * AUDIO_PROPERTY_OUTPUT_VOLUME is the headphones', in half decibels from -103 to 24. */

#define DT_DRV_COMPAT nxp_sgtl5000

#include <errno.h>
#include <zephyr/audio/codec.h>
#include <zephyr/drivers/i2c.h>
#include <zephyr/kernel.h>
#include <zephyr/logging/log.h>
#include <zephyr/sys/byteorder.h>

LOG_MODULE_REGISTER(sgtl5000, CONFIG_AUDIO_CODEC_LOG_LEVEL);

#define CHIP_ID          0x00
#define CHIP_DIG_POWER   0x02
#define CHIP_CLK_CTRL    0x04
#define CHIP_I2S_CTRL    0x06
#define CHIP_SSS_CTRL    0x0a
#define CHIP_ADCDAC_CTRL 0x0e
#define CHIP_DAC_VOL     0x10
#define CHIP_ANA_HP_CTRL 0x22
#define CHIP_ANA_CTRL    0x24
#define CHIP_LINREG_CTRL 0x26
#define CHIP_REF_CTRL    0x28
#define CHIP_LINE_CTRL   0x2c
#define CHIP_LINE_VOL    0x2e
#define CHIP_ANA_POWER   0x30
#define CHIP_SHORT_CTRL  0x3c

#define PART_ID 0xa0

#define DIG_POWER_I2S_IN  BIT(0)
#define DIG_POWER_I2S_OUT BIT(1)
#define DIG_POWER_DAC     BIT(5)
#define DIG_POWER_ADC     BIT(6)

#define CLK_CTRL_48K 0x08
#define CLK_CTRL_96K 0x0c

/* what comes by I2S goes to the DAC, and what the ADC makes goes out by I2S */
#define SSS_CTRL_STRAIGHT 0x10

#define ADCDAC_CTRL_RAMP_VOLUME BIT(9)

#define DAC_VOL_0_DB 0x3c3c

#define ANA_CTRL_MUTE_ADC  BIT(0)
#define ANA_CTRL_LINE_IN   BIT(2)
#define ANA_CTRL_MUTE_HP   BIT(4)
#define ANA_CTRL_MUTE_LINE BIT(8)

/* These are the data sheet's, for its supplies. The charge pump runs from VDDIO, and VDDD is 1.2 V
 * if the codec makes its own. */
#define LINREG_CTRL_3V3 0x0068
/* What outputs are centred on is 1.55 V, near half of VDDA: without this it is 0.8 V, and loud
 * sound is clipped. It is brought up slowly, which makes less of a pop. */
#define REF_CTRL_3V3    0x01e1
/* the line output's is the same, so its volume is that for full scale */
#define LINE_CTRL_3V3   0x031e
#define LINE_VOL_3V3    0x0f0f
/* a headphone output is shorted at 75 mA */
#define SHORT_CTRL_75MA 0x1106
/* all but the PLL and what it starts up with */
#define ANA_POWER_ALL   0x6aff
/* how long the outputs may take to come up */
#define RAMP_MS         400

/* the register counts down, in half decibels */
#define HP_VOL_MAX 24
#define HP_VOL_MIN (HP_VOL_MAX - 0x7f)

/* what it was last configured with, but for the sample rate */
struct sgtl5000_data {
	/* zero if it has not been */
	uint16_t power;
	int length;
};

static int write_reg(const struct device *dev, uint16_t reg, uint16_t value)
{
	const struct i2c_dt_spec *bus = dev->config;
	uint8_t message[4];

	sys_put_be16(reg, message);
	sys_put_be16(value, message + 2);
	return i2c_write_dt(bus, message, sizeof(message));
}

static int read_reg(const struct device *dev, uint16_t reg, uint16_t *value)
{
	const struct i2c_dt_spec *bus = dev->config;
	uint8_t address[2], answer[2];
	int error;

	sys_put_be16(reg, address);
	error = i2c_write_read_dt(bus, address, sizeof(address), answer, sizeof(answer));
	*value = sys_get_be16(answer);
	return error;
}

static int update_reg(const struct device *dev, uint16_t reg, uint16_t mask, uint16_t value)
{
	uint16_t old;
	int error = read_reg(dev, reg, &old);

	return error < 0 ? error : write_reg(dev, reg, (old & ~mask) | value);
}

static int data_length(uint8_t bits)
{
	switch (bits) {
	case 32:
		return 0;
	case 24:
		return 1;
	case 20:
		return 2;
	case 16:
		return 3;
	default:
		return -ENOTSUP;
	}
}

/* If all that is new is the sample rate, what else has been set stays: the volume, and whether it
 * is muted. */
static int sgtl5000_configure(const struct device *dev, struct audio_codec_cfg *cfg)
{
	struct sgtl5000_data *data = dev->data;
	const struct i2s_config *i2s = &cfg->dai_cfg.i2s;
	const uint32_t ratio = i2s->frame_clk_freq == 0 ? 0 : cfg->mclk_freq / i2s->frame_clk_freq;
	const bool is_96k = i2s->frame_clk_freq == AUDIO_PCM_RATE_96K;
	const int length = data_length(i2s->word_size);
	uint16_t id, power = 0, analogue = ANA_CTRL_MUTE_HP | ANA_CTRL_MUTE_LINE;
	int error;

	if (cfg->dai_type != AUDIO_DAI_TYPE_I2S || length < 0 || i2s->channels != 2 ||
	    (i2s->frame_clk_freq != AUDIO_PCM_RATE_48K && !is_96k) ||
	    (i2s->options & (I2S_OPT_BIT_CLK_TARGET | I2S_OPT_FRAME_CLK_TARGET)) !=
		    (I2S_OPT_BIT_CLK_TARGET | I2S_OPT_FRAME_CLK_TARGET)) {
		return -ENOTSUP;
	}
	/* 384 or 512 times 96 kHz is more than the 27 MHz that it takes */
	if ((ratio != 256 && (is_96k || (ratio != 384 && ratio != 512))) ||
	    cfg->mclk_freq != ratio * i2s->frame_clk_freq) {
		LOG_ERR("MCLK is %u Hz, which does not suit %u samples a second", cfg->mclk_freq,
			i2s->frame_clk_freq);
		return -ENOTSUP;
	}
	switch (cfg->dai_route) {
	case AUDIO_ROUTE_PLAYBACK_CAPTURE:
		power = DIG_POWER_I2S_OUT | DIG_POWER_ADC;
		__fallthrough;
	case AUDIO_ROUTE_PLAYBACK:
		power |= DIG_POWER_I2S_IN | DIG_POWER_DAC;
		break;
	case AUDIO_ROUTE_CAPTURE:
		power = DIG_POWER_I2S_OUT | DIG_POWER_ADC;
		break;
	default:
		return -ENOTSUP;
	}
	if ((power & DIG_POWER_ADC) == 0) {
		analogue |= ANA_CTRL_MUTE_ADC;
	}

	error = read_reg(dev, CHIP_ID, &id);
	if (error < 0) {
		LOG_ERR("no answer: %d", error);
		return error;
	}
	if (id >> 8 != PART_ID) {
		LOG_ERR("this is not an SGTL5000: %04x", id);
		return -ENODEV;
	}
	const uint16_t clock = (is_96k ? CLK_CTRL_96K : CLK_CTRL_48K) | (ratio / 128 - 2);
	const uint16_t settings[][2] = {
		{CHIP_ANA_CTRL, analogue | ANA_CTRL_LINE_IN},
		{CHIP_LINREG_CTRL, LINREG_CTRL_3V3},
		{CHIP_REF_CTRL, REF_CTRL_3V3},
		{CHIP_LINE_CTRL, LINE_CTRL_3V3},
		{CHIP_LINE_VOL, LINE_VOL_3V3},
		{CHIP_SHORT_CTRL, SHORT_CTRL_75MA},
		{CHIP_ANA_POWER, ANA_POWER_ALL},
		{CHIP_CLK_CTRL, clock},
		/* I2S, by the 64 bits to a frame that it is sent */
		{CHIP_I2S_CTRL, length << 4},
		{CHIP_SSS_CTRL, SSS_CTRL_STRAIGHT},
		{CHIP_DIG_POWER, power},
		{CHIP_DAC_VOL, DAC_VOL_0_DB},
		{CHIP_ANA_HP_CTRL, HP_VOL_MAX << 8 | HP_VOL_MAX},
		{CHIP_ADCDAC_CTRL, ADCDAC_CTRL_RAMP_VOLUME},
	};

	if (data->power == power && data->length == length) {
		return write_reg(dev, CHIP_CLK_CTRL, clock);
	}
	data->power = 0;
	for (size_t i = 0; i < ARRAY_SIZE(settings) && error >= 0; i++) {
		error = write_reg(dev, settings[i][0], settings[i][1]);
	}
	if (error >= 0) {
		k_msleep(RAMP_MS);
		data->power = power;
		data->length = length;
	}
	return error;
}

static int mute(const struct device *dev, bool is_muted)
{
	const uint16_t both = ANA_CTRL_MUTE_HP | ANA_CTRL_MUTE_LINE;

	return update_reg(dev, CHIP_ANA_CTRL, both, is_muted ? both : 0);
}

static void sgtl5000_start_output(const struct device *dev)
{
	(void)mute(dev, false);
}

static void sgtl5000_stop_output(const struct device *dev)
{
	(void)mute(dev, true);
}

static int set_volume(const struct device *dev, audio_channel_t channel, int volume)
{
	if (!IN_RANGE(volume, HP_VOL_MIN, HP_VOL_MAX)) {
		return -EINVAL;
	}
	const uint16_t value = HP_VOL_MAX - volume;

	switch (channel) {
	case AUDIO_CHANNEL_ALL:
		return write_reg(dev, CHIP_ANA_HP_CTRL, value << 8 | value);
	case AUDIO_CHANNEL_FRONT_LEFT:
	case AUDIO_CHANNEL_HEADPHONE_LEFT:
		return update_reg(dev, CHIP_ANA_HP_CTRL, 0x007f, value);
	case AUDIO_CHANNEL_FRONT_RIGHT:
	case AUDIO_CHANNEL_HEADPHONE_RIGHT:
		return update_reg(dev, CHIP_ANA_HP_CTRL, 0x7f00, value << 8);
	default:
		return -EINVAL;
	}
}

static int sgtl5000_set_property(const struct device *dev, audio_property_t property,
				 audio_channel_t channel, audio_property_value_t value)
{
	switch (property) {
	case AUDIO_PROPERTY_OUTPUT_VOLUME:
		return set_volume(dev, channel, value.vol);
	case AUDIO_PROPERTY_OUTPUT_MUTE:
		return channel == AUDIO_CHANNEL_ALL ? mute(dev, value.mute) : -ENOTSUP;
	default:
		return -ENOTSUP;
	}
}

/* they already are */
static int sgtl5000_apply_properties(const struct device *dev)
{
	ARG_UNUSED(dev);
	return 0;
}

static int sgtl5000_init(const struct device *dev)
{
	/* it may have no clock yet, and so no answer */
	return i2c_is_ready_dt(dev->config) ? 0 : -ENODEV;
}

static DEVICE_API(audio_codec, sgtl5000_api) = {
	.configure = sgtl5000_configure,
	.start_output = sgtl5000_start_output,
	.stop_output = sgtl5000_stop_output,
	.set_property = sgtl5000_set_property,
	.apply_properties = sgtl5000_apply_properties,
};

#define SGTL5000(n)                                                                                \
	static const struct i2c_dt_spec bus_##n = I2C_DT_SPEC_INST_GET(n);                         \
	static struct sgtl5000_data data_##n;                                                      \
	DEVICE_DT_INST_DEFINE(n, sgtl5000_init, NULL, &data_##n, &bus_##n, POST_KERNEL,            \
			      CONFIG_AUDIO_CODEC_INIT_PRIORITY, &sgtl5000_api);

DT_INST_FOREACH_STATUS_OKAY(SGTL5000)
