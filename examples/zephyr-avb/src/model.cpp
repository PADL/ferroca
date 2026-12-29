#include "model.hpp"

#include "avb.h"
#include "streams.h"

#include "statusbar/atdecc/atdecc_adp.hpp"
#include "statusbar/atdecc/atdecc_aem_control_types.hpp"
#include "statusbar/atdecc/atdecc_aem_control_values.hpp"
#include "statusbar/avtp/avtp_aaf.hpp"
#include "statusbar/avtp/avtp_stream_format.hpp"
#include "statusbar/buffer/span_utils.hpp"
#include "statusbar/nanoavb/nanoavb_aem_blob_writer.hpp"

#include <algorithm>
#include <array>
#include <bit>
#include <cstdio>
#include <span>
#include <utility>

#include <zephyr/sys/util.h>

namespace {

using namespace statusbar;
using namespace statusbar::atdecc;
using namespace statusbar::atdecc::aem;
using ieee::Eui48;
using ieee::Eui64;

/// Which model this is, so that controllers can keep what they have read of one for the next. It
/// begins with PADL's code, so a device of your own needs another, as does any change to what is
/// here.
constexpr uint64_t MODEL = 0x0ae9'1bfe'0000'0305;
constexpr uint16_t CHANNELS = STREAM_CHANNELS;
/// Those of a stream that an input has to be able to take, by Milan v1.3 Section 6.5.
constexpr std::array<uint16_t, 5> INPUT_CHANNELS{1, 2, 4, 6, STREAM_MOST_CHANNELS};
constexpr std::array<uint16_t, 1> OUTPUT_CHANNELS{CHANNELS};
/// How long an input can keep samples for, in nanoseconds, at either rate.
constexpr uint32_t INPUT_BUFFER = uint64_t{STREAM_LEAST_KEPT} * 1'000'000'000 / STREAM_MOST_RATE;
constexpr uint8_t BIT_DEPTH = 32;
constexpr std::array<uint32_t, 2> RATES{STREAM_FIRST_RATE, STREAM_MOST_RATE};
/// CRF as Milan has it: a time for every 96th sample of a 48 kHz clock's, one to a frame.
constexpr uint64_t CLOCK_FORMAT = 0x0410'6001'0000'bb80;
constexpr uint16_t NO_TEXT = 0xffff;
constexpr uint8_t WORST_PRIORITY = 255;

static_assert(STREAM_AUDIO_SIZE(8000) == avtp::AafPdu::HEADER_LENGTH + CHANNELS * BIT_DEPTH / 8);

auto to_eui64(uint64_t const value) -> Eui64
{
    Eui64 result;
    result.from_uint64(value);
    return result;
}

class Model
{
  public:
    template <typename Descriptor>
    void add(Descriptor const& descriptor)
    {
        writer_.add(0, descriptor.descriptor_type.get(), descriptor.descriptor_index.get(), wire_span(descriptor));
    }

    void add_streams(uint16_t const type, std::string_view const sound, std::string_view const clock)
    {
        DescriptorStream stream{};
        stream.descriptor_type = type;
        stream.localized_description = NO_TEXT;
        stream.stream_flags = STREAM_FLAG_CLASS_A;
        bool const is_input = type == DESCRIPTOR_STREAM_INPUT;
        stream.buffer_length = is_input ? std::max(INPUT_BUFFER, AVB_PRESENTATION_OFFSET) : AVB_PRESENTATION_OFFSET;
        stream.descriptor_index = STREAM_AUDIO;
        stream.object_name.assign(sound);
        stream.current_format = to_eui64(sound_format(STREAM_FIRST_RATE));
        for (uint32_t const rate : RATES) {
            for (uint16_t const channels : is_input ? std::span<uint16_t const>{INPUT_CHANNELS} : OUTPUT_CHANNELS) {
                (void)stream.push_stream_format(to_eui64(sound_format(rate, channels)));
            }
        }
        add(stream);

        stream.descriptor_index = STREAM_CLOCK;
        stream.object_name.assign(clock);
        if (is_input) {
            stream.stream_flags = STREAM_FLAG_CLASS_A | STREAM_FLAG_CLOCK_SYNC_SOURCE;
        }
        stream.current_format = to_eui64(CLOCK_FORMAT);
        stream.number_of_formats = 0;
        (void)stream.push_stream_format(to_eui64(CLOCK_FORMAT));
        add(stream);
    }

    /// The audio unit's channels one way, each in a cluster to itself. Which of the stream's each input
    /// is, controllers choose, as Milan v1.3 Section 5.3.3.7 has it. An output's are in order.
    void add_port(uint16_t const type, uint16_t const base_cluster, std::string_view const name)
    {
        bool const is_mapped_here = type == DESCRIPTOR_STREAM_PORT_OUTPUT;
        DescriptorStreamPort port{};
        port.descriptor_type = type;
        port.number_of_clusters = CHANNELS;
        port.base_cluster = base_cluster;
        port.number_of_maps = is_mapped_here ? 1 : 0;
        add(port);

        DescriptorAudioMap map{};
        for (uint16_t channel = 0; channel < CHANNELS; ++channel) {
            DescriptorAudioCluster cluster{};
            cluster.descriptor_index = static_cast<uint16_t>(base_cluster + channel);
            std::array<char, 16> text{};
            (void)std::snprintf(text.data(), text.size(), "%.*s %u", static_cast<int>(name.size()), name.data(), channel + 1U);
            cluster.object_name.assign(text.data());
            cluster.localized_description = NO_TEXT;
            cluster.signal_source = {.signal_type = DESCRIPTOR_INVALID, .signal_index = 0, .signal_output = 0};
            cluster.channel_count = 1;
            cluster.format = AUDIO_CLUSTER_FORMAT_MBLA;
            add(cluster);
            (void)map.push_mapping({
                .mapping_stream_index = STREAM_AUDIO,
                .mapping_stream_channel = channel,
                .mapping_cluster_offset = channel,
                .mapping_cluster_channel = 0,
            });
        }
        if (is_mapped_here) {
            add(map);
        }
    }

    void add_clock_source(stream_clock const index, std::string_view const name, uint16_t const type, Eui64 const& id,
                          uint16_t const place, uint16_t const place_index)
    {
        DescriptorClockSource source{};
        source.descriptor_index = index;
        source.object_name.assign(name);
        source.localized_description = NO_TEXT;
        source.clock_source_type = type;
        source.clock_source_identifier = id;
        source.clock_source_location_type = place;
        source.clock_source_location_index = place_index;
        add(source);
    }

    /// What has the entity identify itself, as Milan v1.3 Section 5.3.12 has it: 255 while it does, or else 0.
    void add_identify()
    {
        LinearValueEntry<uint8_t> value{};
        value.set_maximum(255);
        value.set_step(255);
        value.localized_string = NO_TEXT;
        DescriptorControl control{};
        control.descriptor_index = MODEL_IDENTIFY;
        control.object_name.assign("Identify");
        control.localized_description = NO_TEXT;
        control.control_value_type = CONTROL_LINEAR_UINT8;
        control.control_type = CONTROL_TYPE_IDENTIFY;
        control.reset_time = MODEL_IDENTIFYING_US;
        control.number_of_values = 1;
        control.signal_source = {.signal_type = DESCRIPTOR_INVALID, .signal_index = 0, .signal_output = 0};
        span_store(control.value_details_bytes_mutable(), value);
        writer_.add(0, DESCRIPTOR_CONTROL, MODEL_IDENTIFY, wire_span(control).first(control.wire_size()));
    }

    [[nodiscard]] auto write() const -> std::vector<uint8_t> { return writer_.write(); }

  private:
    nanoavb::AemBlobWriter writer_;
};

}  // namespace

auto describe_entity(Eui48 const& mac, std::string_view const name) -> DescriptorEntity
{
    DescriptorEntity entity{};
    entity.entity_id = mac.to_modified_eui64();
    entity.entity_model_id = to_eui64(MODEL);
    entity.entity_capabilities = entity_capabilities::AEM_SUPPORTED | entity_capabilities::VENDOR_UNIQUE_SUPPORTED |
        entity_capabilities::CLASS_A_SUPPORTED | entity_capabilities::AEM_INTERFACE_INDEX_VALID |
        entity_capabilities::AEM_IDENTIFY_CONTROL_INDEX_VALID |
        (IS_ENABLED(CONFIG_PTP_CLOCK) ? entity_capabilities::GPTP_SUPPORTED : 0U);
    entity.talker_stream_sources = STREAM_KINDS;
    entity.talker_capabilities =
        talker_capabilities::IMPLEMENTED | talker_capabilities::AUDIO_SOURCE | talker_capabilities::MEDIA_CLOCK_SOURCE;
    entity.listener_stream_sinks = STREAM_KINDS;
    entity.listener_capabilities =
        listener_capabilities::IMPLEMENTED | listener_capabilities::AUDIO_SINK | listener_capabilities::MEDIA_CLOCK_SINK;
    entity.entity_name.assign(name);
    // the first and second of the strings
    entity.vendor_name_string = 0;
    entity.model_name_string = 1;
    std::array<char, 17> serial{};
    (void)std::snprintf(serial.data(), serial.size(), "%016llx", static_cast<unsigned long long>(entity.entity_id.to_uint64()));
    entity.serial_number.assign(serial.data());
    entity.configurations_count = 1;
    return entity;
}

auto make_model(DescriptorEntity const& entity, Eui48 const& mac) -> std::vector<uint8_t>
{
    Model model;
    model.add(entity);

    DescriptorConfiguration configuration{};
    configuration.object_name.assign("Default");
    configuration.localized_description = NO_TEXT;
    // which are its own: ports are the audio unit's, for one
    for (auto const [type, count] : std::to_array<std::pair<uint16_t, uint16_t>>({
             {DESCRIPTOR_AUDIO_UNIT, 1},
             {DESCRIPTOR_STREAM_INPUT, STREAM_KINDS},
             {DESCRIPTOR_STREAM_OUTPUT, STREAM_KINDS},
             {DESCRIPTOR_AVB_INTERFACE, 1},
             {DESCRIPTOR_CLOCK_SOURCE, STREAM_CLOCKS},
             {DESCRIPTOR_LOCALE, 1},
             {DESCRIPTOR_CLOCK_DOMAIN, 1},
             {DESCRIPTOR_CONTROL, 1},
         })) {
        (void)configuration.push_descriptor_count({.descriptor_type = type, .count = count});
    }
    model.add(configuration);

    DescriptorAudioUnit unit{};
    unit.object_name.assign("Audio Unit");
    unit.localized_description = NO_TEXT;
    unit.number_of_stream_input_ports = 1;
    unit.number_of_stream_output_ports = 1;
    unit.current_sampling_rate = STREAM_FIRST_RATE;
    for (uint32_t const rate : RATES) {
        (void)unit.push_sampling_rate(rate);
    }
    model.add(unit);

    // as OCA names them
    model.add_streams(DESCRIPTOR_STREAM_INPUT, "Input", "Clock Input");
    model.add_streams(DESCRIPTOR_STREAM_OUTPUT, "Output", "Clock Output");
    model.add_port(DESCRIPTOR_STREAM_PORT_INPUT, 0, "Input");
    model.add_port(DESCRIPTOR_STREAM_PORT_OUTPUT, CHANNELS, "Output");

    DescriptorAvbInterface interface{};
    interface.object_name.assign("Ethernet");
    interface.localized_description = NO_TEXT;
    interface.mac_address = mac;
    interface.interface_flags = static_cast<uint16_t>(
        AVB_INTERFACE_FLAG_SRP_SUPPORTED | (IS_ENABLED(CONFIG_PTP_CLOCK) ? AVB_INTERFACE_FLAG_GPTP_SUPPORTED : 0U));
    interface.clock_identity = entity.entity_id;
    // it cannot be a grandmaster
    interface.priority1 = WORST_PRIORITY;
    interface.clock_class = WORST_PRIORITY;
    interface.offset_scaled_log_variance = uint16_t{0xffff};
    interface.clock_accuracy = uint8_t{0xfe};
    interface.priority2 = WORST_PRIORITY;
    interface.port_number = 1;
    model.add(interface);

    model.add_clock_source(STREAM_CLOCK_GPTP, "gPTP", CLOCK_SOURCE_TYPE_INTERNAL, entity.entity_id, DESCRIPTOR_AVB_INTERFACE, 0);
    model.add_clock_source(STREAM_CLOCK_CRF, "Clock Input", CLOCK_SOURCE_TYPE_INPUT_STREAM, entity.entity_id,
                           DESCRIPTOR_STREAM_INPUT, STREAM_CLOCK);
    model.add_clock_source(STREAM_CLOCK_SOUND, "Input", CLOCK_SOURCE_TYPE_INPUT_STREAM, entity.entity_id,
                           DESCRIPTOR_STREAM_INPUT, STREAM_AUDIO);
    DescriptorClockDomain domain{};
    domain.object_name.assign("Media Clock");
    domain.localized_description = NO_TEXT;
    domain.clock_source_index = STREAM_CLOCK_CRF;
    for (uint16_t source = 0; source < STREAM_CLOCKS; ++source) {
        (void)domain.push_clock_source(source);
    }
    model.add(domain);
    model.add_identify();

    DescriptorLocale locale{};
    locale.locale_identifier.assign("en");
    locale.number_of_strings = 1;
    model.add(locale);
    DescriptorStrings strings{};
    strings.string_0.assign("Example");
    strings.string_1.assign("Milan endpoint");
    model.add(strings);
    return model.write();
}

auto sound_format(uint32_t const rate, uint16_t const channels) -> uint64_t
{
    avtp::AafStreamFormat format{};
    format.subtype = avtp::AvtpSubtype::aaf;
    format.nsr_field = static_cast<uint8_t>(*avtp::aaf_sample_rate_from_hz(rate));
    format.format = static_cast<uint8_t>(avtp::AafFormat::int_32bit);
    format.bit_depth = BIT_DEPTH;
    format.packing = uint32_t{channels} << avtp::AafStreamFormat::CHANNELS_SHIFT |
        rate / 8000 << avtp::AafStreamFormat::SAMPLES_SHIFT;
    return std::bit_cast<ieee::octlet_t>(format).get();
}

auto channel_count(uint64_t const format) -> uint16_t
{
    return avtp::stream_format_bytes(format)[0] == avtp::AvtpSubtype::aaf
        ? avtp::AafStreamFormat::from_u64(format).channels_per_frame()
        : 0;
}

auto sampling_rate(uint64_t const format) -> uint32_t
{
    if (avtp::stream_format_bytes(format)[0] == avtp::AvtpSubtype::aaf) {
        return avtp::aaf_nsr_to_hz(avtp::AafStreamFormat::from_u64(format).nsr());
    }
    return format & 0x1fff'ffff;
}
