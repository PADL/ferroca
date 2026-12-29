#include "platform.hpp"

#include "engine.h"
#include "launch.hpp"
#include "system.h"

#include <media_clock.h>
#include <player.h>

#include <algorithm>
#include <new>
#include <string_view>
#include <system_error>
#include <utility>

namespace {

using namespace padl;
using namespace padl::aes67;
using statusbar::Status;
using statusbar::StatusValue;
using statusbar::ip::IPv4Address;

constexpr size_t MAX_DATAGRAM = 1500;
/// How many datagrams a receiver is given at once. It asks again until there are no more.
constexpr size_t BATCH = 2;
/// How many others' sessions are remembered. There may be more on the network than fit here.
constexpr size_t MOST_SESSIONS = CONFIG_FERROCA_MOST_SESSIONS;

using Octets = std::array<uint8_t, 4>;

auto octets(IPv4Address const& address) noexcept -> Octets
{
    return {address.octet(0), address.octet(1), address.octet(2), address.octet(3)};
}

auto make_address(Octets const& octets) noexcept -> IPv4Address
{
    return {octets[0], octets[1], octets[2], octets[3]};
}

auto make_failure(int const negated_errno)
{
    return statusbar::failure(std::error_code{-negated_errno, std::generic_category()});
}

auto interface_address(uint8_t& prefix) noexcept -> IPv4Address
{
    Octets address{};
    system_get_address(address.data(), &prefix);
    return make_address(address);
}

class Input final : public ReceivePort
{
  public:
    explicit Input(platform::Socket socket) noexcept
        : socket_{std::move(socket)}
    {}

    auto receive(std::span<Datagram> const out) noexcept -> size_t override
    {
        size_t written = 0;
        while (written < std::min(out.size(), BATCH)) {
            auto& buffer = buffers_[written];
            Octets from{};
            uint16_t port = 0;
            int const size = udp_receive(socket_.get(), buffer.data(), buffer.size(), from.data(), &port);
            if (size < 0) {
                break;
            }
            out[written++] = {
                .payload = std::span<uint8_t const>{buffer}.first(static_cast<size_t>(size)),
                .source = {.address = make_address(from), .port = port}};
        }
        return written;
    }

  private:
    platform::Socket socket_;
    std::array<std::array<uint8_t, MAX_DATAGRAM>, BATCH> buffers_{};
};

/// Sends each packet at once, there being one every tick, or has the hardware do so in time.
class Output final : public SendPort
{
  public:
    Output(platform::Socket socket, SendPlan const& plan) noexcept
        : socket_{std::move(socket)}
        , to_{octets(plan.destination.address)}
        , port_{plan.destination.port}
        , format_{plan.format}
    {}

    auto send_rendered(rtp::RtpHeader const& header, size_t const length, PayloadRenderer const& render) noexcept
        -> bool override
    {
        return send_rendered_at(header, length, render, 0);
    }

    auto send_rendered_at(
        rtp::RtpHeader const& header,
        size_t const length,
        PayloadRenderer const& render,
        uint64_t const departure) noexcept -> bool override
    {
        auto const offset = rtp::serialize_rtp_header(header, length, std::span{buffer_});
        if (!offset || !render(std::span{buffer_}.subspan(*offset, length))) {
            return false;
        }
        uint64_t const launch = departure == 0 ? 0 : launch_time(format_, header.timestamp, departure);
        refused_ += udp_send(socket_.get(), buffer_.data(), *offset + length, to_.data(), port_, launch) ? 0 : 1;
        return true;
    }

    auto flush() noexcept -> size_t override { return std::exchange(refused_, 0); }

  private:
    platform::Socket socket_;
    Octets to_;
    uint16_t port_;
    StreamFormat format_;
    size_t refused_{0};
    std::array<uint8_t, MAX_DATAGRAM> buffer_{};
};

class ZephyrTransport final : public Transport
{
  public:
    [[nodiscard]] auto local_address() const noexcept -> IPv4Address override
    {
        uint8_t prefix = 0;
        return interface_address(prefix);
    }

    [[nodiscard]] auto local_mac() const noexcept -> std::optional<statusbar::ieee::Eui48> override
    {
        std::array<uint8_t, 6> octets{};
        system_get_mac(octets.data());
        uint64_t value = 0;
        for (uint8_t const octet : octets) {
            value = value << 8U | octet;
        }
        statusbar::ieee::Eui48 mac;
        mac.from_uint64(value);
        return mac;
    }

    [[nodiscard]] auto open_receive(Endpoint const& destination) -> StatusValue<std::unique_ptr<ReceivePort>> override
    {
        int const fd = udp_open_receiver(octets(destination.address).data(), destination.port);
        if (fd < 0) {
            return make_failure(fd);
        }
        return std::make_unique<Input>(platform::Socket{fd});
    }

    /// This has to be told what is in the packets, to say when they are to go.
    [[nodiscard]] auto open_send(SendOptions const& /*options*/) -> StatusValue<std::unique_ptr<SendPort>> override
    {
        return statusbar::failure(std::errc::operation_not_supported);
    }

    [[nodiscard]] auto open_send_stream(SendPlan const& plan) -> StatusValue<std::unique_ptr<SendPort>> override
    {
        if (plan.vlan) {
            return statusbar::failure(std::errc::operation_not_supported);
        }
        int const fd = udp_open_sender(plan.ttl, plan.dscp);
        if (fd < 0) {
            return make_failure(fd);
        }
        return std::make_unique<Output>(platform::Socket{fd}, plan);
    }
};

}  // namespace

bool engine_read_clock(char const* /*path*/, int64_t* const ahead) noexcept
{
    uint64_t least = UINT64_MAX;
    uint64_t there = 0;
    // it is halfway between, or nearly if it was read quickly
    for (int i = 0; i < 5; ++i) {
        uint64_t const before = system_ns();
        there = ptp_now();
        uint64_t const took = system_ns() - before;
        if (took < least) {
            least = took;
            *ahead = static_cast<int64_t>(there - before - took / 2);
        }
    }
    return there != 0;
}

namespace platform {

Mutex::Mutex()
    : lock_{lock_new()}
{
    if (lock_ == nullptr) {
        throw std::bad_alloc{};
    }
}

Mutex::~Mutex()
{
    lock_free(lock_);
}

void Mutex::lock() noexcept
{
    (void)lock_take(lock_, true);
}

auto Mutex::try_lock() noexcept -> bool
{
    return lock_take(lock_, false);
}

void Mutex::unlock() noexcept
{
    lock_give(lock_);
}

auto local_ns() noexcept -> uint64_t
{
    return system_ns();
}

auto ptp_ns() noexcept -> uint64_t
{
    return system_ns();
}

auto open_transport(char const* /*interface*/, bool /*is_timed*/) -> StatusValue<std::unique_ptr<Transport>>
{
    return std::make_unique<ZephyrTransport>();
}

auto prefix_length(IPv4Address const& /*address*/) noexcept -> uint8_t
{
    uint8_t prefix = 0;
    (void)interface_address(prefix);
    return prefix;
}

Socket::~Socket()
{
    if (fd_ >= 0) {
        udp_close(fd_);
    }
}

Socket::Socket(Socket&& other) noexcept
    : fd_{std::exchange(other.fd_, -1)}
{}

Announcer::Announcer(Socket socket, IPv4Address const& from) noexcept
    : socket_{std::move(socket)}
    , from_{from}
{}

auto Announcer::announce(std::string const& /*key*/, sdp::Session const& session) -> Status
{
    std::string sdp = sdp::to_string(session);
    if (sap::sap_packet_length(sdp) > MAX_DATAGRAM) {
        return statusbar::failure(std::errc::message_size);
    }
    if (sdp != sdp_) {
        sdp_ = std::move(sdp);
        // a changed session has another, and zero is none
        auto const hash = static_cast<uint16_t>(std::hash<std::string>{}(sdp_));
        hash_ = hash == hash_ || hash == 0 ? static_cast<uint16_t>(hash_ % UINT16_MAX + 1) : hash;
        next_ns_ = 0;
    }
    return statusbar::success();
}

auto Announcer::withdraw(std::string const& /*key*/) -> Status
{
    auto const sdp = std::exchange(sdp_, {});
    return sdp.empty() ? statusbar::success() : send(true, sap::origin_line(sdp));
}

void Announcer::tick(int64_t const now_ns)
{
    if (!sdp_.empty() && now_ns >= next_ns_) {
        next_ns_ = now_ns + sap::SapAnnouncer::INTERVAL_NS;
        (void)send(false, sdp_);
    }
}

auto Announcer::send(bool const is_deletion, std::string_view const sdp) -> Status
{
    sap::SapHeader header{};
    header.init(is_deletion, hash_, from_);
    std::vector<uint8_t> packet(sap::sap_packet_length(sdp));
    auto const length = sap::serialize_sap_packet(header, sdp, packet);
    if (!length) {
        return statusbar::failure(length.error());
    }
    auto const group = octets(sap::SapAnnouncer::GROUP);
    if (!udp_send(socket_.get(), packet.data(), *length, group.data(), sap::SapAnnouncer::PORT, 0)) {
        return statusbar::failure(std::errc::io_error);
    }
    return statusbar::success();
}

Discovery::Discovery(Socket socket) noexcept
    : socket_{std::move(socket)}
{}

void Discovery::on_ready(int64_t const now_ns)
{
    // no more than some at once, as the device has other things to do
    for (int i = 0; i < 8; ++i) {
        Octets from{};
        uint16_t port = 0;
        int const size = udp_receive(socket_.get(), packet_.data(), packet_.size(), from.data(), &port);
        if (size < 0) {
            return;
        }
        auto const message = sap::SapDirectory::admit(std::span{packet_}.first(static_cast<size_t>(size)), make_address(from));
        if (!message) {
            continue;
        }
        auto const line = sap::read_origin_line(message->sdp);
        bool const is_known = line && std::ranges::contains(directory_.entries(), line->key, &sap::SapDirectory::Entry::key);
        if (!is_known && !message->deletion && directory_.entries().size() >= MOST_SESSIONS) {
            continue;
        }
        if (auto const event = directory_.handle(*message, now_ns); event && handler_) {
            handler_(*event);
        }
    }
}

void Discovery::tick(int64_t const now_ns)
{
    for (auto const& event : directory_.expire(now_ns)) {
        if (handler_) {
            handler_(event);
        }
    }
}

auto open_announcer(char const* /*interface*/, IPv4Address const& from) -> StatusValue<std::unique_ptr<Announcer>>
{
    int const fd = udp_open_sender(sdp::Connection::DEFAULT_MULTICAST_TTL, 0);
    if (fd < 0) {
        return make_failure(fd);
    }
    return std::make_unique<Announcer>(Socket{fd}, from);
}

auto open_discovery(char const* /*interface*/) -> StatusValue<std::unique_ptr<Discovery>>
{
    int const fd = udp_open_receiver(Octets{}.data(), sap::SapAnnouncer::PORT);
    if (fd < 0) {
        return make_failure(fd);
    }
    Socket socket{fd};
    for (size_t i = 0; i < sap::SapReceiver::GROUPS.size(); ++i) {
        int const joined = udp_join(fd, octets(sap::SapReceiver::GROUPS[i]).data());
        // the first is AES67's own
        if (joined < 0 && i == 0) {
            return make_failure(joined);
        }
    }
    return std::make_unique<Discovery>(std::move(socket));
}

AudioThread::AudioThread(std::function<void()> tick)
    : tick_{std::move(tick)}
{
    audio_start([](void* const self) { static_cast<AudioThread*>(self)->tick_(); }, this);
}

AudioThread::~AudioThread()
{
    audio_stop();
}

auto Player::open(char const* const name, uint16_t /*channels*/) -> StatusValue<std::unique_ptr<Player>>
{
    player_open(name);
    return std::make_unique<Player>();
}

auto Player::write(std::span<Sample const> const frame) noexcept -> bool
{
    player_write(frame.data(), frame.size());
    return true;
}

auto Player::lead_us() const noexcept -> uint32_t
{
    return player_lead() / 1000;
}

void Player::end_tick(int64_t const ahead, uint64_t const next) noexcept
{
    media_clock clock{};
    media_clock_follow_ptp(&clock, rate_);
    sound_time now{.index = 0, .fraction = 0, .next = next, .ticks = 0};
    uint64_t const time = system_ns_and_ticks(&now.ticks) + static_cast<uint64_t>(ahead);
    now.index = media_clock_position(&clock, time, &now.fraction);
    player_tick(&now);
}

auto Player::set_rate(uint32_t const rate) noexcept -> Status
{
    if (int const error = player_set_rate(rate); error < 0) {
        return make_failure(error);
    }
    rate_ = rate;
    return statusbar::success();
}

}  // namespace platform
