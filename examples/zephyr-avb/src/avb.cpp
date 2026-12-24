#include "avb.h"

#include "streams.h"

#include "statusbar/atdecc/atdecc_milan_acmp_sink.hpp"
#include "statusbar/atdecc/atdecc_milan_acmp_talker.hpp"
#include "statusbar/gptp/gptp_slave_port.hpp"
#include "statusbar/ieee/ieee_protocols.hpp"
#include "statusbar/nanoavb/nanoavb_adp.hpp"
#include "statusbar/nanoavb/nanoavb_srp.hpp"

#include <algorithm>
#include <array>
#include <chrono>
#include <cstring>
#include <optional>
#include <random>
#include <span>
#include <utility>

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

auto stream_id(Eui64 const& id) -> StreamId
{
    return std::bit_cast<StreamId>(id);
}

auto describe(Eui64 const& entity) -> aem::DescriptorEntity
{
    aem::DescriptorEntity descriptor{};
    descriptor.entity_id = entity;
    // not AEM_SUPPORTED: nothing here answers AECP, as OCA is how it is controlled
    descriptor.entity_capabilities =
        entity_capabilities::CLASS_A_SUPPORTED | (HAS_CLOCK ? entity_capabilities::GPTP_SUPPORTED : 0U);
    descriptor.talker_stream_sources = OUTPUTS;
    descriptor.talker_capabilities =
        talker_capabilities::IMPLEMENTED | talker_capabilities::AUDIO_SOURCE | talker_capabilities::MEDIA_CLOCK_SOURCE;
    descriptor.listener_stream_sinks = INPUTS;
    descriptor.listener_capabilities =
        listener_capabilities::IMPLEMENTED | listener_capabilities::AUDIO_SINK | listener_capabilities::MEDIA_CLOCK_SINK;
    return descriptor;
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
    explicit Entity(Eui48 const& mac)
        : mac_{mac}
        , id_{mac.to_modified_eui64()}
        , random_{static_cast<uint32_t>(id_.to_uint64())}
        , advertiser_{describe(id_)}
        , msrp_{srp::msrp::MsrpConfig{}}
        , mvrp_{srp::mvrp::MvrpConfig{}}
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
        listener_.tx_response = [this](AcmpCommandResponse const& pdu) {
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
    }

    [[nodiscard]] auto id() const -> uint64_t { return id_.to_uint64(); }

    void start(TimePoint const now)
    {
        if (clock_) {
            clock_->start(now, false);
        }
    }

    void set_link(bool const is_up, TimePoint const now)
    {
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
                receive_avtp(payload, now);
                break;
            case ieee::protocols::ETHERTYPE_GPTP:
                if (clock_) {
                    clock_->receive_frame(payload, received, now);
                    follow_grandmaster();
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

    void set_started(uint16_t const input, bool const started) { (void)inputs_[input].set_streaming_wait(!started); }

    void set_rate(uint32_t const rate, TimePoint const now)
    {
        frame_sizes_[STREAM_AUDIO] = static_cast<uint16_t>(STREAM_AUDIO_SIZE(rate));
        if (is_up_) {
            declare(now);
        }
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
        stream.offset = AVB_PRESENTATION_OFFSET;
        return stream;
    }

    [[nodiscard]] auto is_output_wanted(uint16_t const index) const -> bool
    {
        return is_up_ && is_output_wanted_[index];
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
        inputs_[input].on_command(command, false, now);
        return own_status_;
    }

    void receive_avtp(std::span<uint8_t const> const payload, TimePoint const now)
    {
        if (payload.front() == AvtpSubtype::adp) {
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
                    inputs_[index].on_command(pdu, false, now);
                } else {
                    (void)send(milan_unknown_sink_response(pdu));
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
            advertiser_.set_gptp_info(identity, GPTP_DOMAIN);
            advertiser_.notify_entity_changed();
        }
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
    bool is_up_{false};
    /// The stream that each input's reservation is for.
    std::array<StreamId, INPUTS> attached_{};
    /// How an input answered the last that OCA asked of it.
    uint8_t own_status_{};
    std::minstd_rand random_;
    /// Zero when there is none, or no telling.
    tsn::ClockIdentity grandmaster_{};
    std::optional<gptp::GptpSlavePort> clock_{};
    MilanListenerEnv listener_{};
    std::array<MilanSink, INPUTS> inputs_{};
    nanoavb::NanoAvbAdpAdvertiser advertiser_;
    nanoavb::MsrpHandler<> msrp_;
    nanoavb::MvrpHandler mvrp_;
};

std::optional<Entity> entity;

}  // namespace

uint64_t avb_start(uint8_t const mac[6], int64_t const now)
{
    Eui48 address;
    std::copy_n(mac, address.value.size(), address.value.begin());
    entity.emplace(address).start(time(now));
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

void avb_set_started(uint16_t const input, bool const started)
{
    entity->set_started(input, started);
}

void avb_set_rate(uint32_t const rate, int64_t const now)
{
    entity->set_rate(rate, time(now));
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
