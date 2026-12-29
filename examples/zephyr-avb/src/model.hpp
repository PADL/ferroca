/// The entity's descriptors, by which AVDECC controllers know what it has: an audio unit, whose
/// sampling rate is that of the device's own clock, and streams, each of which has a format.

#pragma once

#include "streams.h"

#include "statusbar/atdecc/atdecc_aem_descriptor.hpp"

#include <cstdint>
#include <string_view>
#include <vector>

/// The control that has the entity identify itself, and how long it then does, in microseconds, which
/// is as long as `../../zephyr/port/src/controls.rs` has it.
constexpr uint16_t MODEL_IDENTIFY = 0;
constexpr uint32_t MODEL_IDENTIFYING_US = 5'000'000;

/// What ADP says of it too.
auto describe_entity(statusbar::ieee::Eui48 const& mac, std::string_view name) -> statusbar::atdecc::aem::DescriptorEntity;

/// Every descriptor, as statusbar's DescriptorStorage has them.
auto make_model(statusbar::atdecc::aem::DescriptorEntity const& entity, statusbar::ieee::Eui48 const& mac) -> std::vector<uint8_t>;

/// The format of a stream of sound that has this many samples in a second, of each of its channels.
auto sound_format(uint32_t rate, uint16_t channels = STREAM_CHANNELS) -> uint64_t;

/// How many channels there are in a stream with a format, which is none if it is a clock's.
auto channel_count(uint64_t format) -> uint16_t;

/// How many samples in a second there are in a stream with a format, or in its clock.
auto sampling_rate(uint64_t format) -> uint32_t;
