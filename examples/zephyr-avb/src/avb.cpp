#include "avb.h"

#include "statusbar/atdecc/atdecc_acmp_milan_listener.hpp"
#include "statusbar/atdecc/atdecc_acmp_milan_talker.hpp"
#include "statusbar/gptp/gptp_slave_port.hpp"
#include "statusbar/ieee/ieee_protocols.hpp"
#include "statusbar/nanoavb/nanoavb_adp.hpp"
#include "statusbar/nanoavb/nanoavb_srp.hpp"

#include <algorithm>
#include <array>
#include <chrono>
#include <cstring>
#include <optional>
#include <span>

namespace {

using namespace statusbar;
using namespace statusbar::atdecc;
using ieee::Eui48;
using ieee::Eui64;
using sm::TimePoint;
using tsn::StreamId;

constexpr size_t HEADER = 14;
constexpr uint16_t INPUT = 0;
constexpr uint16_t OUTPUT = 0;
constexpr uint8_t GPTP_DOMAIN = 0;
/// A 2-channel, 48 kHz, 32-bit AAF frame: its AVTP header and 6 samples of each.
constexpr uint16_t MAX_FRAME_SIZE = 24 + 2 * 6 * 4;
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
    descriptor.talker_stream_sources = 1;
    descriptor.talker_capabilities = talker_capabilities::IMPLEMENTED | talker_capabilities::AUDIO_SOURCE;
    descriptor.listener_stream_sinks = 1;
    descriptor.listener_capabilities = listener_capabilities::IMPLEMENTED | listener_capabilities::AUDIO_SINK;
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
    // the test's switch is software, and slower to answer than any cable is long
    config.neighbor_prop_delay_threshold_ns = 5'000'000;
#endif
    return config;
}

class Entity
{
  public:
    explicit Entity(Eui48 const& mac)
        : mac_{mac}
        , id_{mac.to_modified_eui64()}
        , listener_{id_, 1}
        , advertiser_{describe(id_)}
        , msrp_{nanoavb::milan_msrp_config(nanoavb::entity_msrp_config(1, 1))}
        , mvrp_{nanoavb::milan_mvrp_config({})}
    {
        // MAAP would find an address that nobody else has. This is from the range that it
        // leaves alone, and unique among entities whose MACs end differently.
        output_.dest_mac = Eui48{0x91, 0xe0, 0xf0, 0x00, 0xfe, mac.value.back()};
        output_.stream_id.from_uint64(mac.to_uint64() << 16U | OUTPUT);

        listener_.set_send([this](AcmpCommandResponse const& pdu) { return send(pdu); });
        listener_.set_on_settled([this](uint16_t, MilanSinkStream const& stream, TimePoint const at) {
            (void)msrp_.listener_attach(stream_id(stream.stream_id), at, match(stream));
            follow_registration(at);
        });
        listener_.set_on_unsettled([this](uint16_t, MilanSinkStream const& was, TimePoint const at) {
            (void)msrp_.listener_withdraw(stream_id(was.stream_id), at);
        });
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
        msrp_.set_adopt_domain(true);
        msrp_.set_instant_leave(true);
        msrp_.set_listener_waits_for_talker(true);
        msrp_.set_on_remote_talker([this](StreamId const&, TimePoint const at) { follow_registration(at); });
        msrp_.set_on_talker_listener(
            [this](StreamId const&, bool const ready, TimePoint) { is_output_wanted_ = ready; });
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
        if (is_up) {
            if (was_up_) {  // what was said meanwhile was lost
                msrp_.rejoin(now);
                mvrp_.leave_all(now);
            }
            was_up_ = true;
            (void)msrp_.return_to_configured_domain(now);
            (void)msrp_.declare_domain(now);
            declare(now);
            advertiser_.link_up(now);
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
            listener_.set_registration(INPUT, MilanTalkerRegistration::none, now);
        }
    }

    void receive(std::span<uint8_t const> const frame, int64_t const received, TimePoint const now)
    {
        // some of what is sent comes back
        if (frame.size() <= HEADER || std::ranges::equal(frame.subspan(6, 6), mac_.value)) {
            return;
        }
        auto const payload = frame.subspan(HEADER);
        switch (frame[12] << 8U | frame[13]) {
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
                    follow_grandmaster(now);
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
            follow_grandmaster(now);
        }
        listener_.tick(now);
        advertiser_.tick(now);
        msrp_.tick(now);
        mvrp_.tick(now);
    }

    auto bind(MilanBindRequest request, TimePoint const now) -> uint8_t
    {
        request.controller_entity_id = id_;
        uint8_t result = ACMP_STATUS_LISTENER_UNKNOWN_ID;
        (void)listener_.bind_stream(INPUT, request, now, [&result](uint8_t const status) { result = status; });
        return result;
    }

    auto unbind(TimePoint const now) -> uint8_t
    {
        uint8_t result = ACMP_STATUS_LISTENER_UNKNOWN_ID;
        (void)listener_.unbind_stream(INPUT, id_, now, [&result](uint8_t const status) { result = status; });
        return result;
    }

    void set_started(bool const started) { (void)listener_.set_started(INPUT, started); }

    [[nodiscard]] auto input() const -> avb_input
    {
        auto const& sink = *listener_.sink(INPUT);
        avb_input input{};
        if (!sink.bound()) {
            return input;
        }
        input.talker = sink.binding.talker_entity_id.to_uint64();
        input.talker_output = sink.binding.talker_unique_id;
        input.started = sink.binding.started;
        input.acmp_status = sink.acmp_status;
        input.progress = sink.state == MilanSinkState::prb_w_avail ? AVB_AWAITING_TALKER : AVB_PROBING;
        if (sink.settled()) {
            auto const id = stream_id(sink.stream.stream_id);
            input.stream = represent(sink.stream);
            input.progress = AVB_UNRESERVED;
            if (sink.registration == MilanTalkerRegistration::advertise) {
                input.progress = AVB_RESERVED;
                if (auto const* const talker = msrp_.peer_talker_advertise(id)) {
                    input.latency = talker->accumulated_latency.get();
                }
            } else if (auto const* const failed = msrp_.peer_talker_failed(id)) {
                input.failure_bridge = failed->failure_bridge_id.to_uint64();
                input.failure_code = failed->failure_code.get();
            }
        }
        return input;
    }

    [[nodiscard]] auto output() const -> avb_stream
    {
        auto stream = output_;
        stream.vlan_id = msrp_.domain().sr_class_vid;
        return represent(stream);
    }

    [[nodiscard]] auto is_output_wanted() const -> bool { return is_output_wanted_; }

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
    static auto match(MilanSinkStream const& stream) -> nanoavb::TalkerMatch
    {
        return {.destination = stream.dest_mac, .vid = stream.vlan_id};
    }

    static auto represent(MilanSinkStream const& stream) -> avb_stream
    {
        avb_stream result{.id = stream.stream_id.to_uint64(), .mac = {}, .vlan = stream.vlan_id};
        std::ranges::copy(stream.dest_mac.value, result.mac);
        return result;
    }

    void receive_avtp(std::span<uint8_t const> const payload, TimePoint const now)
    {
        if (payload.front() == AvtpSubtype::adp) {
            auto const pdu = read<AdpDu>(payload, AdpDu::LENGTH);
            if (pdu && pdu->is_valid()) {
                advertiser_.receive_adpdu(*pdu, now);
                listener_.receive_adp(*pdu, grandmaster_, GPTP_DOMAIN, now);
            }
        } else if (payload.front() == AvtpSubtype::acmp) {
            // the later, longer form has the earlier one at its start
            auto const pdu = read<AcmpCommandResponse>(payload, AcmpDu::LENGTH);
            if (pdu && !listener_.receive(*pdu, now)) {
                answer_as_talker(*pdu);
            }
        }
    }

    void answer_as_talker(AcmpCommandResponse const& command)
    {
        if (!command.is_command() || command.talker_entity_id != id_) {
            return;
        }
        std::optional<MilanTalkerSource> source;
        if (command.talker_unique_id.get() == OUTPUT) {
            source = MilanTalkerSource{
                .stream_id = output_.stream_id,
                .stream_dest_mac = output_.dest_mac,
                .stream_vlan_id = msrp_.domain().sr_class_vid,
                .dest_mac_valid = true,
            };
        }
        if (auto const reply = milan_talker_respond(command, source ? &*source : nullptr, 0)) {
            (void)send(reply->response);
        }
    }

    /// Streams are only for those who share a grandmaster, so says which it is.
    void follow_grandmaster(TimePoint const now)
    {
        if (auto const identity = clock_->grandmaster_identity(); identity != grandmaster_) {
            grandmaster_ = identity;
            advertiser_.set_gptp_info(identity, GPTP_DOMAIN, now);
        }
    }

    /// Declares what the network needs to know to carry the output. Milan would have this
    /// wait until a listener asks after the stream, and stop when none wants it.
    void declare(TimePoint const now)
    {
        (void)mvrp_.register_vlan(msrp_.domain().sr_class_vid, now);
        (void)msrp_.talker_advertise(
            {
                .stream_id = stream_id(output_.stream_id),
                .dest_address = output_.dest_mac,
                .vlan_id = msrp_.domain().sr_class_vid,
                .max_frame_size = MAX_FRAME_SIZE,
                .max_interval_frames = 1,
            },
            now);
    }

    /// Tells the input what the network says of the stream it has settled on.
    void follow_registration(TimePoint const now)
    {
        auto const& sink = *listener_.sink(INPUT);
        if (!sink.settled()) {
            return;
        }
        auto const id = stream_id(sink.stream.stream_id);
        auto registration = MilanTalkerRegistration::none;
        if (msrp_.talker_failed_registered(id, match(sink.stream))) {
            registration = MilanTalkerRegistration::failed;
        } else if (msrp_.talker_advertise_registered(id, match(sink.stream))) {
            registration = MilanTalkerRegistration::advertise;
        }
        listener_.set_registration(INPUT, registration, now);
    }

    auto send(AcmpCommandResponse const& pdu) -> bool
    {
        std::array<uint8_t, AcmpCommandResponse::LENGTH> buffer;
        return send(ieee::protocols::ATDECC_MULTICAST_MAC, ieee::protocols::ETHERTYPE_AVTP,
                    acmp_serialize_2016(pdu, buffer));
    }

    auto send(Eui48 const& to, uint16_t const type, std::span<uint8_t const> const payload) -> bool
    {
        std::array<uint8_t, 1514> frame;
        if (payload.size() > frame.size() - HEADER) {
            return false;
        }
        auto out = std::ranges::copy(to.value, frame.begin()).out;
        out = std::ranges::copy(mac_.value, out).out;
        *out++ = static_cast<uint8_t>(type >> 8U);
        *out++ = static_cast<uint8_t>(type);
        std::ranges::copy(payload, out);
        avb_send(frame.data(), HEADER + payload.size());
        return true;
    }

    Eui48 mac_;
    Eui64 id_;
    MilanSinkStream output_{};
    bool is_output_wanted_{false};
    bool was_up_{false};
    /// Zero when there is none, or no telling.
    tsn::ClockIdentity grandmaster_{};
    std::optional<gptp::GptpSlavePort> clock_{};
    MilanListener listener_;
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

void avb_receive(uint8_t const* const frame, size_t const len, int64_t const received, int64_t const now)
{
    entity->receive({frame, len}, received, time(now));
}

void avb_tick(int64_t const now)
{
    entity->tick(time(now));
}

uint8_t avb_bind(uint64_t const talker, uint16_t const talker_output, int64_t const now)
{
    MilanBindRequest request{.talker_unique_id = talker_output, .streaming_wait = true};
    request.talker_entity_id.from_uint64(talker);
    return entity->bind(request, time(now));
}

uint8_t avb_unbind(int64_t const now)
{
    return entity->unbind(time(now));
}

void avb_set_started(bool const started)
{
    entity->set_started(started);
}

avb_input avb_get_input()
{
    return entity->input();
}

avb_stream avb_get_output()
{
    return entity->output();
}

bool avb_is_output_wanted()
{
    return entity->is_output_wanted();
}

avb_time avb_get_time()
{
    return entity->time_state();
}
