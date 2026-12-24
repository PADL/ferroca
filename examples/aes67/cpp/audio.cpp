#include "audio.hpp"

#include <algorithm>
#include <array>
#include <bit>
#include <cmath>
#include <numbers>

namespace {

void put(std::span<uint8_t> const out, uint32_t const sample) noexcept
{
    out[0] = static_cast<uint8_t>(sample >> 16U);
    out[1] = static_cast<uint8_t>(sample >> 8U);
    out[2] = static_cast<uint8_t>(sample);
    std::ranges::fill(out.subspan(3), 0);
}

constexpr uint32_t TONE_RATE = 96000;

/// One cycle of 1 kHz.
auto const TONE = [] {
    std::array<uint32_t, TONE_RATE / 1000> tone{};
    for (size_t i = 0; i < tone.size(); ++i) {
        double const phase = 2 * std::numbers::pi * static_cast<double>(i) / static_cast<double>(tone.size());
        tone[i] = static_cast<uint32_t>(std::lround(std::sin(phase) * 0.1 * 0x7FFFFF));
    }
    return tone;
}();

template <typename Make>
void make(uint64_t index, uint16_t const channels, std::span<uint8_t> out, size_t const wire_bytes,
          Make const make_sample) noexcept
{
    for (; out.size() >= channels * wire_bytes; ++index) {
        for (uint32_t channel = 0; channel < channels; ++channel) {
            put(out.first(wire_bytes), make_sample(index, channel));
            out = out.subspan(wire_bytes);
        }
    }
}

}  // namespace

void make_ramp(
    uint64_t const index, uint16_t const channels, std::span<uint8_t> const out, size_t const wire_bytes) noexcept
{
    make(index, channels, out, wire_bytes, [](uint64_t const i, uint32_t const channel) {
        return static_cast<uint32_t>(i << 4U) | (channel & 0xFU);
    });
}

void make_tone(uint64_t const index, uint32_t const rate, uint16_t const channels, std::span<uint8_t> const out,
               size_t const wire_bytes) noexcept
{
    make(index, channels, out, wire_bytes, [step = TONE_RATE / rate](uint64_t const i, uint32_t) {
        return TONE[i * step % TONE.size()];
    });
}

Playout::Playout(
    size_t const least, uint32_t const link_offset, uint16_t const channels, size_t const wire_bytes)
    : channels_{channels}
    , wire_bytes_{wire_bytes}
    , indices_(std::bit_ceil(std::max(size_t{link_offset} * 2, least)), UINT64_MAX)
    , samples_(indices_.size() * channels)
{}

void Playout::keep(uint64_t index, std::span<uint8_t const> frames) noexcept
{
    size_t const count = frames.size() / (channels_ * wire_bytes_);
    late += index < next_ ? 1 : 0;
    early += index + count > next_ + indices_.size() ? 1 : 0;
    for (; frames.size() >= channels_ * wire_bytes_; ++index) {
        auto const frame = frames.first(channels_ * wire_bytes_);
        frames = frames.subspan(frame.size());
        if (index < next_ || index >= next_ + indices_.size()) {
            continue;
        }
        size_t const place = index % indices_.size();
        indices_[place] = index;
        for (size_t channel = 0; channel < channels_; ++channel) {
            uint32_t sample = 0;
            for (size_t byte = 0; byte < wire_bytes_; ++byte) {
                sample |= uint32_t{frame[channel * wire_bytes_ + byte]} << (24U - 8U * byte);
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
