/* SPDX-License-Identifier: MIT */

#pragma once

#include <stddef.h>
#include <stdint.h>

/* What has been played, on both sides, and how many frames of it. */
extern int32_t played[4 * 48000][2];
extern size_t played_frames;
/* How often it had nothing to play. */
extern size_t starved;
