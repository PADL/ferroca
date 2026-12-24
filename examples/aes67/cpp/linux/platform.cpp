#include "platform.hpp"

#include "engine.h"
#include "launch.hpp"
#include "padl/aes67/aes67_socket.hpp"
#include "padl/aes67/aes67_udp_transport.hpp"
#include "padl/rtp/rtp_header.hpp"

#include <algorithm>
#include <bit>
#include <cerrno>
#include <chrono>
#include <cstring>
#include <ctime>
#include <fcntl.h>
#include <ifaddrs.h>
#include <linux/net_tstamp.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <pthread.h>
#include <system_error>
#include <unistd.h>
#include <utility>

namespace {

/// Frames that can be waiting to be written: a second's, at the most that there are of them.
constexpr size_t MOST_WAITING = 96000;
constexpr long TICK_NS = 1'000'000;
constexpr uint64_t SECOND_NS = 1'000'000'000;

auto read_ns(clockid_t const clock) noexcept -> uint64_t
{
    timespec time{};
    clock_gettime(clock, &time);
    return static_cast<uint64_t>(time.tv_sec) * SECOND_NS + static_cast<uint64_t>(time.tv_nsec);
}

using namespace padl;
using namespace padl::aes67;
using statusbar::StatusValue;

/// Sends each packet with its launch time, by SO_TXTIME. The interface has to have a queueing
/// discipline that keeps them until then: see README.md.
class TimedOutput final : public SendPort
{
  public:
    /// For `tc` to tell them by. No IP type of service is given this one, so nothing else has it.
    static constexpr int PRIORITY = 5;

    TimedOutput(statusbar::net::FileDescriptor fd, SendPlan const& plan) noexcept
        : fd_{std::move(fd)}
        , destination_{statusbar::net::ipv4_sockaddr_in(plan.destination.address, plan.destination.port)}
        , format_{plan.format}
    {}

    auto send_rendered(rtp::RtpHeader const& header, size_t const length, PayloadRenderer const& render) noexcept
        -> bool override
    {
        return send_rendered_at(header, length, render, platform::ptp_ns());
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
        // one whose time has passed when it gets there is thrown away, not sent late
        uint64_t const launch = std::max(
            launch_time(format_, header.timestamp, departure), platform::ptp_ns() + LEAST_LEFT_NS);
        refused_ += send(*offset + length, launch) ? 0 : 1;
        return true;
    }

    auto flush() noexcept -> size_t override { return std::exchange(refused_, 0); }

  private:
    static constexpr uint64_t LEAST_LEFT_NS = 100'000;

    [[nodiscard]] auto send(size_t const size, uint64_t const launch) noexcept -> bool
    {
        iovec part{.iov_base = buffer_.data(), .iov_len = size};
        alignas(cmsghdr) std::array<std::byte, CMSG_SPACE(sizeof(launch))> control{};
        msghdr message{};
        message.msg_name = &destination_;
        message.msg_namelen = sizeof(destination_);
        message.msg_iov = &part;
        message.msg_iovlen = 1;
        message.msg_control = control.data();
        message.msg_controllen = control.size();
        cmsghdr* const header = CMSG_FIRSTHDR(&message);
        header->cmsg_level = SOL_SOCKET;
        header->cmsg_type = SCM_TXTIME;
        header->cmsg_len = CMSG_LEN(sizeof(launch));
        std::memcpy(CMSG_DATA(header), &launch, sizeof(launch));
        return ::sendmsg(fd_.get(), &message, MSG_DONTWAIT) == static_cast<ssize_t>(size);
    }

    statusbar::net::FileDescriptor fd_;
    sockaddr_in destination_;
    StreamFormat format_;
    size_t refused_{0};
    std::array<uint8_t, UdpTransport::MAX_DATAGRAM> buffer_{};
};

/// A UdpTransport, but for how it sends.
class TimedTransport final : public Transport
{
  public:
    TimedTransport(std::unique_ptr<UdpTransport> udp, InterfaceInfo interface) noexcept
        : udp_{std::move(udp)}
        , interface_{std::move(interface)}
    {}

    [[nodiscard]] auto local_address() const noexcept -> statusbar::ip::IPv4Address override { return udp_->local_address(); }
    [[nodiscard]] auto local_mac() const noexcept -> std::optional<statusbar::ieee::Eui48> override { return udp_->local_mac(); }
    [[nodiscard]] auto is_local_address(statusbar::ip::IPv4Address const& address) const noexcept -> bool override
    {
        return udp_->is_local_address(address);
    }
    [[nodiscard]] auto open_receive(Endpoint const& destination) -> StatusValue<std::unique_ptr<ReceivePort>> override
    {
        return udp_->open_receive(destination);
    }
    [[nodiscard]] auto open_receive_from(Endpoint const& destination, statusbar::ip::IPv4Address const& source)
        -> StatusValue<std::unique_ptr<ReceivePort>> override
    {
        return udp_->open_receive_from(destination, source);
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
        auto fd = open_send_socket(
            interface_, {.destination = plan.destination, .ttl = plan.ttl, .dscp = plan.dscp, .vlan = {}});
        if (!fd) {
            return statusbar::failure(fd.error());
        }
        sock_txtime const timed{.clockid = CLOCK_TAI, .flags = 0};
        int const priority = TimedOutput::PRIORITY;
        if (::setsockopt(fd->get(), SOL_SOCKET, SO_TXTIME, &timed, sizeof(timed)) != 0 ||
            ::setsockopt(fd->get(), SOL_SOCKET, SO_PRIORITY, &priority, sizeof(priority)) != 0) {
            return statusbar::failure(std::error_code{errno, std::generic_category()});
        }
        return std::make_unique<TimedOutput>(std::move(*fd), plan);
    }

  private:
    std::unique_ptr<UdpTransport> udp_;
    InterfaceInfo interface_;
};

}  // namespace

bool engine_read_clock(char const* const path, int64_t* const ahead_of_utc) noexcept
{
    int const fd = ::open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    // as the kernel numbers the clocks that are files
    auto const clock = static_cast<clockid_t>(~static_cast<unsigned>(fd) << 3U | 3U);
    timespec time{};
    bool const is_clock = clock_gettime(clock, &time) == 0;
    uint64_t least = UINT64_MAX;
    // it is halfway between, or nearly if it was read quickly
    for (int i = 0; is_clock && i < 10; ++i) {
        uint64_t const before = read_ns(CLOCK_REALTIME);
        uint64_t const there = read_ns(clock);
        uint64_t const took = read_ns(CLOCK_REALTIME) - before;
        if (took < least) {
            least = took;
            *ahead_of_utc = static_cast<int64_t>(there - before - took / 2);
        }
    }
    ::close(fd);
    return is_clock;
}

bool engine_knows_tai() noexcept
{
    // they are read one after the other, but tens of seconds apart
    uint64_t const utc = platform::local_ns();
    return platform::ptp_ns() / SECOND_NS > utc / SECOND_NS + 1;
}

namespace platform {

auto local_ns() noexcept -> uint64_t
{
    return read_ns(CLOCK_REALTIME);
}

auto ptp_ns() noexcept -> uint64_t
{
    return read_ns(CLOCK_TAI);
}

auto open_transport(char const* const interface, bool const is_timed) -> StatusValue<std::unique_ptr<padl::aes67::Transport>>
{
    auto transport = padl::aes67::UdpTransport::open(interface);
    if (!transport) {
        return statusbar::failure(transport.error());
    }
    if (!is_timed) {
        return std::move(*transport);
    }
    auto info = padl::aes67::find_interface(interface);
    if (!info) {
        return statusbar::failure(info.error());
    }
    return std::make_unique<TimedTransport>(std::move(*transport), std::move(*info));
}

auto open_announcer(char const* const interface, statusbar::ip::IPv4Address const& from) -> StatusValue<std::unique_ptr<Announcer>>
{
    return Announcer::open(::if_nametoindex(interface), from);
}

auto open_discovery(char const* const interface) -> StatusValue<std::unique_ptr<Discovery>>
{
    return Discovery::open(::if_nametoindex(interface));
}

auto prefix_length(statusbar::ip::IPv4Address const& address) noexcept -> uint8_t
{
    uint8_t prefix = 32;
    ifaddrs* all = nullptr;
    if (getifaddrs(&all) != 0) {
        return prefix;
    }
    for (auto const* one = all; one != nullptr; one = one->ifa_next) {
        if (one->ifa_addr == nullptr || one->ifa_netmask == nullptr || one->ifa_addr->sa_family != AF_INET) {
            continue;
        }
        sockaddr_in is{};
        sockaddr_in mask{};
        std::memcpy(&is, one->ifa_addr, sizeof(is));
        std::memcpy(&mask, one->ifa_netmask, sizeof(mask));
        if (statusbar::net::ipv4_endpoint(is).address == address) {
            prefix = static_cast<uint8_t>(std::popcount(mask.sin_addr.s_addr));
        }
    }
    freeifaddrs(all);
    return prefix;
}

AudioThread::AudioThread(std::function<void()> tick)
    : tick_{std::move(tick)}
    , thread_{[this] { run(); }}
{
    sched_param const priority{.sched_priority = 50};
    is_realtime_ = pthread_setschedparam(thread_.native_handle(), SCHED_FIFO, &priority) == 0;
}

AudioThread::~AudioThread()
{
    is_closing_ = true;
    thread_.join();
}

void AudioThread::run() noexcept
{
    timespec next{};
    clock_gettime(CLOCK_MONOTONIC, &next);
    while (!is_closing_) {
        next.tv_nsec += TICK_NS;
        if (next.tv_nsec >= static_cast<long>(SECOND_NS)) {
            next.tv_nsec -= static_cast<long>(SECOND_NS);
            ++next.tv_sec;
        }
        clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next, nullptr);
        tick_();
    }
}

auto Player::open(char const* const path, uint16_t const channels) -> StatusValue<std::unique_ptr<Player>>
{
    int const fd = ::open(path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0666);
    if (fd < 0) {
        return statusbar::failure(std::error_code{errno, std::generic_category()});
    }
    return std::make_unique<Player>(fd, channels);
}

Player::Player(int const fd, uint16_t const channels)
    : fd_{fd}
    , ring_(MOST_WAITING * channels)
    , thread_{[this] { run(); }}
{}

Player::~Player()
{
    is_closing_ = true;
    thread_.join();
    ::close(fd_);
}

auto Player::write(std::span<Sample const> const frame) noexcept -> bool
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

void Player::run() noexcept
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

}  // namespace platform
