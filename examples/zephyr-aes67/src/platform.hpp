#pragma once

/// What the engine needs of a system, which here is Zephyr: see `aes67/cpp/linux/platform.hpp`.

#include "audio.hpp"
#include "padl/aes67/aes67_transport.hpp"
#include "padl/sap/sap_receiver.hpp"

#include <array>
#include <cstddef>
#include <cstdint>
#include <functional>
#include <memory>
#include <span>
#include <string>

namespace platform {

using statusbar::StatusValue;

constexpr size_t LEAST_KEPT = 1024;

class Mutex
{
  public:
    Mutex();
    ~Mutex();
    Mutex(Mutex const&) = delete;
    auto operator=(Mutex const&) -> Mutex& = delete;

    void lock() noexcept;
    auto try_lock() noexcept -> bool;
    void unlock() noexcept;

  private:
    void* lock_;
};

/// The processor's clock, which nothing sets.
auto local_ns() noexcept -> uint64_t;
/// The same: PTP's time is only known once `engine_set_time` is called.
auto ptp_ns() noexcept -> uint64_t;

/// There is only one interface, so its name does not matter, here or below.
auto open_transport(char const* interface, bool is_timed) -> StatusValue<std::unique_ptr<padl::aes67::Transport>>;
auto prefix_length(statusbar::ip::IPv4Address const& address) noexcept -> uint8_t;

/// A socket, or none.
class Socket
{
  public:
    explicit Socket(int fd) noexcept : fd_{fd} {}
    ~Socket();
    Socket(Socket&& other) noexcept;
    auto operator=(Socket&&) -> Socket& = delete;
    [[nodiscard]] auto get() const noexcept -> int { return fd_; }

  private:
    int fd_;
};

/// Tells others by SAP of the one stream that there can be.
class Announcer
{
  public:
    Announcer(Socket socket, statusbar::ip::IPv4Address const& from) noexcept;
    [[nodiscard]] auto announce(std::string const& key, padl::sdp::Session const& session) -> statusbar::Status;
    [[nodiscard]] auto withdraw(std::string const& key) -> statusbar::Status;
    void tick(int64_t now_ns);

  private:
    [[nodiscard]] auto send(bool is_deletion, std::string_view sdp) -> statusbar::Status;

    Socket socket_;
    statusbar::ip::IPv4Address from_;
    std::string sdp_;  ///< or empty
    uint16_t hash_{0};
    int64_t next_ns_{0};
};

/// Hears of others' streams.
class Discovery
{
  public:
    using Handler = padl::sap::SapReceiver::Handler;

    explicit Discovery(Socket socket) noexcept;
    void set_handler(Handler handler) { handler_ = std::move(handler); }
    void on_ready(int64_t now_ns);
    void tick(int64_t now_ns);

  private:
    Socket socket_;
    padl::sap::SapDirectory directory_;
    std::array<uint8_t, 1500> packet_{};
    Handler handler_;
};

auto open_announcer(char const* interface, statusbar::ip::IPv4Address const& from) -> StatusValue<std::unique_ptr<Announcer>>;
auto open_discovery(char const* interface) -> StatusValue<std::unique_ptr<Discovery>>;

/// Calls something every millisecond, on a thread of its own, until this is destroyed.
class AudioThread
{
  public:
    explicit AudioThread(std::function<void()> tick);
    ~AudioThread();
    AudioThread(AudioThread const&) = delete;
    auto operator=(AudioThread const&) -> AudioThread& = delete;

    [[nodiscard]] auto is_realtime() const noexcept -> bool { return true; }

  private:
    std::function<void()> tick_;
};

/// Plays frames: see `player_write`.
class Player
{
  public:
    static auto open(char const* name, uint16_t channels) -> StatusValue<std::unique_ptr<Player>>;
    [[nodiscard]] auto write(std::span<Sample const> frame) noexcept -> bool;
    /// How long before it is heard a frame is to be written.
    [[nodiscard]] auto lead_us() const noexcept -> uint32_t;
    /// All that there is by now has been written, and the next frame is to be heard at sample `next` of
    /// PTP's time, which is `ahead` of `local_ns()`.
    void end_tick(int64_t ahead, uint64_t next) noexcept;
    [[nodiscard]] auto set_rate(uint32_t rate) noexcept -> statusbar::Status;

  private:
    uint32_t rate_{48000};  ///< which is what `player_open` has
};

}  // namespace platform
