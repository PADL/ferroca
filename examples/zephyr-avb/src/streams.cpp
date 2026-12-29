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

constexpr uint16_t CHANNELS = STREAM_CHANNELS;
constexpr uint8_t BIT_DEPTH = 32;
constexpr size_t SAMPLE_SIZE = 4;
/// Of a CRF stream, as Milan has it: how many samples in a second its clock has, and between the
/// times.
constexpr uint32_t CLOCK_RATE = 48000;
constexpr uint16_t CLOCK_INTERVAL = 96;
/// Of so many frames of sound, the clock goes by the time of one. Sequence numbers go round in a multiple.
constexpr uint8_t TIMED_FRAMES = 16;
/// The most samples of a channel that a frame has.
constexpr size_t MOST_SAMPLES = STREAM_MOST_RATE / 8000;
/// Milliseconds after which a stream that nothing comes of has stopped. Of those that go by between
/// ticks only a few count, as if there are more then nothing here has run, what receives included.
constexpr int64_t SILENCE = 100;
constexpr int64_t MOST_COUNTED = 5;

static_assert(STREAM_AUDIO_SIZE(8000) == avtp::AafPdu::HEADER_LENGTH + CHANNELS * SAMPLE_SIZE);
static_assert(STREAM_CLOCK_SIZE == avtp::CrfPdu::HEADER_LENGTH + avtp::CrfPdu::TIMESTAMP_SIZE);
static_assert(STREAM_CLOCK_SIZE <= STREAM_MOST_SIZE);

/// An input or output, which has no stream while its ID is zero.
struct Stream
{
    uint64_t id{0};
    uint32_t rate{STREAM_FIRST_RATE};  ///< of its samples, or its clock's
    uint16_t channels{CHANNELS};  ///< if it is of sound
    uint32_t offset{0};  ///< from when its samples are made to when they are to be played, if it is sent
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
    Streams(uint32_t const offset, uint32_t const lead, uint32_t const play_lead, bool const is_tone)
        : lead_{lead}
        , play_lead_{play_lead}
        , is_tone_{is_tone}
        , playout_{STREAM_LEAST_KEPT, static_cast<uint32_t>(uint64_t{offset} * STREAM_MOST_RATE / 1'000'000'000), CHANNELS,
              SAMPLE_SIZE}
    {
        sources_.fill(STREAM_NO_CHANNEL);
        for (auto& output : outputs_) {
            output.offset = offset;
        }
        set_rate(STREAM_FIRST_RATE);
    }

    void set_rate(uint32_t const rate)
    {
        rate_ = rate;
        samples_ = static_cast<uint16_t>(rate / 8000);
        // a CRF stream has it again from its next time on
        media_clock_follow_ptp(&clock_, rate);
        begin_again();
        // which only the new rate can be heard at
        (void)inputs_[STREAM_AUDIO].run(false);
        run_output(STREAM_AUDIO);
    }

    void listen(stream_kind const kind, uint64_t const id, uint32_t const rate, uint16_t const channels)
    {
        auto& input = inputs_[kind];
        if (id == input.id && rate == input.rate && channels == input.channels) {
            return;
        }
        (void)input.run(false);
        input.id = id;
        input.rate = rate;
        input.channels = channels;
        if (kind == STREAM_AUDIO) {
            expected_.reset();
        }
        if (id == 0 && kind == clock_input()) {
            follow_ptp();
        }
    }

    void set_sources(std::span<uint16_t const, CHANNELS> const sources) { std::ranges::copy(sources, sources_.begin()); }

    void use_clock(stream_clock const source)
    {
        if (source_ != source) {
            source_ = source;
            follow_ptp();
        }
    }

    [[nodiscard]] auto position(uint64_t const now, double& fraction, uint64_t& next) const -> uint64_t
    {
        next = playout_.next();
        return media_clock_position(&clock_, now, &fraction);
    }

    void talk(stream_kind const kind, uint64_t const id, uint32_t const rate)
    {
        outputs_[kind].id = id;
        outputs_[kind].rate = rate;
        run_output(kind);
    }

    void set_offset(stream_kind const kind, uint32_t const offset) { outputs_[kind].offset = offset; }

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

        uint64_t const end = media_clock_index(&clock_, now + play_lead_) + 1;
        uint64_t const sent_end = media_clock_index(&clock_, now + lead_) + 1;
        if (is_new_ || std::abs(static_cast<int64_t>(end - playout_.next())) > most_due()) {
            is_new_ = false;
            playout_.restart(end);
            next_sent_ = (sent_end / samples_ + 1) * samples_;
        }
        // time may go back a little when gPTP corrects it, and then nothing is due
        while (playout_.next() < end) {
            std::array<Sample, CHANNELS> samples;
            playout_.take(samples);
            player_write(samples.data(), samples.size());
        }
        for (; next_sent_ + samples_ <= sent_end; next_sent_ += samples_) {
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
    /// How many samples may be made or played at once, for a thread that has been kept from
    /// running: 100 ms. Beyond that it is time that has jumped, and this goes on from there.
    [[nodiscard]] auto most_due() const -> int64_t { return rate_ / 10; }

    void run_output(stream_kind const kind)
    {
        auto& output = outputs_[kind];
        (void)output.run(output.id != 0 && (kind == STREAM_CLOCK || output.rate == rate_));
    }

    /// Which input the clock is to come from, if any.
    [[nodiscard]] auto clock_input() const -> std::optional<stream_kind>
    {
        switch (source_) {
            case STREAM_CLOCK_CRF:
                return STREAM_CLOCK;
            case STREAM_CLOCK_SOUND:
                return STREAM_AUDIO;
            default:
                return std::nullopt;
        }
    }

    /// Goes back to gPTP's own clock, if it is a stream's that samples are counted by.
    void follow_ptp()
    {
        if (clock_.period != 0) {
            media_clock_follow_ptp(&clock_, rate_);
            begin_again();
        }
    }

    /// Counts samples by a stream's timestamps, of which this is that of `interval` samples after the last.
    void follow(uint64_t const time, uint32_t const interval)
    {
        if (!media_clock_follow_crf(&clock_, time, interval)) {
            begin_again();
        }
    }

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
        auto& input = inputs_[STREAM_AUDIO];
        if (pdu.get_format() != avtp::AafFormat::int_32bit || avtp::aaf_sample_rate_hz(pdu.nsr()) != input.rate ||
            input.channels == 0 || pdu.channels_per_frame() != input.channels || payload.empty() ||
            payload.size() % (input.channels * SAMPLE_SIZE) != 0 ||
            payload.size() > MOST_SAMPLES * input.channels * SAMPLE_SIZE || !pdu.tv()) {
            return false;
        }
        if (input.rate != rate_) {
            return true;  // it is what was expected, but cannot be played
        }
        input.hear(pdu);
        uint64_t const time = avtp::reconstruct_avtp_timestamp(pdu.get_avtp_timestamp(), now);
        size_t const samples = payload.size() / (input.channels * SAMPLE_SIZE);
        // as often as a CRF stream has them, which is what media_clock.c is tuned for
        if (source_ == STREAM_CLOCK_SOUND && pdu.get_sequence_num() % TIMED_FRAMES == 0) {
            follow(time, static_cast<uint32_t>(samples * TIMED_FRAMES));
        }
        uint64_t const index = place(time);
        std::array<uint8_t, MOST_SAMPLES * CHANNELS * SAMPLE_SIZE> played{};
        for (size_t place = 0; place < samples * CHANNELS; ++place) {
            size_t const channel = sources_[place % CHANNELS];
            if (channel >= input.channels) {
                continue;  // it is silent
            }
            auto const from = payload.subspan((place / CHANNELS * input.channels + channel) * SAMPLE_SIZE, SAMPLE_SIZE);
            std::ranges::copy(from, played.begin() + place * SAMPLE_SIZE);
        }
        playout_.keep(index, std::span{played}.first(samples * CHANNELS * SAMPLE_SIZE));
        expected_ = index + samples;
        return true;
    }

    /// Which sample one is that is to be played at `time`. A talker by the same clock may still have
    /// it halfway between two of ours, so what follows from the last is preferred.
    [[nodiscard]] auto place(uint64_t const time) const -> uint64_t
    {
        uint64_t const nearest = media_clock_index(&clock_, time + 1'000'000'000 / rate_ / 2);
        if (!expected_) {
            return nearest;
        }
        auto const on = static_cast<int64_t>(nearest - *expected_);
        // whole frames may have been lost
        int64_t const lost = std::lround(static_cast<double>(on) / samples_) * samples_;
        return std::abs(on) < most_due() && std::abs(on - lost) <= 1 ? *expected_ + lost : nearest;
    }

    auto receive_clock(avtp::CrfPdu const& pdu, std::span<uint8_t const> const frame) -> bool
    {
        auto const times = avtp::crf_get_timestamp_data(frame);
        if (!pdu.is_audio_sample_type() || pdu.base_frequency() != CLOCK_RATE ||
            pdu.pull() != static_cast<uint8_t>(avtp::CrfPull::multiply_1_0) || pdu.timestamp_interval() == 0 ||
            times.empty()) {
            return false;
        }
        inputs_[STREAM_CLOCK].hear(pdu);
        if (source_ != STREAM_CLOCK_CRF) {
            return true;
        }
        for (size_t i = 0; i < pdu.timestamp_count(); ++i) {
            auto const time = avtp::crf_get_timestamp(times, i);
            if (time) {
                follow(*time, pdu.timestamp_interval() * (rate_ / CLOCK_RATE));
            }
        }
        return true;
    }

    /// Sends the samples from `index` on, and when that one was if a clock's listeners are told.
    void send(uint64_t const index, bool const is_certain)
    {
        uint64_t const time = media_clock_time(&clock_, index);
        // when the last of them is
        uint64_t const launch = lead_ == 0 ? 0 : media_clock_time(&clock_, index + samples_ - 1);
        if (auto& output = outputs_[STREAM_AUDIO]; output.state.is_running) {
            avtp::AafPdu pdu;
            pdu.init(to_stream_id(output.id), avtp::AafFormat::int_32bit, *avtp::aaf_sample_rate_from_hz(rate_), CHANNELS, BIT_DEPTH);
            pdu.set_dimensions(samples_, CHANNELS);
            pdu.set_tv(true);
            pdu.set_avtp_timestamp(static_cast<uint32_t>(time + output.offset));
            send(STREAM_AUDIO, STREAM_AUDIO_SIZE(rate_), pdu, is_certain, launch, [&](std::span<uint8_t> const payload) {
                std::array<Sample, CHANNELS> frame;
                for (size_t i = 0; i < samples_; ++i) {
                    if (is_tone_) {
                        make_tone(index + i, rate_, frame);
                    } else {
                        make_ramp(index + i, frame);
                    }
                    put_frame(frame, payload.subspan(i * CHANNELS * SAMPLE_SIZE), SAMPLE_SIZE);
                }
            });
        }
        if (auto& output = outputs_[STREAM_CLOCK]; output.state.is_running && index % (CLOCK_INTERVAL * (rate_ / CLOCK_RATE)) == 0) {
            avtp::CrfPdu pdu;
            pdu.init_audio_sample(to_stream_id(output.id), CLOCK_RATE, avtp::CrfPull::multiply_1_0, CLOCK_INTERVAL, 1);
            send(STREAM_CLOCK, STREAM_CLOCK_SIZE, pdu, is_certain, launch, [&](std::span<uint8_t> const payload) {
                (void)avtp::crf_set_timestamp(payload, 0, time + output.offset);
            });
        }
    }

    template <typename Pdu, typename Fill>
    void send(stream_kind const kind, size_t const size, Pdu& pdu, bool const is_certain, uint64_t const launch, Fill const fill)
    {
        auto& output = outputs_[kind];
        pdu.set_sequence_num(output.sequence++);
        pdu.set_tu(!is_certain);
        std::array<uint8_t, STREAM_MOST_SIZE> buffer;
        auto const frame = std::span{buffer}.first(size);
        std::memcpy(frame.data(), &pdu, sizeof(pdu));
        fill(frame.subspan(sizeof(pdu)));
        ++output.state.frames;
        output.state.uncertain += is_certain ? 0 : 1;
        streams_send(kind, frame.data(), frame.size(), launch);
    }

    uint32_t lead_;
    uint32_t play_lead_;
    bool is_tone_;
    uint32_t rate_{};
    uint16_t samples_{};  ///< of each channel, in a frame: as Milan has it, 125 us' worth
    media_clock clock_{};
    stream_clock source_{STREAM_CLOCK_CRF};
    std::array<Stream, STREAM_KINDS> inputs_{};
    std::array<Stream, STREAM_KINDS> outputs_{};
    std::array<uint16_t, CHANNELS> sources_{};  ///< which of the stream's channels each that is played is
    /// What is played, by the sample that it is to be played as.
    Playout playout_;
    std::optional<uint64_t> expected_;  ///< the first sample of the next frame that comes
    int64_t last_uptime_{0};
    uint64_t next_sent_{0};             ///< the first of the next to send
    bool is_new_{true};                 ///< the clock, so there is no going on from the last sample
};

std::optional<Streams> streams;

}  // namespace

void streams_start(uint32_t const offset, uint32_t const lead, uint32_t const play_lead, bool const is_tone)
{
    streams.emplace(offset, lead, play_lead, is_tone);
}

void streams_set_offset(stream_kind const kind, uint32_t const offset)
{
    streams->set_offset(kind, offset);
}

void streams_set_rate(uint32_t const rate)
{
    streams->set_rate(rate);
}

void streams_listen(stream_kind const kind, uint64_t const id, uint32_t const rate, uint16_t const channels)
{
    streams->listen(kind, id, rate, channels);
}

void streams_set_sources(uint16_t const sources[STREAM_CHANNELS])
{
    streams->set_sources(std::span<uint16_t const, STREAM_CHANNELS>{sources, STREAM_CHANNELS});
}

void streams_use_clock(stream_clock const clock)
{
    streams->use_clock(clock);
}

uint64_t streams_position(uint64_t const now, double* const fraction, uint64_t* const next)
{
    return streams->position(now, *fraction, *next);
}

void streams_talk(stream_kind const kind, uint64_t const id, uint32_t const rate)
{
    streams->talk(kind, id, rate);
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
