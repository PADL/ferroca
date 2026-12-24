#pragma once

/// When each packet is to go, for a transport that can have it wait until then.

#include "padl/mediaclock/mediaclock_ptp_clock.hpp"

#include <cstdint>

constexpr auto CLOCK = *padl::mediaclock::PtpMediaClock::make(48000);
/// Every packet that the output sends has 1 ms of samples, and its timestamps are not offset.
constexpr uint32_t PACKET_FRAMES = 48;

/// By PTP's time, when the last of a packet's samples is, given its RTP timestamp. `about` is within
/// hours of that.
constexpr auto launch_time(uint32_t const timestamp, uint64_t const about) noexcept -> uint64_t
{
    return CLOCK.time_for(CLOCK.index_of_rtp(timestamp, 0, CLOCK.index_at(about)) + PACKET_FRAMES - 1);
}
