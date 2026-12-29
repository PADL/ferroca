#include "audio.hpp"

#include <algorithm>
#include <array>
#include <bit>
#include <cmath>
#include <numbers>
#include <numeric>

namespace {

constexpr uint32_t TONE_RATE = 96000;

/// One cycle of 1 kHz.
auto const TONE = [] {
    std::array<Sample, TONE_RATE / 1000> tone{};
    for (size_t i = 0; i < tone.size(); ++i) {
        double const phase = 2 * std::numbers::pi * static_cast<double>(i) / static_cast<double>(tone.size());
        tone[i] = static_cast<Sample>(std::lround(std::sin(phase) * 0.1 * 0x7FFFFF) * 256);
    }
    return tone;
}();

/// How much a gain can change by from one frame to the next: 10 ms from silence to 0 dB, at 48 kHz.
constexpr float STEP = 1.0F / 480;
/// The least that is too loud for a sample.
constexpr float FULL_SCALE = 2147483648.0F;

}  // namespace

void make_ramp(uint64_t const index, std::span<Sample> const frame) noexcept
{
    for (uint32_t channel = 0; channel < frame.size(); ++channel) {
        frame[channel] = static_cast<Sample>((static_cast<uint32_t>(index << 4U) | (channel & 0xFU)) << 8U);
    }
}

void make_tone(uint64_t const index, uint32_t const rate, std::span<Sample> const frame) noexcept
{
    std::ranges::fill(frame, TONE[index * (TONE_RATE / rate) % TONE.size()]);
}

void put_frame(std::span<Sample const> const frame, std::span<uint8_t> out, size_t const wire_bytes) noexcept
{
    for (Sample const sample : frame) {
        for (size_t byte = 0; byte < wire_bytes; ++byte) {
            out[byte] = static_cast<uint8_t>(static_cast<uint32_t>(sample) >> (24U - 8U * byte));
        }
        out = out.subspan(wire_bytes);
    }
}

void Levels::set_gain(size_t const channel, float const db) noexcept
{
    channels_[channel].gain = std::pow(10.0F, db / 20);
}

void Levels::set_mute(size_t const channel, bool const is_muted) noexcept
{
    channels_[channel].is_muted = is_muted;
}

void Levels::take_peaks(std::span<float> const out, float const least_db) noexcept
{
    for (size_t i = 0; i < channels_.size(); ++i) {
        auto const peak = static_cast<float>(channels_[i].peak.exchange(0));
        out[i] = peak > 0 ? std::max(20 * std::log10(peak / FULL_SCALE), least_db) : least_db;
    }
}

void Levels::settle() noexcept
{
    for (auto& channel : channels_) {
        channel.factor = channel.wanted();
    }
}

void Levels::amplify(std::span<Sample> const frame) noexcept
{
    for (size_t i = 0; i < frame.size(); ++i) {
        auto& channel = channels_[i];
        float const wanted = channel.wanted();
        if (float const change = wanted - channel.factor; std::abs(change) <= STEP) {
            channel.factor = wanted;
        } else {
            channel.factor += std::copysign(STEP, change);
        }
        if (channel.factor == 1) {
            continue;  // exactly as it was
        }
        float const sample = static_cast<float>(frame[i]) * channel.factor;
        // the highest is not a float, and the next one up would not fit
        frame[i] = sample >= FULL_SCALE ? INT32_MAX : static_cast<Sample>(std::max(sample, -FULL_SCALE));
    }
}

void Levels::measure(std::span<Sample const> const frame) noexcept
{
    for (size_t i = 0; i < frame.size(); ++i) {
        auto const sample = static_cast<uint32_t>(frame[i]);
        uint32_t const size = frame[i] < 0 ? 0 - sample : sample;
        auto& peak = channels_[i].peak;
        // it may be taken meanwhile
        for (uint32_t highest = peak; size > highest && !peak.compare_exchange_weak(highest, size);) {}
    }
}

Playout::Playout(
    size_t const least, uint32_t const link_offset, uint16_t const channels, size_t const wire_bytes)
    : channels_{channels}
    , stream_channels_{channels}
    , wire_bytes_{wire_bytes}
    , sources_(channels)
    , indices_(std::bit_ceil(std::max(size_t{link_offset} * 2, least)), UINT64_MAX)
    , samples_(indices_.size() * channels)
{
    std::iota(sources_.begin(), sources_.end(), uint16_t{0});
}

void Playout::set_sources(std::span<uint16_t const> const sources) noexcept
{
    std::ranges::copy(sources.first(std::min(sources.size(), sources_.size())), sources_.begin());
}

void Playout::keep(uint64_t index, std::span<uint8_t const> frames) noexcept
{
    size_t const frame_size = stream_channels_ * wire_bytes_;
    size_t const count = frames.size() / frame_size;
    late += index < next_ ? 1 : 0;
    early += index + count > next_ + indices_.size() ? 1 : 0;
    for (; frames.size() >= frame_size; ++index) {
        auto const frame = frames.first(frame_size);
        frames = frames.subspan(frame_size);
        if (index < next_ || index >= next_ + indices_.size()) {
            continue;
        }
        size_t const place = index % indices_.size();
        indices_[place] = index;
        for (size_t channel = 0; channel < channels_; ++channel) {
            uint32_t sample = 0;
            size_t const source = sources_[channel];
            for (size_t byte = 0; source < stream_channels_ && byte < wire_bytes_; ++byte) {
                sample |= uint32_t{frame[source * wire_bytes_ + byte]} << (24U - 8U * byte);
            }
            samples_[place * channels_ + channel] = static_cast<Sample>(sample);
        }
    }
}

void Playout::take(std::span<Sample> const out) noexcept
{
    size_t const place = next_ % indices_.size();
    bool const is_here = indices_[place] == next_;
    ++next_;
    if (is_here) {
        std::ranges::copy(std::span{samples_}.subspan(place * channels_, channels_), out.begin());
    } else {
        std::ranges::fill(out, 0);
    }
}
