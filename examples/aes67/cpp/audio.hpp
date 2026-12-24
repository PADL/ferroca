#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <span>
#include <thread>
#include <vector>

/// The audio in 32-bit samples, whatever their size on the wire.
using Sample = int32_t;

/// Fills `out`, of whole frames, from frame `index` on, with samples that say which they are:
/// the low 20 bits of the index and 4 of the channel, in the 24 that are sent.
void make_ramp(uint64_t index, uint16_t channels, std::span<uint8_t> out) noexcept;
/// The same, with 1 kHz at -20 dBFS.
void make_tone(uint64_t index, uint16_t channels, std::span<uint8_t> out) noexcept;

/// The received stream's frames, kept by index until it is time to play them.
class Playout
{
  public:
    /// Holds twice `link_offset`, at least: a sender's clock may be ahead of ours.
    Playout(uint32_t link_offset, uint16_t channels);

    /// Starts from `index`, having nothing to play.
    void restart(uint64_t index) noexcept { next_ = index; }
    [[nodiscard]] auto next() const noexcept -> uint64_t { return next_; }
    [[nodiscard]] auto size() const noexcept -> uint64_t { return indices_.size(); }

    /// Keeps a packet's frames, of 24-bit samples as they are on the wire.
    void keep(uint64_t index, std::span<uint8_t const> frames) noexcept;
    /// Takes the next frame into `out`, or silence if it never came.
    void take(std::span<Sample> out) noexcept;

    uint64_t late{0};   ///< packets with a frame whose time to be played had passed
    uint64_t early{0};  ///< and with one too far ahead to keep

  private:
    size_t channels_;
    std::vector<uint64_t> indices_;  ///< of the frame in each place
    std::vector<Sample> samples_;
    uint64_t next_{0};
};

/// Writes frames to a file on a thread of its own, from one that must not wait.
class Recorder
{
  public:
    Recorder(int fd, uint16_t channels);
    ~Recorder();
    Recorder(Recorder const&) = delete;
    auto operator=(Recorder const&) -> Recorder& = delete;

    /// False if there is no room.
    [[nodiscard]] auto write(std::span<Sample const> frame) noexcept -> bool;

  private:
    void run() noexcept;

    int fd_;
    std::vector<Sample> ring_;
    std::atomic<size_t> written_{0};
    std::atomic<size_t> read_{0};
    std::atomic<bool> is_closing_{false};
    std::thread thread_;
};
