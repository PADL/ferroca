#pragma once

/// What the engine needs of a system, which here is Linux. `zephyr-aes67` has another of these.

#include "audio.hpp"
#include "padl/aes67/aes67_transport.hpp"
#include "padl/sap/sap_announcer.hpp"
#include "padl/sap/sap_receiver.hpp"

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <span>
#include <thread>
#include <vector>

namespace platform {

using statusbar::StatusValue;

/// The fewest frames that are kept until they are played: 85 ms at 96 kHz.
constexpr size_t LEAST_KEPT = 8192;

using Mutex = std::mutex;

/// The clock that `engine_set_time` is relative to: UTC.
auto local_ns() noexcept -> uint64_t;
/// PTP's time, if nobody calls that. The system's clock has it once it is told how far TAI is from
/// UTC, as ptp4l or phc2sys does.
auto ptp_ns() noexcept -> uint64_t;

/// If it `is_timed`, packets that have launch times are sent with them, for the system to keep until
/// then. They are of its TAI clock.
auto open_transport(char const* interface, bool is_timed) -> StatusValue<std::unique_ptr<padl::aes67::Transport>>;

using Announcer = padl::sap::SapAnnouncer;
using Discovery = padl::sap::SapReceiver;
auto open_announcer(char const* interface, statusbar::ip::IPv4Address const& from) -> StatusValue<std::unique_ptr<Announcer>>;
auto open_discovery(char const* interface) -> StatusValue<std::unique_ptr<Discovery>>;

/// How many bits of an address of this machine's are the network's.
auto prefix_length(statusbar::ip::IPv4Address const& address) noexcept -> uint8_t;

/// Calls something every millisecond, on a thread of its own, until this is destroyed.
class AudioThread
{
  public:
    explicit AudioThread(std::function<void()> tick);
    ~AudioThread();
    AudioThread(AudioThread const&) = delete;
    auto operator=(AudioThread const&) -> AudioThread& = delete;

    [[nodiscard]] auto is_realtime() const noexcept -> bool { return is_realtime_; }

  private:
    void run() noexcept;

    std::function<void()> tick_;
    std::atomic<bool> is_closing_{false};
    bool is_realtime_{false};
    std::thread thread_;
};

/// Plays frames, by writing them to a file on a thread of its own, from one that must not wait.
class Player
{
  public:
    static auto open(char const* path, uint16_t channels) -> StatusValue<std::unique_ptr<Player>>;
    Player(int fd, uint16_t channels);
    ~Player();
    Player(Player const&) = delete;
    auto operator=(Player const&) -> Player& = delete;

    /// False if there is no room.
    [[nodiscard]] auto write(std::span<Sample const> frame) noexcept -> bool;
    /// A file has nothing to be in time for.
    [[nodiscard]] auto lead_us() const noexcept -> uint32_t { return 0; }
    void end_tick(int64_t /*ahead*/, uint64_t /*next*/) noexcept {}
    /// The file has only samples in it, whatever their rate.
    [[nodiscard]] auto set_rate(uint32_t /*rate*/) noexcept -> statusbar::Status { return statusbar::success(); }

  private:
    void run() noexcept;

    int fd_;
    std::vector<Sample> ring_;
    std::atomic<size_t> written_{0};
    std::atomic<size_t> read_{0};
    std::atomic<bool> is_closing_{false};
    std::thread thread_;
};

}  // namespace platform
