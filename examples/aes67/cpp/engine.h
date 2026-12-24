/* An AES67 device with one input stream and one output, on statusbar's AES67 stack. Everything
 * here is called on one thread; the audio runs on another. Samples are counted from the PTP
 * epoch, at 48 kHz. `src/engine.rs` says all this again. */

#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
#define ENGINE_NOEXCEPT noexcept
extern "C" {
#else
#define ENGINE_NOEXCEPT
#endif

struct engine;

enum { ENGINE_TEXT = 256 };

enum engine_result {
	ENGINE_OK,
	/* not SDP, or no media in it */
	ENGINE_BAD_SDP,
	/* a stream this cannot carry */
	ENGINE_UNSUPPORTED,
	/* not configured, or not connected */
	ENGINE_NOT_READY,
	ENGINE_FAILED,
};

enum engine_end {
	ENGINE_INPUT,
	ENGINE_OUTPUT,
};

struct engine_config {
	/* has an IPv4 address */
	const char *interface;
	/* where the output goes until it is given an SDP */
	const char *destination;
	/* where what the input plays is written, if anywhere: 32-bit samples in this machine's byte
	 * order, silence and all */
	const char *recording;
	/* how long after a sample's own time it is played, in samples */
	uint32_t link_offset;
	uint16_t port;
	uint16_t channels;
	/* send a tone, rather than samples that say which they are */
	bool is_tone;
};

struct engine_status {
	uint64_t packets;
	/* packets' samples that never came, or that were never sent */
	uint64_t lost;
	uint64_t dropped;
	/* the rest are the input's: samples that came too late to play, or too soon to keep */
	uint64_t late;
	uint64_t early;
	/* samples that were not there to be played, while the stream was */
	uint64_t missing;
	uint64_t interruptions;
	/* samples that could not be written to the recording in time */
	uint64_t unrecorded;
	/* the loudest since last asked, of 1 */
	float peak;
	bool is_connected;
	bool is_started;
	bool is_receiving;
};

/* Those that take `text` say there why they failed, in ENGINE_TEXT bytes. */
enum engine_result engine_open(const struct engine_config *config, struct engine **engine, char *text) ENGINE_NOEXCEPT;
void engine_close(struct engine *engine) ENGINE_NOEXCEPT;
/* Whether the audio thread was given realtime priority. */
bool engine_is_realtime(const struct engine *engine) ENGINE_NOEXCEPT;
/* Which sample the recording starts with. */
uint64_t engine_recorded_from(const struct engine *engine) ENGINE_NOEXCEPT;

/* Checks and remembers an SDP, opening nothing. If it is refused, nothing changes; otherwise a
 * connected stream is disconnected. */
enum engine_result engine_configure(struct engine *engine, enum engine_end end, const char *sdp,
				    size_t length, char *text) ENGINE_NOEXCEPT;
/* Opens the socket and joins the group. An output can now say what its SDP is. */
enum engine_result engine_connect(struct engine *engine, enum engine_end end, char *text) ENGINE_NOEXCEPT;
/* Plays or sends audio; stopped, an input is silent and an output sends nothing. */
enum engine_result engine_set_started(struct engine *engine, enum engine_end end, bool is_started) ENGINE_NOEXCEPT;
void engine_disconnect(struct engine *engine, enum engine_end end) ENGINE_NOEXCEPT;

struct engine_status engine_get_status(struct engine *engine, enum engine_end end) ENGINE_NOEXCEPT;
/* The connected output's, and returns its length, which may be more than was written. */
size_t engine_get_sdp(const struct engine *engine, char *sdp, size_t size) ENGINE_NOEXCEPT;

#ifdef __cplusplus
}
#endif
