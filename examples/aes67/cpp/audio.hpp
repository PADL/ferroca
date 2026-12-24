#pragma once

#include <cstddef>
#include <cstdint>
#include <span>
#include <vector>

/// The audio in 32-bit samples, whatever their size on the wire.
using Sample = int32_t;

/// Fills `out`, of whole frames, from frame `index` on, with samples that say which they are:
/// the low 20 bits of the index and 4 of the channel, in the highest 24. Each has `wire_bytes`, which
/// is 3 or 4.
void make_ramp(uint64_t index, uint16_t channels, std::span<uint8_t> out, size_t wire_bytes) noexcept;
/// The same, with 1 kHz at -20 dBFS. `rate` is samples in a second: 96000, or something that goes
/// into that.
void make_tone(uint64_t index, uint32_t rate, uint16_t channels, std::span<uint8_t> out, size_t wire_bytes) noexcept;

/// The received stream's frames, kept by index until it is time to play them.
class Playout
{
  public:
    /// Holds `least` frames or twice `link_offset`, at least: a sender's clock may be ahead of ours.
    Playout(size_t least, uint32_t link_offset, uint16_t channels, size_t wire_bytes);

    /// Starts from `index`, having nothing to play.
    void restart(uint64_t index) noexcept { next_ = index; }
    [[nodiscard]] auto next() const noexcept -> uint64_t { return next_; }
    [[nodiscard]] auto size() const noexcept -> uint64_t { return indices_.size(); }

    /// Keeps a packet's frames, as they are on the wire.
    void keep(uint64_t index, std::span<uint8_t const> frames) noexcept;
    /// Takes the next frame into `out`, or silence if it never came.
    void take(std::span<Sample> out) noexcept;

    uint64_t late{0};   ///< packets with a frame whose time to be played had passed
    uint64_t early{0};  ///< and with one too far ahead to keep

  private:
    size_t channels_;
    size_t wire_bytes_;
    std::vector<uint64_t> indices_;  ///< of the frame in each place
    std::vector<Sample> samples_;
    uint64_t next_{0};
};
