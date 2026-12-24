#include "audio.hpp"

#include <algorithm>
#include <array>
#include <bit>
#include <chrono>
#include <cmath>
#include <numbers>
#include <poll.h>
#include <unistd.h>

namespace {

constexpr size_t RATE = 48000;
constexpr size_t WIRE_BYTES = 3;

void put(std::span<uint8_t> const out, uint32_t const sample) noexcept
{
    out[0] = static_cast<uint8_t>(sample >> 16U);
    out[1] = static_cast<uint8_t>(sample >> 8U);
    out[2] = static_cast<uint8_t>(sample);
}

/// One cycle of 1 kHz.
auto const TONE = [] {
    std::array<uint32_t, 48> tone{};
    for (size_t i = 0; i < tone.size(); ++i) {
        double const phase = 2 * std::numbers::pi * static_cast<double>(i) / static_cast<double>(tone.size());
        tone[i] = static_cast<uint32_t>(std::lround(std::sin(phase) * 0.1 * 0x7FFFFF));
    }
    return tone;
}();

template <typename Make>
void make(uint64_t index, uint16_t const channels, std::span<uint8_t> out, Make const make_sample) noexcept
{
    for (; out.size() >= channels * WIRE_BYTES; ++index) {
        for (uint32_t channel = 0; channel < channels; ++channel) {
            put(out.first(WIRE_BYTES), make_sample(index, channel));
            out = out.subspan(WIRE_BYTES);
        }
    }
}

}  // namespace

void make_ramp(uint64_t const index, uint16_t const channels, std::span<uint8_t> const out) noexcept
{
    make(index, channels, out, [](uint64_t const i, uint32_t const channel) {
        return static_cast<uint32_t>(i << 4U) | (channel & 0xFU);
    });
}

void make_tone(uint64_t const index, uint16_t const channels, std::span<uint8_t> const out) noexcept
{
    make(index, channels, out, [](uint64_t const i, uint32_t) { return TONE[i % TONE.size()]; });
}

Playout::Playout(uint32_t const link_offset, uint16_t const channels)
    : channels_{channels}
    , indices_(std::bit_ceil(std::max(size_t{link_offset} * 2, size_t{4096})), UINT64_MAX)
    , samples_(indices_.size() * channels)
{}

void Playout::keep(uint64_t index, std::span<uint8_t const> frames) noexcept
{
    size_t const count = frames.size() / (channels_ * WIRE_BYTES);
    late += index < next_ ? 1 : 0;
    early += index + count > next_ + indices_.size() ? 1 : 0;
    for (; frames.size() >= channels_ * WIRE_BYTES; ++index) {
        auto const frame = frames.first(channels_ * WIRE_BYTES);
        frames = frames.subspan(frame.size());
        if (index < next_ || index >= next_ + indices_.size()) {
            continue;
        }
        size_t const place = index % indices_.size();
        indices_[place] = index;
        for (size_t channel = 0; channel < channels_; ++channel) {
            auto const wire = frame.subspan(channel * WIRE_BYTES, WIRE_BYTES);
            samples_[place * channels_ + channel] =
                static_cast<Sample>(uint32_t{wire[0]} << 24U | uint32_t{wire[1]} << 16U | uint32_t{wire[2]} << 8U);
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

Recorder::Recorder(int const fd, uint16_t const channels)
    : fd_{fd}
    , ring_(RATE * channels)
    , thread_{[this] { run(); }}
{}

Recorder::~Recorder()
{
    is_closing_ = true;
    thread_.join();
    ::close(fd_);
}

auto Recorder::write(std::span<Sample const> const frame) noexcept -> bool
{
    size_t const written = written_.load(std::memory_order_relaxed);
    if (written - read_.load(std::memory_order_acquire) + frame.size() > ring_.size()) {
        return false;
    }
    for (size_t i = 0; i < frame.size(); ++i) {
        ring_[(written + i) % ring_.size()] = frame[i];
    }
    written_.store(written + frame.size(), std::memory_order_release);
    return true;
}

void Recorder::run() noexcept
{
    using namespace std::chrono_literals;
    // no more than a pipe that is ready takes without waiting
    constexpr size_t MOST = 4096;
    size_t offset = 0;  // in bytes, of the sample being written
    for (;;) {
        bool const is_closing = is_closing_;
        size_t const read = read_.load(std::memory_order_relaxed);
        size_t const start = read % ring_.size();
        size_t const count = std::min(written_.load(std::memory_order_acquire) - read, ring_.size() - start);
        if (count == 0) {
            if (is_closing) {
                return;
            }
            std::this_thread::sleep_for(5ms);
            continue;
        }
        pollfd ready{.fd = fd_, .events = POLLOUT, .revents = 0};
        if (::poll(&ready, 1, 100) <= 0) {
            if (is_closing) {
                return;
            }
            continue;
        }
        auto const bytes = std::as_bytes(std::span{ring_}.subspan(start, count)).subspan(offset);
        auto const done = ::write(fd_, bytes.data(), std::min(bytes.size(), MOST));
        if (done < 0) {
            return;  // it fills up, and is counted as not recorded
        }
        offset += static_cast<size_t>(done);
        read_.store(read + offset / sizeof(Sample), std::memory_order_release);
        offset %= sizeof(Sample);
    }
}
