#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <span>
#include <vector>

/// The audio in 32-bit samples, whatever their size on the wire.
using Sample = int32_t;

/// Fills a frame with samples that say which they are: the low 20 bits of its index and 4 of the
/// channel, in the highest 24.
void make_ramp(uint64_t index, std::span<Sample> frame) noexcept;
/// The same, with 1 kHz at -20 dBFS. `rate` is samples in a second: 96000, or something that goes
/// into that.
void make_tone(uint64_t index, uint32_t rate, std::span<Sample> frame) noexcept;
/// Puts a frame as it is on the wire, where each sample has `wire_bytes`, which is 3 or 4.
void put_frame(std::span<Sample const> frame, std::span<uint8_t> out, size_t wire_bytes) noexcept;

/// The gain of each of a stream's channels, whether it is muted, and how loud it has been.
class Levels
{
  public:
    explicit Levels(uint16_t channels)
        : channels_(channels)
    {}

    [[nodiscard]] auto size() const noexcept -> size_t { return channels_.size(); }

    // for any thread
    void set_gain(size_t channel, float db) noexcept;
    void set_mute(size_t channel, bool is_muted) noexcept;
    /// The highest that each has been since this was last asked, in dBFS, or `least_db`.
    void take_peaks(std::span<float> out, float least_db) noexcept;

    // for the audio thread, or while it is kept from using this
    /// Has the gains be what is wanted at once, as nothing is heard yet. They otherwise get there over
    /// some milliseconds, so as not to click.
    void settle() noexcept;
    void amplify(std::span<Sample> frame) noexcept;
    void measure(std::span<Sample const> frame) noexcept;

  private:
    struct Channel
    {
        std::atomic<float> gain{1};
        std::atomic<bool> is_muted{false};
        std::atomic<uint32_t> peak{0};
        float factor{1};  ///< what the gain is now

        [[nodiscard]] auto wanted() const noexcept -> float { return is_muted ? 0 : gain.load(); }
    };

    std::vector<Channel> channels_;
};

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

    /// Has what is kept from now on be of a stream of this many channels.
    void set_stream(uint16_t channels) noexcept { stream_channels_ = channels; }
    /// Has each channel be this one of the stream's, from zero, or silent if the stream has no such channel.
    void set_sources(std::span<uint16_t const> sources) noexcept;

    /// Keeps a packet's frames, as they are on the wire.
    void keep(uint64_t index, std::span<uint8_t const> frames) noexcept;
    /// Takes the next frame into `out`, or silence if it never came.
    void take(std::span<Sample> out) noexcept;

    uint64_t late{0};   ///< packets with a frame whose time to be played had passed
    uint64_t early{0};  ///< and with one too far ahead to keep

  private:
    size_t channels_;
    size_t stream_channels_;
    size_t wire_bytes_;
    std::vector<uint16_t> sources_;
    std::vector<uint64_t> indices_;  ///< of the frame in each place
    std::vector<Sample> samples_;
    uint64_t next_{0};
};
