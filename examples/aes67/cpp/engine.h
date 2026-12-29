/* An AES67 device with one input stream and one output, on statusbar's AES67 stack. Everything
 * here is called on one thread; the audio runs on another. Samples are counted from the PTP
 * epoch. `src/engine.rs` says all this again. */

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
	/* it cannot be done while a stream is connected */
	ENGINE_CONNECTED,
	ENGINE_FAILED,
};

enum engine_end {
	ENGINE_INPUT,
	ENGINE_OUTPUT,
};

struct engine_config {
	/* has an IPv4 address */
	const char *interface;
	/* what the output's SDP calls it */
	const char *name;
	/* where the output goes until it is given an SDP */
	const char *destination;
	/* where what the input plays is written, if anywhere: 32-bit samples in this machine's byte
	 * order, silence and all */
	const char *recording;
	/* samples in a second: 48000 or 96000 */
	uint32_t rate;
	/* how long after a sample's own time it is played, in microseconds */
	uint32_t link_offset_us;
	/* how long that can be made: samples are kept for twice this */
	uint32_t most_link_offset_us;
	/* how long before a packet is to go it is made, in microseconds, for what sends it to keep
	 * until then; or zero, and it is sent when it is to go */
	uint32_t launch_lead_us;
	uint16_t port;
	/* of the output, and of what the input plays */
	uint16_t channels;
	/* send a tone, rather than samples that say which they are */
	bool is_tone;
	/* whether the streams' channels have gains and meters, which take a little time */
	bool has_levels;
};

/* How a stream goes over the network. */
struct engine_flow {
	/* its samples', as SDP has it, such as L24 */
	const char *encoding;
	/* zero if it is not known */
	uint8_t source[4];
	uint8_t destination[4];
	uint32_t sample_rate;
	uint32_t frames_per_packet;
	/* how far ahead of the PTP clock's its timestamps are, in samples */
	uint32_t timestamp_offset;
	uint16_t destination_port;
	uint16_t channels;
	uint8_t time_to_live;
	uint8_t payload_type;
};

/* What has happened since the engine was opened. Only an output's `packets`, `starts` and
 * `stops` are counted. */
struct engine_status {
	uint64_t packets;
	/* times that a stream was first heard, or sent, and that it was no longer */
	uint64_t starts;
	uint64_t stops;
	/* times that it stopped being heard although connected */
	uint64_t interruptions;
	/* times that packets were missing from it */
	uint64_t gaps;
	/* packets not of the format in the SDP */
	uint64_t unsupported;
	/* packets that came too late to play all of, or too soon to keep */
	uint64_t late;
	uint64_t early;
	/* samples that could not be written to the recording in time */
	uint64_t unrecorded;
	/* whether it is interrupted now */
	bool is_interrupted;
};

/* A stream that another device, or this one, says that it sends, or says no longer. The
 * strings are the engine's, until the next is asked for. */
struct engine_source {
	/* the same for as long as the session is there, whatever changes in it */
	const char *session;
	/* its name, which others may have too */
	const char *name;
	/* its SDP, of this stream alone */
	const char *sdp;
	/* by TAI, in nanoseconds */
	uint64_t heard_at;
	struct engine_flow flow;
	/* who said so */
	uint8_t origin[4];
	/* which of the session's streams this is, from zero, and how many it has now: none if it
	 * has gone, when only `session` is filled in */
	uint16_t index;
	uint16_t count;
};

/* Whether the system knows how far TAI is from UTC, without which its time is not PTP's. */
bool engine_knows_tai(void) ENGINE_NOEXCEPT;

/* How far a PTP hardware clock, such as /dev/ptp0, is ahead of the system's UTC clock. False if it
 * cannot be read. */
bool engine_read_clock(const char *path, int64_t *ahead_of_utc) ENGINE_NOEXCEPT;

/* Those that take `text` say there why they failed, in ENGINE_TEXT bytes. */
enum engine_result engine_open(const struct engine_config *config, struct engine **engine, char *text) ENGINE_NOEXCEPT;
void engine_close(struct engine *engine) ENGINE_NOEXCEPT;
/* Whether the audio thread was given realtime priority. */
bool engine_is_realtime(const struct engine *engine) ENGINE_NOEXCEPT;
/* Which sample the recording starts with. */
uint64_t engine_recording_start(const struct engine *engine) ENGINE_NOEXCEPT;

void engine_get_address(const struct engine *engine, uint8_t address[4], uint8_t *prefix) ENGINE_NOEXCEPT;
/* All zeros if the interface has none. */
void engine_get_mac_address(const struct engine *engine, uint8_t address[6]) ENGINE_NOEXCEPT;

/* Has every stream be of this many samples in a second, unless one is connected. An output still
 * goes to where it did, and an input forgets its SDP, which was of another rate. What is played
 * after this is of that rate, the recording included. */
enum engine_result engine_set_rate(struct engine *engine, uint32_t rate, char *text) ENGINE_NOEXCEPT;

/* The least that the link offset can be, for packets of 1 ms. */
uint32_t engine_least_link_offset_us(const struct engine *engine) ENGINE_NOEXCEPT;
/* Has samples be played this long after their own time, unless it is too long, or too short for the input's
 * packets. If the input is playing, some of it is left out, or heard again. */
enum engine_result engine_set_link_offset(struct engine *engine, uint32_t us, char *text) ENGINE_NOEXCEPT;

/* Has the output's SDP name the PTP clock that this follows, or with null, that it follows
 * none. */
void engine_set_grandmaster(struct engine *engine, const uint8_t identity[8], uint8_t domain) ENGINE_NOEXCEPT;

/* Has PTP's time be the system's UTC clock's and this many nanoseconds, which may be fewer than
 * none, rather than its TAI clock's. If that is within 1 ms of what it was, the audio gets there
 * unheard; otherwise it breaks. */
void engine_set_time(struct engine *engine, int64_t ahead_of_utc) ENGINE_NOEXCEPT;

/* Announces the connected output by SAP when that is due, and hears of others' streams. To be
 * called several times a second, and `engine_next_source` after it until that returns false. */
void engine_poll(struct engine *engine) ENGINE_NOEXCEPT;
bool engine_next_source(struct engine *engine, struct engine_source *source) ENGINE_NOEXCEPT;

/* Checks and remembers an SDP, whose first stream is the one meant, opening nothing. If it is
 * refused, nothing changes; otherwise a connected stream is disconnected. */
enum engine_result engine_configure(struct engine *engine, enum engine_end end, const char *sdp,
				    size_t length, char *text) ENGINE_NOEXCEPT;
/* What it was configured with: the output is, to begin with. False if nothing. */
bool engine_get_flow(const struct engine *engine, enum engine_end end, struct engine_flow *flow) ENGINE_NOEXCEPT;
/* Disconnects, and forgets the SDP. */
void engine_clear(struct engine *engine, enum engine_end end) ENGINE_NOEXCEPT;
/* Opens the socket and joins the group. An output can now say what its SDP is. */
enum engine_result engine_connect(struct engine *engine, enum engine_end end, char *text) ENGINE_NOEXCEPT;
/* Plays or sends audio; stopped, an input is silent and an output sends nothing. */
enum engine_result engine_set_started(struct engine *engine, enum engine_end end, bool is_started) ENGINE_NOEXCEPT;
void engine_disconnect(struct engine *engine, enum engine_end end) ENGINE_NOEXCEPT;

/* Which of its stream's channels, from zero, the input has each channel that it plays be: that is
 * silent if the stream has no such channel, and to begin with they are the same. The stream may have 1 to
 * 8 channels, or as many as are played. There is a source for each of the config's `channels`. */
void engine_set_sources(struct engine *engine, const uint16_t *sources) ENGINE_NOEXCEPT;

struct engine_status engine_get_status(struct engine *engine, enum engine_end end) ENGINE_NOEXCEPT;
/* If the engine has levels. Channels are counted from zero. A gain is 0 dB to begin with, and more
 * than that can be too loud, when samples are as loud as they can be. */
void engine_set_gain(struct engine *engine, enum engine_end end, uint16_t channel, float db) ENGINE_NOEXCEPT;
void engine_set_mute(struct engine *engine, enum engine_end end, uint16_t channel, bool is_muted) ENGINE_NOEXCEPT;
/* The highest that each channel has been on the network since this was last asked, in dBFS: before an
 * input's gain, and after an output's. It is `least_db` if that is less, or if nothing came or went. */
void engine_take_peaks(struct engine *engine, enum engine_end end, float *peaks, float least_db) ENGINE_NOEXCEPT;
/* The connected output's, and returns its length, which may be more than was written. */
size_t engine_get_sdp(const struct engine *engine, char *sdp, size_t size) ENGINE_NOEXCEPT;

#ifdef __cplusplus
}
#endif
