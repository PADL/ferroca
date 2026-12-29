#include "avb.h"

#include "audio.h"
#include "model.hpp"

#include "statusbar/atdecc/atdecc_milan_acmp_sink.hpp"
#include "statusbar/atdecc/atdecc_milan_acmp_talker.hpp"
#include "statusbar/atdecc/atdecc_milan_mvu_stream_input.hpp"
#include "statusbar/avb_entity/avb_entity_entity_counters.hpp"
#include "statusbar/gptp/gptp_messages.hpp"
#include "statusbar/gptp/gptp_slave_port.hpp"
#include "statusbar/gptp/gptp_tlv.hpp"
#include "statusbar/ieee/ieee_protocols.hpp"
#include "statusbar/nanoavb/nanoavb_adp.hpp"
#include "statusbar/nanoavb/nanoavb_aem_descriptor_storage_handler.hpp"
#include "statusbar/nanoavb/nanoavb_dynamic_audio_maps.hpp"
#include "statusbar/nanoavb/nanoavb_entity.hpp"
#include "statusbar/nanoavb/nanoavb_srp.hpp"

#include <algorithm>
#include <array>
#include <chrono>
#include <cstring>
#include <limits>
#include <optional>
#include <random>
#include <span>
#include <string_view>
#include <type_traits>
#include <utility>
#include <vector>

namespace {

using namespace statusbar;
using namespace statusbar::atdecc;
using ieee::Eui48;
using ieee::Eui64;
using sm::TimePoint;
using tsn::StreamId;

constexpr uint16_t INPUTS = STREAM_KINDS;
constexpr uint16_t OUTPUTS = STREAM_KINDS;
constexpr uint8_t GPTP_DOMAIN = 0;
#if defined(CONFIG_PTP_CLOCK)
constexpr bool HAS_CLOCK = true;
#else
constexpr bool HAS_CLOCK = false;
#endif

/// By which avb_save() has what is kept, those of several with the number of each added.
enum Key : uint16_t {
    KEY_BINDING = 0x10,
    KEY_INPUT_FORMAT = 0x20,
    KEY_OUTPUT_FORMAT = 0x30,
    KEY_OFFSET = 0x40,
    KEY_RATE = 0x50,
    KEY_CLOCK_SOURCE,
    KEY_CLOCK_REFERENCE,
    KEY_SYSTEM,
    KEY_GROUP_NAME,
    KEY_SOURCES,
    /// with the type of descriptor and its index
    KEY_NAME = 0x1000,
};

/// The descriptors that have names, and the most that there are of any.
constexpr std::array NAMED{
    aem::DESCRIPTOR_ENTITY,       aem::DESCRIPTOR_CONFIGURATION, aem::DESCRIPTOR_AUDIO_UNIT,
    aem::DESCRIPTOR_STREAM_INPUT, aem::DESCRIPTOR_STREAM_OUTPUT, aem::DESCRIPTOR_AVB_INTERFACE,
    aem::DESCRIPTOR_CLOCK_SOURCE, aem::DESCRIPTOR_AUDIO_CLUSTER, aem::DESCRIPTOR_CLOCK_DOMAIN,
    aem::DESCRIPTOR_CONTROL,
};
constexpr uint16_t MOST_NAMED = 2 * STREAM_CHANNELS;

constexpr auto name_key(uint16_t const type, uint16_t const index) -> uint16_t
{
    return static_cast<uint16_t>(KEY_NAME | type << 4U | index);
}

/// Which of the stream's channels each that is played is, or STREAM_NO_CHANNEL.
using Sources = std::array<uint16_t, STREAM_CHANNELS>;

/// What an input is bound to, as it is kept.
struct KeptBinding
{
    uint64_t talker;
    uint64_t controller;
    uint32_t talker_output;
    uint32_t is_stopped;
};

struct KeptSystem
{
    uint64_t id;
    aem::AtdeccString name;
};

struct KeptClockReference
{
    uint8_t has_priority;
    uint8_t priority;
    aem::AtdeccString domain;
};

/// These have no padding that could differ from one time to the next, or are zero to begin with.
template <typename Value>
void save(uint16_t const key, Value const& value)
{
    static_assert(std::is_trivially_copyable_v<Value>);
    avb_save(key, &value, sizeof(value));
}

template <typename Value>
auto load(uint16_t const key) -> std::optional<Value>
{
    static_assert(std::is_trivially_copyable_v<Value>);
    Value value{};
    return avb_load(key, &value, sizeof(value)) ? std::optional{value} : std::nullopt;
}

void save_name(uint16_t const key, aem::AtdeccString const& name)
{
    avb_save(key, name.value.data(), name.length() == 0 ? 0 : name.value.size());
}

auto time(int64_t const now) -> TimePoint
{
    return TimePoint{std::chrono::milliseconds{now}};
}

/// Reads a message off the wire. Those longer than expected are from a later standard, and
/// what is missing from one that is shorter is left zero.
template <typename Pdu>
auto read(std::span<uint8_t const> const payload, size_t const least) -> std::optional<Pdu>
{
    if (payload.size() < least) {
        return std::nullopt;
    }
    Pdu pdu{};
    std::memcpy(&pdu, payload.data(), std::min(payload.size(), sizeof(pdu)));
    return pdu;
}

/// The clocks that an Announce message says time has come by, the grandmaster first: what is in its
/// PATH_TRACE TLV, or if it has none, the grandmaster.
auto announced_path(gptp::AnnounceMessage const& announce, std::span<uint8_t const> tlvs) -> nanoavb::AsPath
{
    nanoavb::AsPath path;
    while (auto const header = read<gptp::TlvHeader>(tlvs, sizeof(gptp::TlvHeader))) {
        size_t const length = header->length_field.get();
        tlvs = tlvs.subspan(sizeof(gptp::TlvHeader));
        if (length > tlvs.size()) {
            break;
        }
        if (header->tlv_type.get() == gptp::TLV_TYPE_PATH_TRACE) {
            // and there is to be room for this one's
            for (auto rest = tlvs.first(length); rest.size() >= sizeof(Eui64) && path.size() + 1 < nanoavb::AsPath::capacity();
                 rest = rest.subspan(sizeof(Eui64))) {
                path.push_back(*read<Eui64>(rest, sizeof(Eui64)));
            }
            break;
        }
        tlvs = tlvs.subspan(length);
    }
    if (path.empty()) {
        path.push_back(std::bit_cast<Eui64>(announce.grandmaster_identity));
    }
    return path;
}

auto stream_id(Eui64 const& id) -> StreamId
{
    return std::bit_cast<StreamId>(id);
}

auto clock_ops() -> gptp::GptpClockOps
{
    if constexpr (HAS_CLOCK) {
        return {
            .get_local_time_ns = [] { return clock_now(); },
            .send_frame =
                [](std::span<uint8_t const> const message) {
                    gptp::TxResult result{};
                    result.ok = clock_send(message.data(), message.size(), &result.tx_timestamp_ns);
                    return result;
                },
            .adjust_phase_ns = [](int64_t const by) { clock_step(by); },
            .adjust_frequency_ppb = [](double const ppb) { clock_set_rate(1.0 + ppb / 1e9); },
            .get_link_speed = [] { return static_cast<gptp::LinkSpeedMbps>(clock_link_speed()); },
        };
    }
    return {};
}

auto clock_config(Eui64 const& id) -> gptp::GptpConfig
{
    auto config = gptp::GptpConfig::standard_defaults();
    config.local_clock_identity = tsn::ClockIdentity{id.to_uint64()};
    config.phy_delay_100m = {.tx_ns = CONFIG_FERROCA_PHY_TX_DELAY_NS, .rx_ns = CONFIG_FERROCA_PHY_RX_DELAY_NS};
#if defined(CONFIG_PTP_CLOCK_NATIVE)
    // the test's switch is software, and its times are not good enough to measure a cable by
    config.neighbor_prop_delay_threshold_ns = 5'000'000;
    config.min_neighbor_prop_delay_ns = -5'000'000;
#endif
    return config;
}

class Entity
{
  public:
    Entity(Eui48 const& mac, aem::DescriptorEntity const& descriptor)
        : mac_{mac}
        , id_{descriptor.entity_id}
        , random_{static_cast<uint32_t>(id_.to_uint64())}
        , advertiser_{descriptor}
        , msrp_{srp::msrp::MsrpConfig{}}
        , mvrp_{srp::mvrp::MvrpConfig{}}
        , descriptors_{make_model(descriptor, mac)}
        , model_{*aem::DescriptorStorage::create(descriptors_)}
        , aem_{model_}
    {
        for (uint16_t i = 0; i < OUTPUTS; ++i) {
            // MAAP would find addresses that nobody else has. These are from the range that it
            // leaves alone, and unique among entities whose MACs end differently in 7 bits.
            outputs_[i].stream_dest_mac =
                Eui48{0x91, 0xe0, 0xf0, 0x00, 0xfe, static_cast<uint8_t>(mac.value.back() * OUTPUTS + i)};
            outputs_[i].stream_id.from_uint64(mac.to_uint64() << 16U | i);
        }

        listener_.my_id = id_;
        listener_.tx_command = [this](AcmpCommandResponse const& pdu) { return send(pdu); };
        listener_.binding_changed = [this](uint16_t const input) { save_binding(input); };
        listener_.tx_response = [this](AcmpCommandResponse const& pdu) {
            if (respond_ != nullptr) {  // it was asked by AECP, and is to be answered so
                (*respond_)(pdu);
                return true;
            }
            if (pdu.controller_entity_id == id_) {  // OCA asked, not the network
                own_status_ = pdu.status();
                return true;
            }
            return send(pdu);
        };
        listener_.start_srp = [this](uint16_t const input, MilanSrpParameters const& stream, TimePoint const at) {
            attached_[input] = stream_id(stream.stream_id);
            (void)msrp_.listener_attach(attached_[input], at, match(stream));
        };
        listener_.stop_srp = [this](uint16_t const input, TimePoint const at) {
            auto const stream = std::exchange(attached_[input], {});
            // both inputs may be bound to the one stream
            if (std::ranges::find(attached_, stream) == attached_.end()) {
                msrp_.listener_withdraw(stream, at);
            }
        };
        listener_.random_delay = [this] {
            return std::chrono::milliseconds{random_() % MILAN_TMR_DELAY_MAX.count()};
        };
        listener_.talker_registration = [this](MilanSrpParameters const& stream) {
            auto const talker = registered(stream);
            return !talker ? MilanTalkerRegistration::None
                : talker->failed ? MilanTalkerRegistration::Failed : MilanTalkerRegistration::Advertise;
        };
        for (uint16_t i = 0; i < INPUTS; ++i) {
            inputs_[i].attach(listener_, i);
        }
        advertiser_.use_milan_advertise();
        advertiser_.set_identify_control_index(MODEL_IDENTIFY);
        advertiser_.set_callbacks({.send_adpdu = [this](AdpDu const& pdu) {
            return send(ieee::protocols::ATDECC_MULTICAST_MAC, ieee::protocols::ETHERTYPE_AVTP,
                        {reinterpret_cast<uint8_t const*>(&pdu), sizeof(pdu)});
        }});

        msrp_.set_send_packet([this](std::span<uint8_t const> const pdu) {
            return send(ieee::protocols::MSRP_MULTICAST_MAC, ieee::protocols::ETHERTYPE_MSRP, pdu);
        });
        mvrp_.set_send_packet([this](std::span<uint8_t const> const pdu) {
            return send(ieee::protocols::MVRP_MULTICAST_MAC, ieee::protocols::ETHERTYPE_MVRP, pdu);
        });
        (void)msrp_.set_mrp_timers(nanoavb::MILAN_MRP_TIMERS);
        (void)mvrp_.set_mrp_timers(nanoavb::MILAN_MRP_TIMERS);
        msrp_.keep_talker_records(OUTPUTS);
        msrp_.keep_input_records(INPUTS);
        msrp_.set_adopt_domain(true);
        msrp_.set_instant_leave(true);
        msrp_.set_listener_waits_for_talker(true);
        msrp_.set_on_remote_talker([this](StreamId const&, TimePoint const at) { srp_changed(at); });
        msrp_.set_on_talker_listener([this](StreamId const& stream, bool const ready, TimePoint) {
            for (uint16_t i = 0; i < OUTPUTS; ++i) {
                if (stream_id(outputs_[i].stream_id) == stream) {
                    is_output_wanted_[i] = ready;
                }
            }
        });
        msrp_.set_on_domain_adopted([this](nanoavb::DomainInfo const&, TimePoint const at) { declare(at); });
        if constexpr (HAS_CLOCK) {
            clock_.emplace(clock_config(id_), clock_ops());
        }
        answer_controllers();
        name_things(descriptor.entity_name);
        restore();
    }

    [[nodiscard]] auto id() const -> uint64_t { return id_.to_uint64(); }

    void start(TimePoint const now)
    {
        for (uint16_t i = 0; i < INPUTS; ++i) {
            if (auto const kept = load<KeptBinding>(KEY_BINDING + i)) {
                MilanBinding binding{.listener_unique_id = i, .streaming_wait = kept->is_stopped != 0};
                binding.talker_entity_id.from_uint64(kept->talker);
                binding.talker_unique_id = static_cast<uint16_t>(kept->talker_output);
                binding.controller_entity_id.from_uint64(kept->controller);
                inputs_[i].restore(binding, now);
            }
        }
        if (clock_) {
            clock_->start(now, false);
        }
    }

    void set_link(bool const is_up, TimePoint const now)
    {
        (void)(is_up ? interface_counters_.link_went_up() : interface_counters_.link_went_down());
        is_up_ = is_up;
        if (is_up) {
            // what was said meanwhile was lost: this does nothing the first time
            msrp_.restart_port(now);
            mvrp_.restart_port(now);
            (void)msrp_.return_to_configured_domain(now);
            (void)msrp_.declare_domain(now);
            declare(now);
            (void)advertiser_.start(now);
            if constexpr (HAS_CLOCK) {
                // afresh, as one that has seen its link go down does not start again
                clock_.emplace(clock_config(id_), clock_ops());
                clock_->start(now, true);
            }
        } else {
            if (clock_) {
                clock_->on_link_down(now);
            }
            advertiser_.link_down(now);
            srp_changed(now);
        }
    }

    void receive(Eui48 const& from, uint16_t const type, std::span<uint8_t const> const payload,
                 int64_t const received, TimePoint const now)
    {
        // on some networks what is sent comes back
        if (payload.empty() || from == mac_) {
            return;
        }
        switch (type) {
            case ieee::protocols::ETHERTYPE_MSRP:
                msrp_.receive_packet(payload, now);
                break;
            case ieee::protocols::ETHERTYPE_MVRP:
                mvrp_.receive_packet(payload, now);
                break;
            case ieee::protocols::ETHERTYPE_AVTP:
                receive_avtp(from, payload, now);
                break;
            case ieee::protocols::ETHERTYPE_GPTP:
                if (clock_) {
                    clock_->receive_frame(payload, received, now);
                    follow_grandmaster();
                    follow_path(payload);
                }
                break;
            default:
                break;
        }
    }

    void tick(TimePoint const now)
    {
        if (clock_) {
            clock_->tick(now);
            follow_grandmaster();
        }
        for (auto& input : inputs_) {
            input.tick(now);
        }
        aem_.tick(now);
        (void)domain_counters_.follow(has_clock_source());
        tell_controllers();
        if (std::exchange(is_declared_anew_, false) && is_up_) {
            declare(now);
        }
        advertiser_.tick(now);
        msrp_.tick(now);
        mvrp_.tick(now);
    }

    /// Binds an input to `talker`, as an AVDECC controller would.
    auto bind(uint16_t const input, Eui64 const& talker, uint16_t const talker_output, TimePoint const now) -> uint8_t
    {
        AcmpCommandResponse command{};
        command.talker_entity_id = talker;
        command.talker_unique_id = talker_output;
        command.flags = acmp_flags::STREAMING_WAIT;
        return ask(input, command, ACMP_MESSAGE_TYPE_CONNECT_RX_COMMAND, now);
    }

    auto unbind(uint16_t const input, TimePoint const now) -> uint8_t
    {
        return ask(input, {}, ACMP_MESSAGE_TYPE_DISCONNECT_RX_COMMAND, now);
    }

    auto set_started(uint16_t const input, bool const started) -> uint8_t
    {
        if (auto const refusal = aem_.local_change_refusal()) {
            return *refusal;
        }
        run_input(input, started);
        return AEM_STATUS_SUCCESS;
    }

    [[nodiscard]] auto lock_status() const -> uint8_t { return aem_.local_change_refusal().value_or(AEM_STATUS_SUCCESS); }

    auto take_identify() -> std::optional<bool> { return std::exchange(identify_asked_, std::nullopt); }

    void set_identifying(bool const is_active, TimePoint const now)
    {
        if ((model_.identify_value() != 0) == is_active) {
            return;
        }
        aem_.set_event_time(now);
        std::array<uint8_t, aem::AemControlPayloadHeader::LENGTH + 1> command{};
        aem::AemControlPayloadHeader const header{.descriptor_type = aem::DESCRIPTOR_CONTROL, .descriptor_index = MODEL_IDENTIFY};
        span_store(command, header);
        command.back() = is_active ? 255 : 0;
        (void)aem_.follow_local_descriptor_value(AEM_COMMAND_SET_CONTROL, command);
        identify_asked_.reset();  // that was this
    }

    void report_press(TimePoint const now)
    {
        aem_.set_event_time(now);
        (void)aem_.notify_identification();
    }

    auto set_rate(uint32_t const rate, TimePoint const now) -> uint8_t
    {
        return change(AEM_COMMAND_SET_SAMPLING_RATE,
                      aem::AemSamplingRatePayload{
                          .descriptor_type = aem::DESCRIPTOR_AUDIO_UNIT, .descriptor_index = 0, .sampling_rate = rate},
                      now);
    }

    auto set_stream_rate(uint16_t const type, uint16_t const index, uint32_t const rate, TimePoint const now) -> uint8_t
    {
        if (is_stream_running(type, index)) {
            return AEM_STATUS_STREAM_IS_RUNNING;
        }
        return change(AEM_COMMAND_SET_STREAM_FORMAT, format_payload(type, index, sound_format(rate)), now);
    }

    [[nodiscard]] auto rate() -> uint32_t
    {
        return model_.current_sampling_rate(descriptor(aem::DESCRIPTOR_AUDIO_UNIT, 0)).value_or(0);
    }

    [[nodiscard]] auto stream_rate(uint16_t const type, uint16_t const index) -> uint32_t
    {
        return sampling_rate(format(type, index).to_uint64());
    }

    [[nodiscard]] auto stream_channels(uint16_t const type, uint16_t const index) -> uint16_t
    {
        return channel_count(format(type, index).to_uint64());
    }

    [[nodiscard]] auto sources() const -> Sources
    {
        Sources sources;
        sources.fill(STREAM_NO_CHANNEL);
        for (auto const& mapping : maps_.port(aem::DESCRIPTOR_STREAM_PORT_INPUT, 0)) {
            sources[mapping.cluster_offset] = mapping.stream_channel;
        }
        return sources;
    }

    [[nodiscard]] auto clock_source() const -> stream_clock
    {
        auto const source = model_.current_clock_source(descriptor(aem::DESCRIPTOR_CLOCK_DOMAIN, 0));
        return static_cast<stream_clock>(source.value_or(STREAM_CLOCK_GPTP));
    }

    /// Whether what the clock is to go by is there.
    [[nodiscard]] auto has_clock_source() const -> bool
    {
        auto const input = stream_clock_input(clock_source());
        return input == STREAM_KINDS ? time_state().is_synchronized : audio_get_input(input).is_running;
    }

    [[nodiscard]] auto input(uint16_t const index) const -> avb_input
    {
        auto const& machine = inputs_[index];
        auto const& sink = machine.context();
        avb_input input{};
        if (!sink.binding) {
            return input;
        }
        input.talker = sink.binding->talker_entity_id.to_uint64();
        input.talker_output = sink.binding->talker_unique_id;
        input.started = !sink.binding->streaming_wait;
        input.acmp_status = sink.acmp_status;
        input.progress = machine.state() == MilanSinkState::PrbWAvail ? AVB_AWAITING_TALKER : AVB_PROBING;
        if (machine.is_settled()) {
            input.stream = represent(sink.srp);
            auto const talker = registered(sink.srp);
            input.progress = talker && !talker->failed ? AVB_RESERVED : AVB_UNRESERVED;
            if (talker) {
                input.latency = talker->failed ? 0 : talker->accumulated_latency;
                input.failure_bridge = talker->failure_bridge_id.to_uint64();
                input.failure_code = talker->failure_code;
            }
        }
        return input;
    }

    [[nodiscard]] auto output(uint16_t const index) const -> avb_stream
    {
        auto stream = represent(talker_stream(index));
        stream.offset = offsets_[index];
        return stream;
    }

    [[nodiscard]] auto is_output_wanted(uint16_t const index) const -> bool
    {
        // one that is to be declared anew has room on the network only for what it was
        return is_up_ && is_output_wanted_[index] && !is_declared_anew_ &&
            !msrp_.talker_held(stream_id(outputs_[index].stream_id));
    }

    [[nodiscard]] auto time_state() const -> avb_time
    {
        if (!clock_) {
            return {};
        }
        return {
            .grandmaster = grandmaster_.to_uint64(),
            .offset = clock_->last_master_offset_ns(),
            .link_delay = clock_->mean_link_delay_ns(),
            .is_capable = clock_->as_capable(),
            .is_synchronized = clock_->is_synchronized(),
        };
    }

  private:
    static auto descriptor(uint16_t const type, uint16_t const index) -> nanoavb::DescriptorRef
    {
        return {.configuration_index = 0, .descriptor_type = type, .descriptor_index = index};
    }

    [[nodiscard]] auto format(uint16_t const type, uint16_t const index) -> Eui64
    {
        return model_.current_stream_format(descriptor(type, index)).value_or(Eui64{});
    }

    /// Has AVDECC controllers read what there is, change what can be, and know how streams are.
    void answer_controllers()
    {
        using Handler = nanoavb::AemCommandHandler;
        aem_.set_entity_id(id_);
        aem_.set_profile(Handler::Profile::milan13);
        aem_.set_milan_info(Handler::MilanInfo{});
        aem_.set_counters_notification_hold(true);
        aem_.set_send_response([this](Eui48 const& to, std::span<uint8_t const> const response) {
            return send(to, ieee::protocols::ETHERTYPE_AVTP, response);
        });
        aem_.set_stream_running([this](uint16_t const type, uint16_t const index) { return is_stream_running(type, index); });
        aem_.set_get_stream_info([this](uint16_t const type, uint16_t const index, aem::AemStreamInfoPayload& info) {
            return is_stream(type, index) && (info = stream_info(type, index), true);
        });
        aem_.set_get_counters([this](uint16_t const type, uint16_t const index, uint32_t& valid,
                                  std::array<uint32_t, 32>& counters) {
            return (is_stream(type, index) || (is_counted(type) && index == 0)) && (count(type, index, valid, counters), true);
        });
        aem_.set_get_as_path([this](uint16_t const index, nanoavb::AsPath& path) { return index == 0 && (path = path_, true); });
        aem_.set_presentation_offset_hooks(
            [this](uint16_t const index) { return index < OUTPUTS ? std::optional{offsets_[index]} : std::nullopt; },
            [this](uint16_t const index, uint32_t const offset) {
                offsets_[index] = offset == 0 ? AVB_PRESENTATION_OFFSET : offset;
                return AEM_STATUS_SUCCESS;
            });
        aem_.set_get_avb_info([this](uint16_t const index, nanoavb::AvbInfo& info) {
            return index == 0 && (info = avb_info(), true);
        });

        aem_.set_identify_control_index(MODEL_IDENTIFY);
        aem_.set_identify_changed([this](bool const is_active) { identify_asked_ = is_active; });
        aem_.set_dynamic_audio_maps(&maps_);
        aem_.set_streams_follow_unit_rate(true);
        // audio_follow() has them take effect
        aem_.set_on_audio_mappings_changed([](uint16_t, uint16_t, auto const&) { return AEM_STATUS_SUCCESS; });
        model_.set_on_sampling_rate_changed([this](uint16_t, uint32_t const rate) { return change_rate(rate); });
        model_.set_on_stream_format_changed([this](uint16_t const type, uint16_t const index, uint64_t const format) {
            if (type == aem::DESCRIPTOR_STREAM_OUTPUT && index == STREAM_AUDIO) {
                fit_output(format);
                is_declared_anew_ = true;
            }
            return AEM_STATUS_SUCCESS;
        });
        model_.set_on_streaming_changed([this](uint16_t const type, uint16_t const index, bool const is_started) {
            if (type != aem::DESCRIPTOR_STREAM_INPUT) {
                return AEM_STATUS_NOT_SUPPORTED;  // Milan's outputs cannot be stopped
            }
            run_input(index, is_started);
            return AEM_STATUS_SUCCESS;
        });
    }

    /// Has the clock have another rate, and the input of sound with it.
    auto change_rate(uint32_t const rate) -> uint8_t
    {
        constexpr uint16_t INPUT = aem::DESCRIPTOR_STREAM_INPUT;
        if (stream_rate(INPUT, STREAM_AUDIO) != rate && is_stream_running(INPUT, STREAM_AUDIO)) {
            return AEM_STATUS_STREAM_IS_RUNNING;
        }
        if (audio_set_rate(rate) != 0) {
            return AEM_STATUS_ENTITY_MISBEHAVING;
        }
        if (fit_input(rate)) {
            aem_.call_after_response([this] {
                auto const format = this->format(INPUT, STREAM_AUDIO).to_uint64();
                aem_.emit_unsolicited(AEM_COMMAND_SET_STREAM_FORMAT, wire_bytes(format_payload(INPUT, STREAM_AUDIO, format)));
            });
        }
        return AEM_STATUS_SUCCESS;
    }

    /// Has the input of sound have the clock's rate, without which none of its channels can be mapped.
    /// False if it already had.
    auto fit_input(uint32_t const rate) -> bool
    {
        auto const old = format(aem::DESCRIPTOR_STREAM_INPUT, STREAM_AUDIO);
        Eui64 fit;
        fit.from_uint64(sound_format(rate, channel_count(old.to_uint64())));
        return fit != old && model_.set_runtime_stream_format(descriptor(aem::DESCRIPTOR_STREAM_INPUT, STREAM_AUDIO), fit);
    }

    /// Has names be read and set, and AECP bind inputs as ACMP does.
    void name_things(aem::AtdeccString const& name)
    {
        model_.manage_entity_name(name);
        model_.manage_user_names();
        model_.set_on_name_changed([](uint16_t const type, uint16_t const index, aem::AtdeccString const& now) {
            save_name(name_key(type, index), now);
        });
        model_.set_on_names_changed(
            [this] { save_name(KEY_GROUP_NAME, model_.group_name_override().value_or(aem::AtdeccString{})); });
        aem_.set_on_settings_changed([this](uint16_t const command) { save_setting(command); });
        aem_.set_on_system_unique_id_changed([](auto const& now) {
            save(KEY_SYSTEM, KeptSystem{.id = now.system_unique_id.get(), .name = now.system_name});
        });
        aem_.set_on_mcr_info_changed([this](uint16_t const domain) {
            auto const priority = aem_.user_mcr_priority(domain);
            save(KEY_CLOCK_REFERENCE, KeptClockReference{.has_priority = priority.has_value(),
                                                         .priority = priority.value_or(0),
                                                         .domain =
                                                             aem_.media_clock_reference_info(domain).media_clock_domain_name});
        });
        aem_.attach_mvu_stream_inputs(
            this,
            {.binding_command =
                 [this](AcmpCommandResponse const& command, nanoavb::MvuStreamInputCallbacks::Respond const& respond) {
                     respond_ = &respond;
                     receive_as_listener(command, aem_.event_time());
                     respond_ = nullptr;
                 },
             .stream_input_info = [this](uint16_t const index) -> std::optional<MvuGetStreamInputInfoExResponse> {
                 return index < INPUTS ? std::optional{milan_stream_input_info_ex(inputs_[index].context())} : std::nullopt;
             },
             .binding = [this](uint16_t const index) {
                 return index < INPUTS ? inputs_[index].context().binding : std::nullopt;
             }});
    }

    void save_binding(uint16_t const input) const
    {
        auto const& binding = inputs_[input].context().binding;
        if (!binding) {
            avb_save(KEY_BINDING + input, nullptr, 0);
            return;
        }
        save(KEY_BINDING + input, KeptBinding{.talker = binding->talker_entity_id.to_uint64(),
                                              .controller = binding->controller_entity_id.to_uint64(),
                                              .talker_output = binding->talker_unique_id,
                                              .is_stopped = binding->streaming_wait});
    }

    /// Of those that a command has just changed: the others are kept as they are set.
    void save_setting(uint16_t const command)
    {
        if (command == AEM_COMMAND_SET_STREAM_FORMAT || command == AEM_COMMAND_SET_SAMPLING_RATE) {
            save(KEY_RATE, rate());
            save(uint16_t{KEY_INPUT_FORMAT} + STREAM_AUDIO, format(aem::DESCRIPTOR_STREAM_INPUT, STREAM_AUDIO).to_uint64());
            save(uint16_t{KEY_OUTPUT_FORMAT} + STREAM_AUDIO, format(aem::DESCRIPTOR_STREAM_OUTPUT, STREAM_AUDIO).to_uint64());
        } else if (command == AEM_COMMAND_ADD_AUDIO_MAPPINGS || command == AEM_COMMAND_REMOVE_AUDIO_MAPPINGS) {
            save(KEY_SOURCES, sources());
        } else if (command == AEM_COMMAND_SET_CLOCK_SOURCE) {
            save(KEY_CLOCK_SOURCE, static_cast<uint16_t>(clock_source()));
        } else if (command == AEM_COMMAND_SET_MAX_TRANSIT_TIME || command == AEM_COMMAND_SET_STREAM_INFO) {
            for (uint16_t i = 0; i < OUTPUTS; ++i) {
                save(KEY_OFFSET + i, offsets_[i]);
            }
        }
    }

    /// Has all be as it was when the device last ran, but for what its model no longer has.
    void restore()
    {
        for (uint16_t const type : NAMED) {
            for (uint16_t i = 0; i < MOST_NAMED; ++i) {
                if (auto const name = load<aem::AtdeccString>(name_key(type, i)); name && type == aem::DESCRIPTOR_ENTITY) {
                    model_.manage_entity_name(*name);
                } else if (name) {
                    (void)model_.restore_object_name(type, i, *name);
                }
            }
        }
        if (auto const name = load<aem::AtdeccString>(KEY_GROUP_NAME)) {
            model_.restore_group_name(*name);
        }
        if (auto const system = load<KeptSystem>(KEY_SYSTEM)) {
            (void)aem_.restore_system_unique_id(system->id, system->name);
        }
        if (auto const kept = load<KeptClockReference>(KEY_CLOCK_REFERENCE)) {
            (void)aem_.restore_mcr_info(0, kept->has_priority != 0 ? std::optional{kept->priority} : std::nullopt, kept->domain);
        }
        restore_streams();
    }

    void restore_streams()
    {
        // which the input goes with, so it comes before what that had
        if (auto const rate = load<uint32_t>(KEY_RATE)) {
            (void)model_.restore_sampling_rate(0, *rate);
        }
        restore_format(aem::DESCRIPTOR_STREAM_INPUT, KEY_INPUT_FORMAT);
        restore_format(aem::DESCRIPTOR_STREAM_OUTPUT, KEY_OUTPUT_FORMAT);
        fit_output(format(aem::DESCRIPTOR_STREAM_OUTPUT, STREAM_AUDIO).to_uint64());
        for (uint16_t i = 0; i < OUTPUTS; ++i) {
            offsets_[i] = load<uint32_t>(KEY_OFFSET + i).value_or(offsets_[i]);
        }
        restore_sources();
        if (auto const source = load<uint16_t>(KEY_CLOCK_SOURCE)) {
            (void)model_.set_runtime_clock_source(descriptor(aem::DESCRIPTOR_CLOCK_DOMAIN, 0), *source);
        }
    }

    void restore_format(uint16_t const type, uint16_t const key)
    {
        if (auto const kept = load<uint64_t>(key + STREAM_AUDIO)) {
            Eui64 format;
            format.from_uint64(*kept);
            (void)model_.set_runtime_stream_format(descriptor(type, STREAM_AUDIO), format);
        }
    }

    /// Has the channels that are played be those of the stream that they last were, or to begin with, the
    /// first in order, or its only one.
    void restore_sources()
    {
        Sources sources;
        auto const last = static_cast<uint16_t>(stream_channels(aem::DESCRIPTOR_STREAM_INPUT, STREAM_AUDIO) - 1);
        for (uint16_t i = 0; i < STREAM_CHANNELS; ++i) {
            sources[i] = std::min(i, last);
        }
        sources = load<Sources>(KEY_SOURCES).value_or(sources);
        std::vector<nanoavb::DynamicAudioMapping> mappings;
        for (uint16_t i = 0; i < STREAM_CHANNELS; ++i) {
            if (sources[i] != STREAM_NO_CHANNEL) {
                mappings.push_back({.stream_index = STREAM_AUDIO, .stream_channel = sources[i], .cluster_offset = i});
            }
        }
        if (!mappings.empty()) {
            (void)fit_input(rate());  // the power may have gone when only one of the two was kept
        }
        (void)aem_.seed_audio_mappings(aem::DESCRIPTOR_STREAM_PORT_INPUT, 0, mappings);
    }

    /// Has the output of sound need as much of the network as a stream with this format does.
    void fit_output(uint64_t const format)
    {
        frame_sizes_[STREAM_AUDIO] = static_cast<uint16_t>(STREAM_AUDIO_SIZE(sampling_rate(format)));
    }

    /// Has a bound input take its stream, or let it go by.
    void run_input(uint16_t const input, bool const is_started)
    {
        (void)inputs_[input].set_streaming_wait(!is_started);  // which calls `binding_changed`
    }

    /// Does what an AVDECC controller's command would, and tells them.
    template <typename Payload>
    auto change(uint16_t const command, Payload const& payload, TimePoint const now) -> uint8_t
    {
        aem_.set_event_time(now);
        return aem_.apply_local_descriptor_value(command, wire_bytes(payload));
    }

    static auto format_payload(uint16_t const type, uint16_t const index, uint64_t const format) -> aem::AemStreamFormatPayload
    {
        aem::AemStreamFormatPayload payload{.descriptor_type = type, .descriptor_index = index};
        payload.stream_format = std::bit_cast<decltype(payload.stream_format)>(avtp::stream_format_bytes(format));
        return payload;
    }

    template <typename Payload>
    static auto wire_bytes(Payload const& payload) -> std::span<uint8_t const>
    {
        static_assert(sizeof(Payload) == Payload::LENGTH);
        return {reinterpret_cast<uint8_t const*>(&payload), sizeof(payload)};
    }

    /// Tells the controllers that want to know what has become of streams since they were last told.
    void tell_controllers()
    {
        if (aem_.unsolicited_registration_count() == 0) {
            return;
        }
        if (std::exchange(told_path_, path_) != path_) {
            (void)aem_.notify_as_path_changed(0);
        }
        auto const& link = interface_counters_;
        if (auto const changes = link.link_up() + link.link_down() + link.gptp_gm_changed();
            std::exchange(told_link_, changes) != changes) {
            (void)aem_.notify_counters_changed(aem::DESCRIPTOR_AVB_INTERFACE, 0);
        }
        if (auto const changes = domain_counters_.locked() + domain_counters_.unlocked();
            std::exchange(told_locks_, changes) != changes) {
            (void)aem_.notify_counters_changed(aem::DESCRIPTOR_CLOCK_DOMAIN, 0);
        }
        for (uint16_t i = 0; i < INPUTS; ++i) {
            if (auto const now = milan_stream_input_notified(inputs_[i].context()); std::exchange(told_inputs_[i], now) != now) {
                (void)aem_.notify_stream_input_info_ex(i);
            }
        }
        for (uint16_t const type : {aem::DESCRIPTOR_STREAM_INPUT, aem::DESCRIPTOR_STREAM_OUTPUT}) {
            for (uint16_t i = 0; i < STREAM_KINDS; ++i) {
                auto& told = told_[type == aem::DESCRIPTOR_STREAM_OUTPUT][i];
                if (auto const info = stream_info(type, i); std::exchange(told.info, info) != info) {
                    (void)aem_.notify_stream_info_changed(type, i);
                }
                auto const state = stream_state_now(type, i);
                if (auto const changes = state.starts + state.stops; std::exchange(told.changes, changes) != changes) {
                    (void)aem_.notify_counters_changed(type, i);
                }
            }
        }
    }

    static auto is_stream(uint16_t const type, uint16_t const index) -> bool
    {
        return (type == aem::DESCRIPTOR_STREAM_INPUT || type == aem::DESCRIPTOR_STREAM_OUTPUT) && index < STREAM_KINDS;
    }

    /// Whether what is not a stream has counters, of which there is only one of each.
    static auto is_counted(uint16_t const type) -> bool
    {
        return type == aem::DESCRIPTOR_ENTITY || type == aem::DESCRIPTOR_AVB_INTERFACE || type == aem::DESCRIPTOR_CLOCK_DOMAIN;
    }

    static auto stream_state_now(uint16_t const type, uint16_t const index) -> stream_state
    {
        return type == aem::DESCRIPTOR_STREAM_INPUT ? audio_get_input(index) : audio_get_output(index);
    }

    /// Whether a stream has to stay as it is.
    [[nodiscard]] auto is_stream_running(uint16_t const type, uint16_t const index) const -> bool
    {
        if (!is_stream(type, index)) {
            return false;
        }
        return type == aem::DESCRIPTOR_STREAM_INPUT ? inputs_[index].context().binding.has_value()
                                                    : is_output_wanted(index) || audio_get_output(index).is_running;
    }

    [[nodiscard]] auto stream_info(uint16_t const type, uint16_t const index) -> aem::AemStreamInfoPayload
    {
        namespace flags = aem::stream_info_flags;
        constexpr uint32_t KNOWN = flags::STREAM_ID_VALID | flags::STREAM_DEST_MAC_VALID | flags::STREAM_VLAN_ID_VALID;
        aem::AemStreamInfoPayload info{.descriptor_type = type, .descriptor_index = index};
        info.stream_format = std::bit_cast<decltype(info.stream_format)>(format(type, index));
        uint32_t is = flags::STREAM_FORMAT_VALID;
        avb_stream stream{};
        if (type == aem::DESCRIPTOR_STREAM_OUTPUT) {
            stream = output(index);
            is |= KNOWN | flags::MSRP_ACC_LAT_VALID | (is_output_wanted(index) ? flags::CONNECTED : flags::NOT_REGISTERING_SRP);
        } else if (auto const in = input(index); in.progress != AVB_UNBOUND) {
            stream = in.stream;
            is |= flags::BOUND | flags::FAST_CONNECT | flags::SAVED_STATE | (in.started ? 0U : flags::STREAMING_WAIT);
            is |= stream.id != 0 ? KNOWN : 0U;
            if (in.progress == AVB_RESERVED) {
                is |= flags::MSRP_ACC_LAT_VALID;
                info.msrp_accumulated_latency = in.latency;
            } else if (in.failure_code != 0) {
                is |= flags::SRP_REGISTRATION_FAILED | flags::MSRP_FAILURE_VALID;
                info.msrp_failure_code = in.failure_code;
                info.msrp_failure_bridge_id.from_uint64(in.failure_bridge);
            } else {
                is |= flags::NOT_REGISTERING_SRP;
            }
        }
        info.stream_id.from_uint64(stream.id);
        std::ranges::copy(stream.mac, info.stream_dest_mac.value.begin());
        info.stream_vlan_id = stream.vlan;
        info.flags = is;
        return info;
    }

    /// In the places that IEEE 1722.1-2021 has for them.
    void count(uint16_t const type, uint16_t const index, uint32_t& valid, std::array<uint32_t, 32>& counters) const
    {
        auto const set = [&](size_t const place, uint64_t const value) {
            valid |= 1U << place;
            counters[place] = static_cast<uint32_t>(value);
        };
        if (type == aem::DESCRIPTOR_ENTITY) {
            return;  // which only has places for counters of a vendor's own
        }
        if (type == aem::DESCRIPTOR_AVB_INTERFACE) {
            interface_counters_.fill(valid, counters);
            return;
        }
        if (type == aem::DESCRIPTOR_CLOCK_DOMAIN) {
            domain_counters_.fill(valid, counters);
            return;
        }
        auto const state = stream_state_now(type, index);
        set(0, state.starts);
        set(1, state.stops);
        if (type == aem::DESCRIPTOR_STREAM_OUTPUT) {
            set(3, state.resets);
            set(4, state.uncertain);
            set(7, state.frames);
            return;
        }
        set(2, state.interruptions);
        set(3, state.gaps);
        set(4, state.resets);
        set(5, state.uncertain);
        set(8, state.unsupported);
        set(9, state.late);
        set(10, state.early);
        set(11, state.frames);
    }

    [[nodiscard]] auto avb_info() const -> nanoavb::AvbInfo
    {
        auto const time = time_state();
        auto const domain = msrp_.domain();
        nanoavb::AvbInfo info{};
        info.gptp_grandmaster_id.from_uint64(time.grandmaster);
        info.propagation_delay =
            static_cast<uint32_t>(std::clamp<int64_t>(time.link_delay, 0, std::numeric_limits<uint32_t>::max()));
        info.gptp_domain_number = GPTP_DOMAIN;
        info.flags = aem::avb_info_flags::SRP_ENABLED | (HAS_CLOCK ? aem::avb_info_flags::GPTP_ENABLED : 0U) |
            (time.is_capable ? aem::avb_info_flags::AS_CAPABLE : 0U);
        info.msrp_mappings.push_back({
            .traffic_class = domain.sr_class_id, .priority = domain.sr_class_priority, .vlan_id = domain.sr_class_vid});
        return info;
    }

    /// Whether an AVDECC controller has locked the entity, and so what another asks is refused.
    [[nodiscard]] auto is_locked_out(Eui64 const& controller) const -> bool
    {
        return aem_.is_locked() && aem_.locking_controller() != controller;
    }

    static auto match(MilanSrpParameters const& stream) -> nanoavb::TalkerMatch
    {
        return {.dest_address = stream.stream_dest_mac, .vlan_id = stream.stream_vlan_id};
    }

    template <typename Stream>
    static auto represent(Stream const& stream) -> avb_stream
    {
        avb_stream result{.id = stream.stream_id.to_uint64(), .mac = {}, .vlan = stream.stream_vlan_id, .offset = 0};
        std::ranges::copy(stream.stream_dest_mac.value, result.mac);
        return result;
    }

    /// An output's stream, as the network now carries it.
    [[nodiscard]] auto talker_stream(uint16_t const index) const -> MilanTalkerStream
    {
        auto stream = outputs_[index];
        stream.stream_vlan_id = msrp_.domain().sr_class_vid;
        return stream;
    }

    void srp_changed(TimePoint const now)
    {
        for (auto& input : inputs_) {
            input.on_srp_changed(now);
        }
    }

    /// What the network says of the stream that an input has settled on.
    [[nodiscard]] auto registered(MilanSrpParameters const& stream) const -> std::optional<nanoavb::RegisteredTalker>
    {
        return is_up_ ? msrp_.registered_talker(stream_id(stream.stream_id), match(stream)) : std::nullopt;
    }

    auto ask(uint16_t const input, AcmpCommandResponse command, uint8_t const type, TimePoint const now) -> uint8_t
    {
        command.init_command(type);
        command.controller_entity_id = id_;
        command.listener_entity_id = id_;
        command.listener_unique_id = input;
        own_status_ = ACMP_STATUS_LISTENER_MISBEHAVING;
        inputs_[input].on_command(command, is_locked_out(id_), now);
        return own_status_;
    }

    void receive_avtp(Eui48 const& from, std::span<uint8_t const> const payload, TimePoint const now)
    {
        if (payload.front() == AvtpSubtype::aecp) {
            aem_.set_event_time(now);
            (void)aem_.process_packet(from, payload, id_);
        } else if (payload.front() == AvtpSubtype::adp) {
            auto const pdu = read<AdpDu>(payload, AdpDu::LENGTH);
            if (pdu && pdu->is_valid()) {
                advertiser_.receive_adpdu(*pdu, now);
                for (auto& input : inputs_) {
                    input.on_adp(*pdu, {.grandmaster_id = grandmaster_, .domain_number = GPTP_DOMAIN}, now);
                }
            }
        } else if (payload.front() == AvtpSubtype::acmp) {
            // the later, longer form has the earlier one at its start
            auto const pdu = read<AcmpCommandResponse>(payload, AcmpDu::LENGTH);
            if (pdu && pdu->is_command() && pdu->talker_entity_id == id_) {
                answer_as_talker(*pdu);
            }
            if (pdu && pdu->listener_entity_id == id_) {
                receive_as_listener(*pdu, now);
            }
        }
    }

    void receive_as_listener(AcmpCommandResponse const& pdu, TimePoint const now)
    {
        uint16_t const index = pdu.listener_unique_id.get();
        bool const is_input = index < INPUTS;
        switch (pdu.message_type()) {
            case ACMP_MESSAGE_TYPE_CONNECT_RX_COMMAND:
            case ACMP_MESSAGE_TYPE_DISCONNECT_RX_COMMAND:
            case ACMP_MESSAGE_TYPE_GET_RX_STATE_COMMAND:
                if (is_input) {
                    inputs_[index].on_command(pdu, is_locked_out(pdu.controller_entity_id), now);
                } else {
                    (void)listener_.tx_response(milan_unknown_sink_response(pdu));
                }
                break;
            case ACMP_MESSAGE_TYPE_CONNECT_TX_RESPONSE:
                if (is_input) {
                    inputs_[index].on_probe_response(pdu, now);
                }
                break;
            default:
                break;
        }
    }

    void answer_as_talker(AcmpCommandResponse const& command)
    {
        uint16_t const index = command.talker_unique_id.get();
        MilanTalkerStream stream{};
        MilanTalkerSource source{};
        if (index < OUTPUTS) {
            stream = talker_stream(index);
            source.stream = &stream;
            source.registering_failed = msrp_.talker_listener_asking_failed(stream_id(stream.stream_id));
        }
        if (auto const reply = milan_talker_response(command, source)) {
            (void)send(*reply);
        }
    }

    /// Streams are only for those who share a grandmaster, so says which it is.
    void follow_grandmaster()
    {
        if (auto const identity = clock_->grandmaster_identity(); identity != grandmaster_) {
            grandmaster_ = identity;
            interface_counters_.grandmaster_changed();
            path_.clear();
            advertiser_.set_gptp_info(identity, GPTP_DOMAIN);
            advertiser_.notify_entity_changed();
        }
    }

    /// Which clocks the grandmaster's time comes by, and this one, from an Announce that is followed.
    void follow_path(std::span<uint8_t const> const message)
    {
        auto const announce = read<gptp::AnnounceMessage>(message, gptp::AnnounceMessage::LENGTH);
        if (!announce || announce->header.message_type() != gptp::MESSAGE_TYPE_ANNOUNCE ||
            grandmaster_ == tsn::ClockIdentity{} || announce->grandmaster_identity != grandmaster_) {
            return;
        }
        path_ = announced_path(*announce, message.subspan(gptp::AnnounceMessage::LENGTH));
        path_.push_back(id_);
    }

    /// Declares what the network needs to know to carry the outputs. Milan would have this
    /// wait until a listener asks after the stream, and stop when none wants it.
    void declare(TimePoint const now)
    {
        (void)mvrp_.register_vlan(msrp_.domain().sr_class_vid, now);
        for (uint16_t i = 0; i < OUTPUTS; ++i) {
            (void)msrp_.talker_advertise(
                {
                    .stream_id = stream_id(outputs_[i].stream_id),
                    .dest_address = outputs_[i].stream_dest_mac,
                    .vlan_id = msrp_.domain().sr_class_vid,
                    .max_frame_size = frame_sizes_[i],
                    .max_interval_frames = 1,
                },
                now);
        }
    }

    auto send(AcmpCommandResponse const& pdu) -> bool
    {
        std::array<uint8_t, AcmpCommandResponse::LENGTH> buffer;
        return send(ieee::protocols::ATDECC_MULTICAST_MAC, ieee::protocols::ETHERTYPE_AVTP,
                    acmp_serialize_2016(pdu, buffer));
    }

    static auto send(Eui48 const& to, uint16_t const type, std::span<uint8_t const> const payload) -> bool
    {
        avb_send(to.value.data(), type, payload.data(), payload.size());
        return true;
    }

    Eui48 mac_;
    Eui64 id_;
    std::array<MilanTalkerStream, OUTPUTS> outputs_{};
    std::array<bool, OUTPUTS> is_output_wanted_{};
    /// What a frame of each has in it.
    std::array<uint16_t, OUTPUTS> frame_sizes_{STREAM_AUDIO_SIZE(STREAM_FIRST_RATE), STREAM_CLOCK_SIZE};
    bool is_declared_anew_{false};  ///< on the next tick, one of those having changed
    bool is_up_{false};
    /// The stream that each input's reservation is for.
    std::array<StreamId, INPUTS> attached_{};
    /// How an input answered the last that OCA asked of it.
    uint8_t own_status_{};
    /// Where the answer to a command that came by AECP goes, while it is being treated.
    nanoavb::MvuStreamInputCallbacks::Respond const* respond_{nullptr};
    std::minstd_rand random_;
    /// Zero when there is none, or no telling.
    tsn::ClockIdentity grandmaster_{};
    std::optional<gptp::GptpSlavePort> clock_{};
    /// The clocks that its time has come by, the last of which is this.
    nanoavb::AsPath path_{};
    avb_entity::AvbInterfaceCounters interface_counters_{};
    avb_entity::ClockDomainCounters domain_counters_{};  ///< locked while it goes by the source that it is to
    /// What an AVDECC controller has asked for since avb_take_identify().
    std::optional<bool> identify_asked_{};
    /// How long after its samples are made each output's are to be played, in nanoseconds.
    std::array<uint32_t, OUTPUTS> offsets_{AVB_PRESENTATION_OFFSET, AVB_PRESENTATION_OFFSET};
    MilanListenerEnv listener_{};
    std::array<MilanSink, INPUTS> inputs_{};
    nanoavb::NanoAvbAdpAdvertiser advertiser_;
    nanoavb::MsrpHandler<> msrp_;
    nanoavb::MvrpHandler mvrp_;
    /// How AVDECC controllers were last told that a stream was.
    struct Told
    {
        aem::AemStreamInfoPayload info{};
        uint64_t changes{0};
    };
    std::array<std::array<Told, STREAM_KINDS>, 2> told_{};
    std::array<MilanStreamInputNotified, INPUTS> told_inputs_{};
    nanoavb::AsPath told_path_{};
    uint32_t told_link_{0};
    uint32_t told_locks_{0};
    std::vector<uint8_t> descriptors_;
    /// What there is to read, and what of it has been changed: the rates that streams and the clock
    /// have are here, whoever set them.
    nanoavb::DescriptorStorageHandler model_;
    nanoavb::AemCommandHandler aem_;
    /// Which channels of the stream are played, as AVDECC controllers have mapped them.
    nanoavb::DynamicAudioMaps maps_{aem_.dynamic_mapping_room()};
};

std::optional<Entity> entity;

auto stream_type(bool const is_output) -> uint16_t
{
    return is_output ? aem::DESCRIPTOR_STREAM_OUTPUT : aem::DESCRIPTOR_STREAM_INPUT;
}

}  // namespace

uint64_t avb_start(uint8_t const mac[6], char const* const name, int64_t const now)
{
    Eui48 address;
    std::copy_n(mac, address.value.size(), address.value.begin());
    entity.emplace(address, describe_entity(address, name)).start(time(now));
    return entity->id();
}

void avb_set_link(bool const is_up, int64_t const now)
{
    entity->set_link(is_up, time(now));
}

void avb_receive(uint8_t const from[6], uint16_t const type, uint8_t const* const payload, size_t const len,
                 int64_t const received, int64_t const now)
{
    Eui48 address;
    std::copy_n(from, address.value.size(), address.value.begin());
    entity->receive(address, type, {payload, len}, received, time(now));
}

void avb_tick(int64_t const now)
{
    entity->tick(time(now));
}

uint8_t avb_bind(uint16_t const input, uint64_t const talker, uint16_t const talker_output, int64_t const now)
{
    Eui64 id;
    id.from_uint64(talker);
    return entity->bind(input, id, talker_output, time(now));
}

uint8_t avb_unbind(uint16_t const input, int64_t const now)
{
    return entity->unbind(input, time(now));
}

uint8_t avb_set_started(uint16_t const input, bool const started)
{
    return entity->set_started(input, started);
}

uint8_t avb_set_rate(uint32_t const rate, int64_t const now)
{
    return entity->set_rate(rate, time(now));
}

uint8_t avb_set_stream_rate(bool const is_output, uint16_t const index, uint32_t const rate, int64_t const now)
{
    return entity->set_stream_rate(stream_type(is_output), index, rate, time(now));
}

uint8_t avb_get_lock()
{
    return entity->lock_status();
}

bool avb_take_identify(bool* const is_active)
{
    auto const asked = entity->take_identify();
    *is_active = asked.value_or(false);
    return asked.has_value();
}

void avb_set_identifying(bool const is_active, int64_t const now)
{
    entity->set_identifying(is_active, time(now));
}

void avb_report_press(int64_t const now)
{
    entity->report_press(time(now));
}

uint32_t avb_get_rate()
{
    return entity->rate();
}

uint32_t avb_get_stream_rate(bool const is_output, uint16_t const index)
{
    return entity->stream_rate(stream_type(is_output), index);
}

uint16_t avb_get_stream_channels(bool const is_output, uint16_t const index)
{
    return entity->stream_channels(stream_type(is_output), index);
}

void avb_get_sources(uint16_t sources[STREAM_CHANNELS])
{
    std::ranges::copy(entity->sources(), sources);
}

uint16_t avb_get_clock_source()
{
    return entity->clock_source();
}

avb_input avb_get_input(uint16_t const input)
{
    return entity->input(input);
}

avb_stream avb_get_output(uint16_t const output)
{
    return entity->output(output);
}

bool avb_is_output_wanted(uint16_t const output)
{
    return entity->is_output_wanted(output);
}

avb_time avb_get_time()
{
    return entity->time_state();
}
