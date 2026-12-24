/* SPDX-License-Identifier: MIT */

#pragma once

#include <stdint.h>

/* The emulated codec's registers, which are 16 bits wide and at even addresses. */
extern uint16_t codec_registers[0x40 / 2];
