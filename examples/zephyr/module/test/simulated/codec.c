/* SPDX-License-Identifier: MIT */

/* As much of an SGTL5000 as the driver could tell from one: registers. */

#define DT_DRV_COMPAT nxp_sgtl5000

#include "codec.h"

#include <errno.h>
#include <zephyr/device.h>
#include <zephyr/drivers/emul.h>
#include <zephyr/drivers/i2c.h>
#include <zephyr/drivers/i2c_emul.h>
#include <zephyr/sys/byteorder.h>
#include <zephyr/logging/log.h>
#include <zephyr/sys/util.h>

LOG_MODULE_REGISTER(simulated_codec);

/* the first says what it is */
uint16_t codec_registers[0x40 / 2] = {0xa011};

static int transfer(const struct emul *target, struct i2c_msg *messages, int count, int address)
{
	ARG_UNUSED(target);
	ARG_UNUSED(address);
	if (count < 1 || (messages[0].flags & I2C_MSG_READ) != 0 || messages[0].len < 2) {
		return -EIO;
	}
	const uint16_t reg = sys_get_be16(messages[0].buf);

	if (reg % 2 != 0 || reg / 2 >= ARRAY_SIZE(codec_registers)) {
		return -EIO;
	}
	if (count == 1 && messages[0].len == 4) {
		codec_registers[reg / 2] = sys_get_be16(messages[0].buf + 2);
		/* for controls.py */
		LOG_INF("register %02x: %04x", reg, codec_registers[reg / 2]);
		return 0;
	}
	if (count == 2 && messages[0].len == 2 && (messages[1].flags & I2C_MSG_READ) != 0 &&
	    messages[1].len == 2) {
		sys_put_be16(codec_registers[reg / 2], messages[1].buf);
		return 0;
	}
	return -EIO;
}

static struct i2c_emul_api api = {.transfer = transfer};

static int init(const struct emul *target, const struct device *parent)
{
	ARG_UNUSED(target);
	ARG_UNUSED(parent);
	return 0;
}

EMUL_DT_INST_DEFINE(0, init, NULL, NULL, &api, NULL);
