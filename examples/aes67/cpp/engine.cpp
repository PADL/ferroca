#include "engine.h"

#include "audio.hpp"
#include "padl/aes67/aes67_receiver.hpp"
#include "padl/aes67/aes67_sender.hpp"
#include "padl/aes67/aes67_udp_transport.hpp"
#include "padl/mediaclock/mediaclock_ptp_clock.hpp"
#include "padl/sdp/sdp_session.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <cerrno>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fcntl.h>
#include <memory>
#include <mutex>
#include <optional>
#include <pthread.h>
#include <string>
#include <string_view>
#include <thread>
#include <utility>

namespace {

using namespace padl;
using namespace padl::aes67;
using statusbar::StatusValue;

constexpr auto CLOCK = *mediaclock::PtpMediaClock::make(48000);
constexpr long TICK_NS = 1'000'000;
constexpr uint64_t SECOND_NS = 1'000'000'000;
/// How long an input goes without packets before it is said to be interrupted: 100 ms.
constexpr uint64_t SILENCE = 4800;
constexpr uint16_t MAX_CHANNELS = 16;

/// Which sample it is now. PTP time is TAI, which the system's clock has once it is told how
/// far it is from UTC, as ptp4l or phc2sys does.
auto now() noexcept -> uint64_t
{
    timespec time{};
    clock_gettime(CLOCK_TAI, &time);
    return CLOCK.index_at(static_cast<uint64_t>(time.tv_sec) * SECOND_NS + static_cast<uint64_t>(time.tv_nsec));
}

/// Says why, and passes the result on.
auto explain(char* const text, engine_result const result, std::string_view const why) noexcept -> engine_result
{
    size_t const length = std::min(why.size(), size_t{ENGINE_TEXT - 1});
    std::memcpy(text, why.data(), length);
    text[length] = '\0';
    return result;
}

/// Opens nothing, so that a stream can be tried on it.
class Trial final : public Transport
{
  public:
    explicit Trial(Transport const& actual) noexcept
        : actual_{actual}
    {}
    [[nodiscard]] auto local_address() const noexcept -> statusbar::ip::IPv4Address override { return actual_.local_address(); }
    [[nodiscard]] auto local_mac() const noexcept -> std::optional<statusbar::ieee::Eui48> override { return actual_.local_mac(); }
    [[nodiscard]] auto is_local_address(statusbar::ip::IPv4Address const& address) const noexcept -> bool override
    {
        return actual_.is_local_address(address);
    }
    [[nodiscard]] auto open_receive(Endpoint const&) -> StatusValue<std::unique_ptr<ReceivePort>> override
    {
        return std::make_unique<Input>();
    }
    [[nodiscard]] auto open_send(SendOptions const&) -> StatusValue<std::unique_ptr<SendPort>> override
    {
        return std::make_unique<Output>();
    }

  private:
    struct Input final : ReceivePort
    {
        [[nodiscard]] auto receive(std::span<Datagram>) noexcept -> size_t override { return 0; }
    };
    struct Output final : SendPort
    {
        [[nodiscard]] auto send_rendered(rtp::RtpHeader const&, size_t, PayloadRenderer const&) noexcept -> bool override
        {
            return false;
        }
        auto flush() noexcept -> size_t override { return 0; }
    };

    Transport const& actual_;
};

}  // namespace

/// Two threads use this. The audio thread runs `tick()` every millisecond and must not be kept
/// waiting, so it only tries `mutex_`: when it fails, the next tick does the work of both.
/// The other thread therefore holds it only to swap streams or copy numbers, having opened
/// sockets beforehand and closing them afterwards.
struct engine
{
  public:
    engine(std::unique_ptr<UdpTransport> transport, engine_config const& config, int const recording)
        : transport_{std::move(transport)}
        , format_{.encoding = sdp::Encoding::l24, .channels = config.channels}
        , is_tone_{config.is_tone}
        , link_offset_{config.link_offset}
        , playout_{config.link_offset, config.channels}
        , recorded_from_{now() - config.link_offset}
    {
        if (recording >= 0) {
            recorder_.emplace(recording, config.channels);
        }
        playout_.restart(recorded_from_);
    }

    ~engine()
    {
        is_closing_ = true;
        if (audio_.joinable()) {
            audio_.join();
        }
        disconnect_input();
        disconnect_output();
    }

    [[nodiscard]] auto set_destination(Destination const& destination) -> statusbar::Status
    {
        Trial trial{*transport_};
        auto sender = make_sender(trial);
        if (auto const configured = sender->configure(destination); !configured) {
            return configured;
        }
        output_ = sender->session();
        return statusbar::success();
    }

    void start()
    {
        audio_ = std::thread{[this] { run(); }};
        sched_param const priority{.sched_priority = 50};
        is_realtime_ = pthread_setschedparam(audio_.native_handle(), SCHED_FIFO, &priority) == 0;
    }

    [[nodiscard]] auto is_realtime() const noexcept -> bool { return is_realtime_; }
    [[nodiscard]] auto recorded_from() const noexcept -> uint64_t { return recorded_from_; }

    [[nodiscard]] auto configure(engine_end const end, sdp::Session session) -> statusbar::Status
    {
        Trial trial{*transport_};
        if (end == ENGINE_INPUT) {
            Receiver receiver{format_, {}, trial};
            if (auto const configured = receiver.configure(session); !configured) {
                return configured;
            }
            disconnect_input();
            input_ = std::move(session);
        } else {
            auto sender = make_sender(trial);
            if (auto const configured = sender->configure(session); !configured) {
                return configured;
            }
            disconnect_output();
            output_ = std::move(session);
        }
        return statusbar::success();
    }

    [[nodiscard]] auto is_configured(engine_end const end) const noexcept -> bool
    {
        return (end == ENGINE_INPUT ? input_ : output_).has_value();
    }

    [[nodiscard]] auto connect(engine_end const end) -> statusbar::Status
    {
        return end == ENGINE_INPUT ? connect_input() : connect_output();
    }

    void disconnect(engine_end const end) noexcept
    {
        if (end == ENGINE_INPUT) {
            disconnect_input();
        } else {
            disconnect_output();
        }
    }

    [[nodiscard]] auto set_started(engine_end const end, bool const is_started) noexcept -> bool
    {
        std::scoped_lock const lock{mutex_};
        if (end == ENGINE_INPUT) {
            if (!receiver_) {
                return false;
            }
            is_playing_ = is_started;
        } else {
            if (!sender_) {
                return false;
            }
            if (is_sending_ && !is_started) {
                sender_->pause();
            }
            is_sending_ = is_started;
        }
        return true;
    }

    [[nodiscard]] auto status(engine_end const end) noexcept -> engine_status
    {
        std::scoped_lock const lock{mutex_};
        engine_status status{};
        Counters counters{};
        if (end == ENGINE_INPUT) {
            if (receiver_) {
                counters = receiver_->counters();
            }
            status.late = playout_.late;
            status.early = playout_.early;
            status.missing = missing_;
            status.interruptions = interruptions_;
            status.unrecorded = unrecorded_;
            status.peak = static_cast<float>(std::exchange(peak_, 0)) / 0x1p31F;
            status.is_connected = receiver_ != nullptr;
            status.is_started = is_playing_;
            status.is_receiving = heard_at_.has_value();
        } else {
            if (sender_) {
                counters = sender_->counters();
            }
            status.is_connected = sender_ != nullptr;
            status.is_started = is_sending_;
        }
        status.packets = counters.packets;
        status.lost = counters.lost;
        status.dropped = counters.dropped;
        return status;
    }

    [[nodiscard]] auto sdp() const -> std::string
    {
        // the audio thread does not change what this reads
        auto const session = sender_ ? sender_->session() : std::nullopt;
        return session ? sdp::to_string(*session) : std::string{};
    }

  private:
    [[nodiscard]] auto make_sender(Transport& transport) -> std::unique_ptr<Sender>
    {
        FrameProvider provider = [this](uint64_t const index, uint32_t, std::span<uint8_t> const out) {
            (is_tone_ ? make_tone : make_ramp)(index, format_.channels, out);
            return Supply::frames;
        };
        return std::make_unique<Sender>(format_, std::move(provider), transport, "ferroca");
    }

    [[nodiscard]] auto connect_input() -> statusbar::Status
    {
        disconnect_input();  // a unicast address can have only one socket
        FrameHandler handler = [this](uint64_t const index, uint32_t, std::span<uint8_t const> const frames) {
            is_heard_ = true;
            playout_.keep(index, frames);
        };
        auto receiver = std::make_unique<Receiver>(format_, std::move(handler), *transport_);
        if (auto const configured = receiver->configure(*input_); !configured) {
            return configured;
        }
        std::scoped_lock const lock{mutex_};
        receiver_ = std::move(receiver);
        return statusbar::success();
    }

    void disconnect_input() noexcept
    {
        std::unique_ptr<Receiver> receiver;
        std::scoped_lock const lock{mutex_};
        receiver_.swap(receiver);
        is_playing_ = is_heard_ = is_audible_ = false;
        heard_at_.reset();
        // `lock` goes before `receiver`, which closes its socket
    }

    [[nodiscard]] auto connect_output() -> statusbar::Status
    {
        disconnect_output();
        auto sender = make_sender(*transport_);
        if (last_sender_) {
            sender->continue_from(*last_sender_);
        }
        if (auto const configured = sender->configure(*output_); !configured) {
            return configured;
        }
        std::scoped_lock const lock{mutex_};
        sender_ = std::move(sender);
        return statusbar::success();
    }

    void disconnect_output() noexcept
    {
        std::unique_ptr<Sender> sender;
        {
            std::scoped_lock const lock{mutex_};
            sender_.swap(sender);
            is_sending_ = false;
        }
        if (sender) {
            sender->clear();
            last_sender_ = std::move(sender);
        }
    }

    void run() noexcept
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
            tick();
        }
    }

    void tick() noexcept
    {
        std::unique_lock const lock{mutex_, std::try_to_lock};
        if (!lock) {
            return;
        }
        uint64_t const index = now();
        transport_->begin_tick();
        if (receiver_) {
            receiver_->drain(index);
            listen(index);
        }
        play(index - link_offset_);
        if (is_sending_) {
            sender_->tick(index, 0);
        }
        transport_->end_tick();
    }

    /// The receiver does not say when its sender has gone, only when packets come.
    void listen(uint64_t const index) noexcept
    {
        if (std::exchange(is_heard_, false)) {
            heard_at_ = index;
        } else if (heard_at_ && index > *heard_at_ + SILENCE) {
            heard_at_.reset();
            is_audible_ = false;
            ++interruptions_;
        }
    }

    /// Plays every frame before `until`, or silence.
    void play(uint64_t const until) noexcept
    {
        uint64_t const next = playout_.next();
        if (until > next + playout_.size() || until + playout_.size() < next) {
            playout_.restart(until);  // the clock was set
        }
        std::array<Sample, MAX_CHANNELS> samples{};
        auto const frame = std::span{samples}.first(format_.channels);
        while (playout_.next() < until) {
            bool const is_here = playout_.take(frame);
            if (!is_playing_) {
                std::ranges::fill(frame, 0);
                is_audible_ = false;
            } else if (is_here) {
                is_audible_ = true;
            } else if (is_audible_) {
                ++missing_;
            }
            for (int64_t const sample : frame) {
                peak_ = std::max(peak_, std::abs(sample));
            }
            if (recorder_ && !recorder_->write(frame)) {
                ++unrecorded_;
            }
        }
    }

    // what does not change, or which only the caller's thread uses
    std::unique_ptr<UdpTransport> transport_;
    StreamFormat format_;
    bool is_tone_;
    bool is_realtime_{false};
    uint32_t link_offset_;
    std::optional<sdp::Session> input_;
    std::optional<sdp::Session> output_;
    std::unique_ptr<Sender> last_sender_;  ///< whose SDP the next one's is a new version of

    std::mutex mutex_;
    std::unique_ptr<Receiver> receiver_;
    std::unique_ptr<Sender> sender_;
    Playout playout_;
    std::optional<Recorder> recorder_;
    uint64_t recorded_from_;
    std::optional<uint64_t> heard_at_;  ///< when the last packet came, unless that is too long ago
    uint64_t missing_{0};
    uint64_t interruptions_{0};
    uint64_t unrecorded_{0};
    int64_t peak_{0};
    bool is_playing_{false};
    bool is_sending_{false};
    bool is_heard_{false};    ///< since the last tick
    bool is_audible_{false};  ///< a frame of this run of the stream has been played

    std::atomic<bool> is_closing_{false};
    std::thread audio_;
};

engine_result engine_open(engine_config const* const config, engine** const out, char* const text) noexcept
{
    if (config->channels == 0 || config->channels > MAX_CHANNELS) {
        return explain(text, ENGINE_UNSUPPORTED, "there can be 1 to 16 channels");
    }
    auto const address = statusbar::ip::parse_ipv4(config->destination);
    if (!address) {
        return explain(text, ENGINE_UNSUPPORTED, "the destination is not an IPv4 address");
    }
    auto transport = UdpTransport::open(config->interface);
    if (!transport) {
        return explain(text, ENGINE_FAILED, transport.error().message());
    }
    int recording = -1;
    if (config->recording != nullptr) {
        recording = ::open(config->recording, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0666);
        if (recording < 0) {
            return explain(text, ENGINE_FAILED, std::generic_category().message(errno));
        }
    }
    auto opened = std::make_unique<engine>(std::move(*transport), *config, recording);
    if (auto const set = opened->set_destination({.address = *address, .port = config->port}); !set) {
        return explain(text, ENGINE_UNSUPPORTED, set.error().message());
    }
    opened->start();
    *out = opened.release();
    return ENGINE_OK;
}

void engine_close(engine* const engine) noexcept
{
    delete engine;
}

bool engine_is_realtime(engine const* const engine) noexcept
{
    return engine->is_realtime();
}

uint64_t engine_recorded_from(engine const* const engine) noexcept
{
    return engine->recorded_from();
}

engine_result engine_configure(
    engine* const engine, engine_end const end, char const* const sdp, size_t const length, char* const text) noexcept
{
    auto session = sdp::parse({sdp, length});
    if (!session) {
        return explain(text, ENGINE_BAD_SDP, session.error().message());
    }
    if (auto const configured = engine->configure(end, std::move(*session)); !configured) {
        bool const is_empty = configured.error() == Aes67Error::no_media;
        return explain(text, is_empty ? ENGINE_BAD_SDP : ENGINE_UNSUPPORTED, configured.error().message());
    }
    return ENGINE_OK;
}

engine_result engine_connect(engine* const engine, engine_end const end, char* const text) noexcept
{
    if (!engine->is_configured(end)) {
        return explain(text, ENGINE_NOT_READY, "it has no SDP");
    }
    if (auto const connected = engine->connect(end); !connected) {
        return explain(text, ENGINE_FAILED, connected.error().message());
    }
    return ENGINE_OK;
}

engine_result engine_set_started(engine* const engine, engine_end const end, bool const is_started) noexcept
{
    return engine->set_started(end, is_started) ? ENGINE_OK : ENGINE_NOT_READY;
}

void engine_disconnect(engine* const engine, engine_end const end) noexcept
{
    engine->disconnect(end);
}

engine_status engine_get_status(engine* const engine, engine_end const end) noexcept
{
    return engine->status(end);
}

size_t engine_get_sdp(engine const* const engine, char* const sdp, size_t const size) noexcept
{
    auto const text = engine->sdp();
    std::memcpy(sdp, text.data(), std::min(text.size(), size));
    return text.size();
}
