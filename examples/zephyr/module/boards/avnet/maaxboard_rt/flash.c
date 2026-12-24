/* SPDX-License-Identifier: MIT */

/* How the boot ROM reads the board's flash: 32 MB of HyperFlash, an S26KS256S, at 133 MHz. */

#include <zephyr/devicetree.h>
#include <zephyr/sys/util.h>

#include "evkmimxrt1170_flexspi_nor_config.h"

__attribute__((section(".boot_hdr.conf"), used))
const flexspi_nor_config_t hyperflash_config = {
	.mem_config = {
		.tag = FLEXSPI_CFG_BLK_TAG,
		.version = FLEXSPI_CFG_BLK_VERSION,
		.read_sample_clk_src = FLEXSPI_READ_SAMPLE_CLK_EXTERNAL_INPUT_FROM_DQS_PAD,
		.cs_hold_time = 3,
		.cs_setup_time = 3,
		.column_address_width = 3,
		.controller_misc_option = BIT(FLEXSPI_MISC_OFFSET_DDR_MODE_ENABLE) |
					  BIT(FLEXSPI_MISC_OFFSET_WORD_ADDRESSABLE_ENABLE) |
					  BIT(FLEXSPI_MISC_OFFSET_SAFE_CONFIG_FREQ_ENABLE) |
					  BIT(FLEXSPI_MISC_OFFSET_DIFF_CLK_ENABLE),
		.sflash_pad_type = SERIAL_FLASH_8_PADS,
		.serial_clk_freq = FLEXSPI_SERIAL_CLK_133MHZ,
		.sflash_a1_size = DT_REG_SIZE(DT_CHOSEN(zephyr_flash)),
		.data_valid_time = {16, 16},
		.lookup_table = {
			FLEXSPI_LUT_SEQ(CMD_DDR, FLEXSPI_8PAD, 0xA0,
					RADDR_DDR, FLEXSPI_8PAD, 0x18),
			FLEXSPI_LUT_SEQ(CADDR_DDR, FLEXSPI_8PAD, 0x10,
					DUMMY_DDR, FLEXSPI_8PAD, 0x06),
			FLEXSPI_LUT_SEQ(READ_DDR, FLEXSPI_8PAD, 0x04,
					STOP, FLEXSPI_1PAD, 0),
		},
	},
	.page_size = 512,
	.sector_size = KB(256),
	.block_size = KB(256),
	.is_uniform_block_size = true,
};
