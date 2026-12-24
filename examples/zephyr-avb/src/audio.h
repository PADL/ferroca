/* Runs the streams: see streams.h. Without a PTP clock this does nothing, and there are none. */

#pragma once

#include "streams.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Starts the thread that sends and plays, whose recording, if there is one, is named so. */
void audio_start(const char *recording);
/* Has the clock count this many samples in a second: see streams_set_rate(). Returns zero, or a
 * negated errno, and then it is as it was. */
int audio_set_rate(uint32_t rate);
/* Has the streams be what the AVB stack has them be. */
void audio_follow(void);
/* Takes what a frame had in it, from AVTP's header on: see streams_receive(). On any thread. */
void audio_receive(const uint8_t *avtp, size_t len, size_t whole);

struct stream_state audio_get_input(uint16_t input);
struct stream_state audio_get_output(uint16_t output);

#ifdef __cplusplus
}
#endif
