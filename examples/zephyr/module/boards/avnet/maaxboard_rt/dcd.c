/* SPDX-License-Identifier: MIT */

/* What the boot ROM does before it starts the program, which is to set up the SDRAM: 32 MB,
 * 16 bits wide. The values are those that Avnet's own programs for the board use. */

#include <stdint.h>
#include <zephyr/sys/byteorder.h>
#include <zephyr/sys/util.h>

/* the commands and all that is in them are big-endian */
#define COMMAND(tag, words, parameter) \
	sys_cpu_to_be32((tag) << 24 | (words) * 4 << 8 | (parameter))
#define WRITE(count)          COMMAND(0xcc, 1 + 2 * (count), 4)
#define TO(address, value)    sys_cpu_to_be32(address), sys_cpu_to_be32(value)
#define NOP(i, _)             COMMAND(0xc0, 1, 0)
/* each command to the SDRAM takes a while */
#define WAIT                  LISTIFY(5, NOP, (,))

#define CLOCK_ROOT4_CONTROL   0x40cc0200
#define MUX(i, _)             TO(0x400e8010 + 4 * (i), 0)
#define PAD(i, _)             TO(0x400e8254 + 4 * (i), 0x08)
#define SEMC(offset, value)   TO(0x400d4000 + (offset), value)
#define SEMC_INTR             0x3c
#define SEMC_SDRAMCR3         0x4c
#define SEMC_IPCMD            0x9c
#define SEMC_IPTXDAT          0xa0
#define IS_DONE               SEMC(SEMC_INTR, 3)
#define SDRAM(command)        SEMC(SEMC_IPCMD, 0xa55a0000 | (command))
#define MODESET               0xa
#define REFRESH               0xc
#define PRECHARGE_ALL         0xf

/* of all of it, in words */
#define LENGTH 230

__attribute__((section(".boot_hdr.dcd_data"), used))
const uint32_t dcd_data[] = {
	COMMAND(0xd2, LENGTH, 0x41),
	WRITE(93),
	/* 166 MHz, the most there may be without SEMC_DCCR, which the ROM does not let this set (ERR050790) */
	TO(CLOCK_ROOT4_CONTROL, 0x703),
	/* the pins GPIO_EMC_B1_00 to _39 */
	LISTIFY(39, MUX, (,)),
	TO(0x400e80ac, 0x10),
	LISTIFY(40, PAD, (,)),
	SEMC(0x00, 0x10000004),
	/* BMCR0 and 1: with weights for page hits or for reads against writes, as the ROM's own set-up
	 * has, a read can overtake a write to the same address, and what was written seems lost
	 * (RM 29.3.1.2.1, https://github.com/zephyrproject-rtos/zephyr/issues/121878)
	 */
	SEMC(0x08, 0x81),
	SEMC(0x0c, 0x81),
	/* where it is: 0x80000000 */
	SEMC(0x10, 0x8000001b),
	/* SDRAMCR0 to 3 */
	SEMC(0x40, 0x00000f35),
	SEMC(0x44, 0x00772a22),
	SEMC(0x48, 0x00010a0d),
	SEMC(SEMC_SDRAMCR3, 0x21210408),
	/* IPCR0 to 2 */
	SEMC(0x90, 0x80000000),
	SEMC(0x94, 2),
	SEMC(0x98, 0),
	SDRAM(PRECHARGE_ALL),
	WAIT,
	WRITE(2), IS_DONE, SDRAM(REFRESH),
	WAIT,
	WRITE(2), IS_DONE, SDRAM(REFRESH),
	WAIT,
	WRITE(3), IS_DONE, SEMC(SEMC_IPTXDAT, 0x33), SDRAM(MODESET),
	WAIT,
	/* it refreshes itself from here on */
	WRITE(2), IS_DONE, SEMC(SEMC_SDRAMCR3, 0x21210409),
};
BUILD_ASSERT(ARRAY_SIZE(dcd_data) == LENGTH);
