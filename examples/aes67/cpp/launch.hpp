#pragma once

/// When each packet is to go, for a transport that can have it wait until then.

#include "padl/aes67/aes67_stream.hpp"
#include "padl/mediaclock/mediaclock_ptp_clock.hpp"

#include <cstdint>

/// By PTP's time, when the last of a packet's samples is, given its RTP timestamp, which is not
/// offset. The format's rate is one that there is such a clock for. `about` is within hours of the
/// answer.
constexpr auto launch_time(
    padl::aes67::StreamFormat const& format, uint32_t const timestamp, uint64_t const about) noexcept -> uint64_t
{
    auto const clock = *padl::mediaclock::PtpMediaClock::make(format.sample_rate);
    return clock.time_for(clock.index_of_rtp(timestamp, 0, clock.index_at(about)) + format.frames_per_packet - 1);
}
