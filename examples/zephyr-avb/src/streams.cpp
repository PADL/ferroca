#include "streams.h"

#include "audio.hpp"

#include <media_clock.h>
#include <player.h>

#include "statusbar/avtp/avtp_aaf.hpp"
#include "statusbar/avtp/avtp_crf.hpp"
#include "statusbar/avtp/avtp_stream_common.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <optional>
#include <span>
#include <utility>

namespace {

using namespace statusbar;

constexpr uint32_t RATE = 48000;
constexpr uint16_t CHANNELS = 2;
constexpr uint8_t BIT_DEPTH = 32;
constexpr size_t SAMPLE_SIZE = 4;
/// Of each channel, in what is sent. As Milan has it, that is 125 us' worth.
constexpr uint16_t SAMPLES = 6;
constexpr uint16_t CLOCK_INTERVAL = 96;
constexpr uint64_t HALF_SAMPLE = 1'000'000'000 / RATE / 2;
/// How many samples may be made or played at once, for a thread that has been kept from running.
/// Beyond that it is time that has jumped, and this goes on from there.
constexpr int64_t MOST_DUE = RATE / 10;
/// What there is room for if talkers' offsets are more than this one's.
constexpr size_t LEAST_KEPT = 1024;
/// Milliseconds after which a stream that nothing comes of has stopped. Of those that go by between
/// ticks only a few count, as if there are more then nothing here has run, what receives included.
constexpr int64_t SILENCE = 100;
constexpr int64_t MOST_COUNTED = 5;

static_assert(STREAM_AUDIO_SIZE == avtp::AafPdu::HEADER_LENGTH + SAMPLES * CHANNELS * SAMPLE_SIZE);
static_assert(STREAM_CLOCK_SIZE == avtp::CrfPdu::HEADER_LENGTH + avtp::CrfPdu::TIMESTAMP_SIZE);
static_assert(CLOCK_INTERVAL % SAMPLES == 0);

/// An input or output, which has no stream while its ID is zero.
struct Stream
{
    uint64_t id{0};
    uint8_t sequence{0};  ///< the last that came, or the next to send
    bool is_reset{false};
    bool is_heard{false};  ///< since the last tick
    int64_t silent_for{0};
    stream_state state{};

    /// Starts or stops it. False if that is nothing new.
    auto run(bool const is_running) -> bool
    {
        if (state.is_running == is_running) {
            return false;
        }
        state.is_running = is_running;
        ++(is_running ? state.starts : state.stops);
        return true;
    }

    /// Notes a frame of the kind that was expected.
    template <typename Pdu>
    void hear(Pdu const& pdu)
    {
        uint8_t const number = pdu.get_sequence_num();
        if (!run(true)) {
            state.gaps += number != static_cast<uint8_t>(sequence + 1) ? 1 : 0;
            state.resets += pdu.mr() != is_reset ? 1 : 0;
        }
        state.uncertain += pdu.tu() ? 1 : 0;
        sequence = number;
        is_reset = pdu.mr();
        is_heard = true;
    }
};

auto to_stream_id(uint64_t const id) -> tsn::StreamId
{
    tsn::StreamId result;
    result.from_uint64(id);
    return result;
}

class Streams
{
  public:
    Streams(uint32_t const offset, uint32_t const lead, bool const is_tone)
        : offset_{offset}
        , lead_{lead}
        , is_tone_{is_tone}
        , playout_{LEAST_KEPT, static_cast<uint32_t>(uint64_t{offset} * RATE / 1'000'000'000), CHANNELS, SAMPLE_SIZE}
    {
        media_clock_follow_ptp(&clock_, RATE);
    }

    void listen(stream_kind const kind, uint64_t const id)
    {
        auto& input = inputs_[kind];
        if (id == input.id) {
            return;
        }
        (void)input.run(false);
        input.id = id;
        if (kind == STREAM_AUDIO) {
            expected_.reset();
        } else if (id == 0 && clock_.period != 0) {
            media_clock_follow_ptp(&clock_, RATE);
            begin_again();
        }
    }

    void talk(stream_kind const kind, uint64_t const id)
    {
        outputs_[kind].id = id;
        (void)outputs_[kind].run(id != 0);
    }

    void receive(std::span<uint8_t const> const frame, size_t const whole, uint64_t const now)
    {
        auto const audio = avtp::aaf_parse_header(frame);
        auto const clock = avtp::crf_parse_header(frame);
        if (!audio && !clock) {
            return;
        }
        auto const id = (audio ? audio->stream_id() : clock->stream_id()).to_uint64();
        for (size_t kind = 0; kind < STREAM_KINDS; ++kind) {
            auto& input = inputs_[kind];
            if (id == 0 || id != input.id) {
                continue;
            }
            ++input.state.frames;
            bool const is_taken = frame.size() == whole &&
                (kind == STREAM_AUDIO ? audio && receive_audio(*audio, frame, now) : clock && receive_clock(*clock, frame));
            input.state.unsupported += is_taken ? 0 : 1;
        }
    }

    void tick(uint64_t const now, int64_t const uptime, bool const is_certain)
    {
        int64_t const passed = std::min(uptime - last_uptime_, MOST_COUNTED);
        last_uptime_ = uptime;
        for (auto& input : inputs_) {
            input.silent_for = std::exchange(input.is_heard, false) ? 0 : input.silent_for + passed;
            if (input.silent_for > SILENCE && input.run(false)) {
                ++input.state.interruptions;
            }
        }

        uint64_t const end = media_clock_index(&clock_, now) + 1;
        uint64_t const sent_end = media_clock_index(&clock_, now + lead_) + 1;
        if (is_new_ || std::abs(static_cast<int64_t>(end - playout_.next())) > MOST_DUE) {
            is_new_ = false;
            playout_.restart(end);
            next_sent_ = (sent_end / SAMPLES + 1) * SAMPLES;
        }
        // time may go back a little when gPTP corrects it, and then nothing is due
        while (playout_.next() < end) {
            std::array<Sample, CHANNELS> samples;
            playout_.take(samples);
            player_write(samples.data(), samples.size());
        }
        for (; next_sent_ + SAMPLES <= sent_end; next_sent_ += SAMPLES) {
            send(next_sent_, is_certain);
        }
    }

    [[nodiscard]] auto input(stream_kind const kind) const -> stream_state
    {
        auto state = inputs_[kind].state;
        if (kind == STREAM_AUDIO) {
            state.late = playout_.late;
            state.early = playout_.early;
        }
        return state;
    }

    [[nodiscard]] auto output(stream_kind const kind) const -> stream_state { return outputs_[kind].state; }

  private:
    /// Goes on from whatever sample it now is.
    void begin_again()
    {
        is_new_ = true;
        expected_.reset();
    }

    /// These are false for what is not in the one format that the input has.
    auto receive_audio(avtp::AafPdu const& pdu, std::span<uint8_t const> const frame, uint64_t const now) -> bool
    {
        auto const payload = avtp::aaf_get_audio_payload(pdu, frame);
        if (pdu.get_format() != avtp::AafFormat::int_32bit || pdu.nsr() != avtp::AafSampleRate::rate_48_khz ||
            pdu.channels_per_frame() != CHANNELS || payload.empty() || payload.size() % (CHANNELS * SAMPLE_SIZE) != 0 ||
            !pdu.tv()) {
            return false;
        }
        inputs_[STREAM_AUDIO].hear(pdu);
        uint64_t const index = place(avtp::reconstruct_avtp_timestamp(pdu.get_avtp_timestamp(), now));
        playout_.keep(index, payload);
        expected_ = index + payload.size() / (CHANNELS * SAMPLE_SIZE);
        return true;
    }

    /// Which sample one is that is to be played at `time`. A talker by the same clock may still have
    /// it halfway between two of ours, so what follows from the last is preferred.
    [[nodiscard]] auto place(uint64_t const time) const -> uint64_t
    {
        uint64_t const nearest = media_clock_index(&clock_, time + HALF_SAMPLE);
        if (!expected_) {
            return nearest;
        }
        auto const on = static_cast<int64_t>(nearest - *expected_);
        // whole frames may have been lost
        int64_t const lost = std::lround(static_cast<double>(on) / SAMPLES) * SAMPLES;
        return std::abs(on) < MOST_DUE && std::abs(on - lost) <= 1 ? *expected_ + lost : nearest;
    }

    auto receive_clock(avtp::CrfPdu const& pdu, std::span<uint8_t const> const frame) -> bool
    {
        auto const times = avtp::crf_get_timestamp_data(frame);
        if (!pdu.is_audio_sample_type() || pdu.base_frequency() != RATE ||
            pdu.pull() != static_cast<uint8_t>(avtp::CrfPull::multiply_1_0) || pdu.timestamp_interval() == 0 ||
            times.empty()) {
            return false;
        }
        inputs_[STREAM_CLOCK].hear(pdu);
        for (size_t i = 0; i < pdu.timestamp_count(); ++i) {
            auto const time = avtp::crf_get_timestamp(times, i);
            if (time && !media_clock_follow_crf(&clock_, *time, pdu.timestamp_interval())) {
                begin_again();
            }
        }
        return true;
    }

    /// Sends the samples from `index` on, and when that one was if a clock's listeners are told.
    void send(uint64_t const index, bool const is_certain)
    {
        uint64_t const time = media_clock_time(&clock_, index) + offset_;
        // when the last of them is
        uint64_t const launch = lead_ == 0 ? 0 : media_clock_time(&clock_, index + SAMPLES - 1);
        if (auto& output = outputs_[STREAM_AUDIO]; output.id != 0) {
            avtp::AafPdu pdu;
            pdu.init(to_stream_id(output.id), avtp::AafFormat::int_32bit, avtp::AafSampleRate::rate_48_khz, CHANNELS, BIT_DEPTH);
            pdu.set_dimensions(SAMPLES, CHANNELS);
            pdu.set_tv(true);
            pdu.set_avtp_timestamp(static_cast<uint32_t>(time));
            send<STREAM_AUDIO_SIZE>(STREAM_AUDIO, pdu, is_certain, launch, [&](std::span<uint8_t> const payload) {
                (is_tone_ ? make_tone : make_ramp)(index, CHANNELS, payload, SAMPLE_SIZE);
            });
        }
        if (auto& output = outputs_[STREAM_CLOCK]; output.id != 0 && index % CLOCK_INTERVAL == 0) {
            avtp::CrfPdu pdu;
            pdu.init_audio_sample(to_stream_id(output.id), RATE, avtp::CrfPull::multiply_1_0, CLOCK_INTERVAL, 1);
            send<STREAM_CLOCK_SIZE>(STREAM_CLOCK, pdu, is_certain, launch, [&](std::span<uint8_t> const payload) {
                (void)avtp::crf_set_timestamp(payload, 0, time);
            });
        }
    }

    template <size_t SIZE, typename Pdu, typename Fill>
    void send(stream_kind const kind, Pdu& pdu, bool const is_certain, uint64_t const launch, Fill const fill)
    {
        auto& output = outputs_[kind];
        pdu.set_sequence_num(output.sequence++);
        pdu.set_tu(!is_certain);
        std::array<uint8_t, SIZE> frame;
        std::memcpy(frame.data(), &pdu, sizeof(pdu));
        fill(std::span{frame}.subspan(sizeof(pdu)));
        ++output.state.frames;
        streams_send(kind, frame.data(), frame.size(), launch);
    }

    uint32_t offset_;
    uint32_t lead_;
    bool is_tone_;
    media_clock clock_{};
    std::array<Stream, STREAM_KINDS> inputs_{};
    std::array<Stream, STREAM_KINDS> outputs_{};
    /// What is played, by the sample that it is to be played as.
    Playout playout_;
    std::optional<uint64_t> expected_;  ///< the first sample of the next frame that comes
    int64_t last_uptime_{0};
    uint64_t next_sent_{0};             ///< the first of the next to send
    bool is_new_{true};                 ///< the clock, so there is no going on from the last sample
};

std::optional<Streams> streams;

}  // namespace

void streams_start(uint32_t const offset, uint32_t const lead, bool const is_tone)
{
    streams.emplace(offset, lead, is_tone);
}

void streams_listen(stream_kind const kind, uint64_t const id)
{
    streams->listen(kind, id);
}

void streams_talk(stream_kind const kind, uint64_t const id)
{
    streams->talk(kind, id);
}

void streams_receive(uint8_t const* const avtp, size_t const len, size_t const whole, uint64_t const now)
{
    streams->receive({avtp, len}, whole, now);
}

void streams_tick(uint64_t const now, int64_t const uptime, bool const is_certain)
{
    streams->tick(now, uptime, is_certain);
}

stream_state streams_get_input(stream_kind const kind)
{
    return streams->input(kind);
}

stream_state streams_get_output(stream_kind const kind)
{
    return streams->output(kind);
}
