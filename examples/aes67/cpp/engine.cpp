#include "engine.h"

#include "audio.hpp"
#include "launch.hpp"
#include "padl/aes67/aes67_receiver.hpp"
#include "padl/aes67/aes67_sender.hpp"
#include "padl/sap/sap_receiver.hpp"
#include "padl/sdp/sdp_error.hpp"
#include "padl/sdp/sdp_session.hpp"
#include "platform.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <cstring>
#include <deque>
#include <memory>
#include <mutex>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

namespace {

using namespace padl;
using namespace padl::aes67;
using statusbar::StatusValue;

/// The fastest that samples can be.
constexpr uint32_t MOST_RATE = 96000;
/// How long an input goes without packets before it is said to be interrupted.
constexpr uint32_t SILENCE_US = 100'000;
constexpr uint16_t MAX_CHANNELS = 16;
/// Of an input's stream, that AES67 has every receiver take.
constexpr uint16_t MOST_RECEIVED = 8;
/// Of a sample, as L24 has it.
constexpr size_t WIRE_BYTES = 3;
/// Beside a packet's own length, how long before it is played it has to have been sent:
/// a tick at each end.
constexpr uint32_t MARGIN_US = 2000;
/// What a packet has of sound, unless its SDP says otherwise.
constexpr uint32_t PACKET_US = 1000;

/// How far out the time may be before that is put right at once, and how much of that each tick
/// makes up until then: 500 ppm, which is more than clocks differ by.
constexpr int64_t STEP_NS = 1'000'000;
constexpr int64_t SLEW_NS = 500;
constexpr int64_t NOT_SET = INT64_MIN;

/// How many samples there are in some time, which is no more than a second.
constexpr auto count_frames(uint32_t const rate, uint32_t const us) noexcept -> uint32_t
{
    return rate / 1000 * us / 1000;
}

constexpr auto is_supported(uint32_t const rate) noexcept -> bool
{
    return rate == 48000 || rate == MOST_RATE;
}

/// Packets of 1 ms.
auto make_format(uint32_t const rate, uint16_t const channels) noexcept -> StreamFormat
{
    return {.encoding = sdp::Encoding::l24, .channels = channels, .sample_rate = rate, .frames_per_packet = rate / 1000};
}

void put_address(uint8_t (&out)[4], statusbar::ip::IPv4Address const& address) noexcept
{
    for (size_t i = 0; i < 4; ++i) {
        out[i] = address.octet(i);
    }
}

/// Of the first stream in `session`, which has an address, or it would not have been read.
auto make_flow(sdp::Session const& session) -> engine_flow
{
    auto const& media = session.media.front();
    auto const connection = *session.effective_connection(media);
    engine_flow flow{
        .encoding = sdp::encoding_name(media.encoding),
        .source = {},
        .destination = {},
        .sample_rate = media.sample_rate,
        .frames_per_packet = media.frames_per_packet(),
        .timestamp_offset = session.effective_media_clock_offset(media).value_or(0),
        .destination_port = media.port,
        .channels = media.channels,
        .time_to_live = connection.effective_ttl(),
        .payload_type = media.payload_type,
    };
    put_address(flow.destination, connection.address);
    if (auto const filter = session.effective_source_filter(media)) {
        put_address(flow.source, filter->source);
    }
    return flow;
}

/// An `engine_source`, with strings of its own.
struct Source
{
    std::string session;
    std::string name;
    std::string sdp;
    engine_source out{};
};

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
    engine(
        std::unique_ptr<Transport> transport,
        std::unique_ptr<platform::Announcer> announcer,
        std::unique_ptr<platform::Discovery> discovery,
        engine_config const& config,
        std::unique_ptr<platform::Player> player)
        : transport_{std::move(transport)}
        , announcer_{std::move(announcer)}
        , discovery_{std::move(discovery)}
        , format_{make_format(config.rate, config.channels)}
        , clock_{*mediaclock::PtpMediaClock::make(config.rate)}
        , is_tone_{config.is_tone}
        , name_{config.name}
        , link_offset_us_{config.link_offset_us}
        , most_link_offset_us_{std::max(config.link_offset_us, config.most_link_offset_us)}
        , launch_lead_us_{config.launch_lead_us}
        , playout_{platform::LEAST_KEPT, count_frames(MOST_RATE, most_link_offset_us_), config.channels, WIRE_BYTES}
        , player_{std::move(player)}
        , recording_start_{played_by(now())}
    {
        playout_.restart(recording_start_);
        if (config.has_levels) {
            input_levels_.emplace(config.channels);
            output_levels_.emplace(config.channels);
        }
        discovery_->set_handler([this](sap::SapDirectory::Event const& event) { found(event); });
    }

    ~engine()
    {
        audio_.reset();
        disconnect_input();
        disconnect_output();
    }

    [[nodiscard]] auto set_destination(Destination const& destination) -> statusbar::Status
    {
        Trial trial{*transport_};
        auto sender = make_sender(format_, trial);
        if (auto const configured = sender->configure(destination); !configured) {
            return configured;
        }
        output_ = sender->session();
        return statusbar::success();
    }

    [[nodiscard]] auto set_rate(uint32_t const rate, char* const text) -> engine_result
    {
        if (receiver_ || sender_) {
            return ENGINE_CONNECTED;
        }
        auto const format = make_format(rate, format_.channels);
        // the output goes where it did
        auto output = *output_;
        auto& media = output.media.front();
        media.sample_rate = rate;
        media.alternative_count = 0;
        Trial trial{*transport_};
        if (auto const configured = make_sender(format, trial)->configure(output); !configured) {
            return explain(text, ENGINE_UNSUPPORTED, configured.error().message());
        }
        {
            std::scoped_lock const lock{mutex_};
            if (player_) {
                if (auto const set = player_->set_rate(rate); !set) {
                    return explain(text, ENGINE_FAILED, set.error().message());
                }
            }
            format_ = format;
            clock_ = *mediaclock::PtpMediaClock::make(rate);
            uint64_t const time = ahead_ == NOT_SET ? platform::ptp_ns() : local_time();
            playout_.restart(played_by(clock_.index_at(time)));
        }
        output_ = std::move(output);
        input_.reset();
        return ENGINE_OK;
    }

    [[nodiscard]] auto least_link_offset_us() const noexcept -> uint32_t
    {
        return PACKET_US + MARGIN_US + (player_ ? player_->lead_us() : 0);
    }

    [[nodiscard]] auto set_link_offset(uint32_t const us, char* const text) noexcept -> engine_result
    {
        if (us < least_link_offset_us() || us > most_link_offset_us_) {
            return explain(text, ENGINE_UNSUPPORTED, "the link offset cannot be that");
        }
        if (input_ && !has_time_for(input_->media.front(), us)) {
            return explain(text, ENGINE_UNSUPPORTED, "the input's packets are too long for that link offset");
        }
        std::scoped_lock const lock{mutex_};
        uint32_t const last = link_offset();
        link_offset_us_ = us;
        // by just as much, so that the player is given as many samples as it would have been
        playout_.restart(playout_.next() + last - link_offset());
        return ENGINE_OK;
    }

    void start() { audio_.emplace([this] { tick(); }); }

    void set_time(int64_t const ahead) noexcept { wanted_ahead_ = ahead; }

    [[nodiscard]] auto is_realtime() const noexcept -> bool { return audio_->is_realtime(); }
    [[nodiscard]] auto recording_start() const noexcept -> uint64_t { return recording_start_; }

    [[nodiscard]] auto local_address() const noexcept -> statusbar::ip::IPv4Address { return transport_->local_address(); }
    [[nodiscard]] auto local_mac() const noexcept { return transport_->local_mac(); }

    [[nodiscard]] auto configure(engine_end const end, sdp::Session session, char* const text) -> engine_result
    {
        if (session.media.empty()) {
            return explain(text, ENGINE_UNSUPPORTED, "it is not of audio");
        }
        session = sdp::leg_session(session, 0);
        auto& media = session.media.front();
        (void)media.prefer(format_.encoding);
        Trial trial{*transport_};
        if (end == ENGINE_INPUT) {
            Receiver receiver{input_format(session), {}, trial};
            if (auto const configured = receiver.configure(session); !configured) {
                return explain(text, ENGINE_UNSUPPORTED, configured.error().message());
            }
            if (!has_time_for(media, link_offset_us_)) {
                return explain(text, ENGINE_UNSUPPORTED, "its packets are too long for the link offset");
            }
        } else {
            if (auto const configured = make_sender(format_, trial)->configure(session); !configured) {
                return explain(text, ENGINE_UNSUPPORTED, configured.error().message());
            }
            if (media.frames_per_packet() != format_.frames_per_packet) {
                return explain(text, ENGINE_UNSUPPORTED, "packets are only sent every 1 ms");
            }
        }
        disconnect(end);
        (end == ENGINE_INPUT ? input_ : output_) = std::move(session);
        return ENGINE_OK;
    }

    void clear(engine_end const end) noexcept
    {
        disconnect(end);
        (end == ENGINE_INPUT ? input_ : output_).reset();
    }

    [[nodiscard]] auto flow(engine_end const end) const -> std::optional<engine_flow>
    {
        auto const& session = end == ENGINE_INPUT ? input_ : output_;
        if (!session) {
            return std::nullopt;
        }
        auto flow = make_flow(*session);
        if (end == ENGINE_OUTPUT) {
            put_address(flow.source, local_address());
            flow.timestamp_offset = 0;
        }
        return flow;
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
            if (input_levels_ && !is_playing_) {
                input_levels_->settle();
            }
            is_playing_ = is_started;
        } else {
            if (!sender_) {
                return false;
            }
            if (is_sending_ && !is_started) {
                sender_->pause();
            }
            if (output_levels_ && !is_sending_) {
                output_levels_->settle();
            }
            count_sending(is_started);
            is_sending_ = is_started;
        }
        return true;
    }

    void set_sources(std::span<uint16_t const> const sources) noexcept
    {
        std::scoped_lock const lock{mutex_};
        playout_.set_sources(sources);
    }

    [[nodiscard]] auto channels() const noexcept -> uint16_t { return format_.channels; }

    /// If there are any.
    [[nodiscard]] auto levels(engine_end const end) noexcept -> std::optional<Levels>&
    {
        return end == ENGINE_INPUT ? input_levels_ : output_levels_;
    }

    [[nodiscard]] auto status(engine_end const end) noexcept -> engine_status
    {
        std::scoped_lock const lock{mutex_};
        if (end == ENGINE_OUTPUT) {
            auto status = sent_;
            status.packets += sender_ ? sender_->counters().packets : 0;
            return status;
        }
        auto status = received_;
        if (receiver_) {
            add(status, receiver_->counters());
        }
        status.late = playout_.late;
        status.early = playout_.early;
        return status;
    }

    [[nodiscard]] auto sdp() const -> std::string
    {
        // the audio thread does not change what this reads
        auto const session = sender_ ? sender_->session() : std::nullopt;
        return session ? sdp::to_string(*session) : std::string{};
    }

    void set_grandmaster(std::optional<Grandmaster> const& grandmaster)
    {
        grandmaster_ = grandmaster;
        if (sender_) {
            {
                std::scoped_lock const lock{mutex_};
                sender_->set_grandmaster(grandmaster);
            }
            announce();
        }
    }

    void poll()
    {
        int64_t const time = statusbar::net::monotonic_ns();
        announcer_->tick(time);
        discovery_->on_ready(time);
        discovery_->tick(time);
    }

    [[nodiscard]] auto next_source() -> engine_source const*
    {
        if (std::exchange(is_returned_, false)) {
            found_.pop_front();
        }
        if (found_.empty()) {
            return nullptr;
        }
        is_returned_ = true;
        auto& source = found_.front();
        source.out.session = source.session.c_str();
        source.out.name = source.name.c_str();
        source.out.sdp = source.sdp.c_str();
        return &source.out;
    }

  private:
    /// Which sample it is now.
    [[nodiscard]] auto now() const noexcept -> uint64_t { return clock_.index_at(platform::ptp_ns()); }

    /// In samples, as they now are.
    [[nodiscard]] auto link_offset() const noexcept -> uint32_t
    {
        return count_frames(format_.sample_rate, link_offset_us_);
    }

    /// How long before they are heard the player is to have samples.
    [[nodiscard]] auto play_lead() const noexcept -> uint32_t
    {
        return player_ ? count_frames(format_.sample_rate, player_->lead_us()) : 0;
    }

    /// Whether an input's packets can be there in time to be played.
    [[nodiscard]] auto has_time_for(sdp::Media const& media, uint32_t const link_offset_us) const noexcept -> bool
    {
        uint32_t const rate = format_.sample_rate;
        return media.frames_per_packet() + count_frames(rate, MARGIN_US) + play_lead() <= count_frames(rate, link_offset_us);
    }

    /// The first that the player is not to have yet when it is sample `index`.
    [[nodiscard]] auto played_by(uint64_t const index) const noexcept -> uint64_t
    {
        return index - link_offset() + play_lead();
    }

    /// Something that another device, or this one, has announced, or its end.
    void found(sap::SapDirectory::Event const& event)
    {
        auto const& [key, session, origin, hash, last_seen, first_seen] = event.entry;
        std::string const id = std::to_string(key.session_id) + ' ' + key.address + ' ' + key.username;
        if (event.kind != sap::SapDirectory::Kind::announced) {
            found_.push_back({.session = id, .name = {}, .sdp = {}});
            return;
        }
        for (size_t i = 0; i < session.media.size(); ++i) {
            auto const stream = sdp::leg_session(session, i);
            Source source{.session = id, .name = session.name, .sdp = sdp::to_string(stream)};
            source.out.heard_at = platform::ptp_ns();
            source.out.flow = make_flow(stream);
            put_address(source.out.origin, origin);
            source.out.index = static_cast<uint16_t>(i);
            source.out.count = static_cast<uint16_t>(session.media.size());
            found_.push_back(std::move(source));
        }
    }

    /// Has others told of the connected output, when next polled. One that does not fit in a
    /// SAP packet is not announced.
    void announce()
    {
        if (auto const session = sender_->session()) {
            (void)announcer_->announce(ANNOUNCED, *session);
        }
    }

    static void add(engine_status& status, Counters const& counters) noexcept
    {
        status.packets += counters.packets;
        status.unsupported += counters.drops.payload_type + counters.drops.size;
    }

    /// Before `is_sending_` changes.
    void count_sending(bool const is_started) noexcept
    {
        sent_.starts += is_started && !is_sending_ ? 1 : 0;
        sent_.stops += !is_started && is_sending_ ? 1 : 0;
    }

    /// Fills `out`, of whole frames, from frame `index` on, with what is sent.
    void make_audio(uint64_t index, std::span<uint8_t> out) noexcept
    {
        std::array<Sample, MAX_CHANNELS> samples{};
        auto const frame = std::span{samples}.first(format_.channels);
        for (size_t const size = frame.size() * WIRE_BYTES; out.size() >= size; out = out.subspan(size), ++index) {
            if (is_tone_) {
                make_tone(index, format_.sample_rate, frame);
            } else {
                make_ramp(index, frame);
            }
            if (output_levels_) {
                output_levels_->amplify(frame);
                output_levels_->measure(frame);
            }
            put_frame(frame, out, WIRE_BYTES);
        }
    }

    /// An input's stream may have another number of channels than are played.
    [[nodiscard]] auto input_format(sdp::Session const& session) const noexcept -> StreamFormat
    {
        auto format = format_;
        uint16_t const channels = session.media.front().channels;
        format.channels = channels >= 1 && channels <= MOST_RECEIVED ? channels : format.channels;
        return format;
    }

    [[nodiscard]] auto make_sender(StreamFormat const& format, Transport& transport) -> std::unique_ptr<Sender>
    {
        FrameProvider provider = [this](uint64_t const index, uint32_t, std::span<uint8_t> const out) {
            make_audio(index, out);
            return Supply::frames;
        };
        return std::make_unique<Sender>(format, std::move(provider), transport, name_);
    }

    [[nodiscard]] auto connect_input() -> statusbar::Status
    {
        disconnect_input();  // a unicast address can have only one socket
        FrameHandler handler = [this](uint64_t const index, uint32_t, std::span<uint8_t const> const frames) {
            is_heard_ = true;
            playout_.keep(index, frames);
        };
        auto const format = input_format(*input_);
        auto receiver = std::make_unique<Receiver>(format, std::move(handler), *transport_);
        if (auto const configured = receiver->configure(*input_); !configured) {
            return configured;
        }
        std::scoped_lock const lock{mutex_};
        playout_.set_stream(format.channels);
        receiver_ = std::move(receiver);
        return statusbar::success();
    }

    void disconnect_input() noexcept
    {
        std::unique_ptr<Receiver> receiver;
        std::scoped_lock const lock{mutex_};
        receiver_.swap(receiver);
        if (receiver) {
            add(received_, receiver->counters());
        }
        received_.stops += heard_at_ ? 1 : 0;
        received_.is_interrupted = false;
        is_playing_ = is_heard_ = false;
        heard_at_.reset();
        lost_ = 0;
        // `lock` goes before `receiver`, which closes its socket
    }

    [[nodiscard]] auto connect_output() -> statusbar::Status
    {
        disconnect_output();
        auto sender = make_sender(format_, *transport_);
        if (last_sender_) {
            sender->continue_from(*last_sender_);
            // which is in samples, and they may have had another rate
            sender->set_send_offset(Sender::default_send_offset(format_));
        }
        sender->set_grandmaster(grandmaster_);
        if (auto const configured = sender->configure(*output_); !configured) {
            return configured;
        }
        {
            std::scoped_lock const lock{mutex_};
            sender_ = std::move(sender);
        }
        announce();
        return statusbar::success();
    }

    void disconnect_output() noexcept
    {
        std::unique_ptr<Sender> sender;
        {
            std::scoped_lock const lock{mutex_};
            sender_.swap(sender);
            sent_.packets += sender ? sender->counters().packets : 0;
            count_sending(false);
            is_sending_ = false;
        }
        if (sender) {
            (void)announcer_->withdraw(ANNOUNCED);  // if this is lost, it is forgotten in time
            sender->clear();
            last_sender_ = std::move(sender);
        }
    }

    void tick() noexcept
    {
        std::unique_lock const lock{mutex_, std::try_to_lock};
        if (!lock) {
            return;
        }
        uint64_t const index = follow_time();
        transport_->begin_tick();
        if (receiver_) {
            receiver_->drain(index);
            listen(index);
        }
        play(played_by(index));
        if (is_sending_) {
            uint64_t const due = index + count_frames(format_.sample_rate, launch_lead_us_);
            sender_->tick(due, launch_lead_us_ == 0 ? 0 : clock_.time_for(due));
        }
        transport_->end_tick();
    }

    /// PTP's time, by the local clock.
    [[nodiscard]] auto local_time() const noexcept -> uint64_t
    {
        return platform::local_ns() + static_cast<uint64_t>(ahead_);
    }

    /// Which sample it is now, by the time that is wanted, or on the way to it.
    auto follow_time() noexcept -> uint64_t
    {
        int64_t const wanted = wanted_ahead_;
        if (wanted == NOT_SET) {
            return now();
        }
        if (ahead_ == NOT_SET) {
            ahead_ = static_cast<int64_t>(platform::ptp_ns() - platform::local_ns());
        }
        int64_t const out = wanted - ahead_;
        bool const is_step = out > STEP_NS || out < -STEP_NS;
        ahead_ += is_step ? out : std::clamp(out, -SLEW_NS, SLEW_NS);
        uint64_t const index = clock_.index_at(local_time());
        if (is_step) {
            playout_.restart(played_by(index));
            if (heard_at_) {
                heard_at_ = index;
            }
            if (is_sending_) {
                sender_->pause();
            }
        }
        return index;
    }

    /// The receiver does not say when its sender has gone, only when packets come.
    void listen(uint64_t const index) noexcept
    {
        uint64_t const lost = receiver_->counters().lost;  // less, once a packet that was late comes
        received_.gaps += lost > lost_ ? 1 : 0;
        lost_ = lost;
        if (std::exchange(is_heard_, false)) {
            received_.starts += heard_at_ ? 0 : 1;
            received_.is_interrupted = false;
            heard_at_ = index;
        } else if (heard_at_ && index > *heard_at_ + count_frames(format_.sample_rate, SILENCE_US)) {
            heard_at_.reset();
            received_.is_interrupted = true;
            ++received_.stops;
            ++received_.interruptions;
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
            playout_.take(frame);
            if (!is_playing_) {
                std::ranges::fill(frame, 0);
            } else if (input_levels_) {
                input_levels_->measure(frame);
                input_levels_->amplify(frame);
            }
            if (player_ && !player_->write(frame)) {
                ++received_.unrecorded;
            }
        }
        if (player_) {
            player_->end_tick(ahead_ == NOT_SET ? 0 : ahead_, playout_.next() + link_offset());
        }
    }

    static constexpr char const* ANNOUNCED = "output";

    // what does not change, or which only the caller's thread uses
    std::unique_ptr<Transport> transport_;
    std::unique_ptr<platform::Announcer> announcer_;
    std::unique_ptr<platform::Discovery> discovery_;
    std::deque<Source> found_;
    bool is_returned_{false};  ///< the caller has the first
    std::optional<Grandmaster> grandmaster_;
    StreamFormat format_;               ///< this and the clock change only while `mutex_` is held
    mediaclock::PtpMediaClock clock_;  ///< of the format's rate
    bool is_tone_;
    std::string name_;
    uint32_t link_offset_us_;  ///< changes only while `mutex_` is held
    uint32_t most_link_offset_us_;
    uint32_t launch_lead_us_;
    std::optional<sdp::Session> input_;
    std::optional<sdp::Session> output_;
    std::unique_ptr<Sender> last_sender_;  ///< whose SDP the next one's is a new version of

    platform::Mutex mutex_;
    std::unique_ptr<Receiver> receiver_;
    std::unique_ptr<Sender> sender_;
    Playout playout_;
    std::unique_ptr<platform::Player> player_;  ///< if there is one
    uint64_t recording_start_;
    std::optional<Levels> input_levels_;  ///< these are there or not from the start
    std::optional<Levels> output_levels_;
    std::optional<uint64_t> heard_at_;  ///< when the last packet came, unless that is too long ago
    uint64_t lost_{0};                  ///< the receiver's count of samples, as last seen
    engine_status received_{};          ///< less what `receiver_` and `playout_` count
    engine_status sent_{};
    bool is_playing_{false};
    bool is_sending_{false};
    bool is_heard_{false};  ///< since the last tick

    // how far PTP's time is ahead of the local clock's, as last set, and as the audio thread has it
    std::atomic<int64_t> wanted_ahead_{NOT_SET};
    int64_t ahead_{NOT_SET};

    std::optional<platform::AudioThread> audio_;
};

engine_result engine_open(engine_config const* const config, engine** const out, char* const text) noexcept
{
    if (!is_supported(config->rate)) {
        return explain(text, ENGINE_UNSUPPORTED, "the rate can be 48000 or 96000");
    }
    if (config->channels == 0 || config->channels > MAX_CHANNELS) {
        return explain(text, ENGINE_UNSUPPORTED, "there can be 1 to 16 channels");
    }
    auto const address = statusbar::ip::parse_ipv4(config->destination);
    if (!address) {
        return explain(text, ENGINE_UNSUPPORTED, "the destination is not an IPv4 address");
    }
    auto transport = platform::open_transport(config->interface, config->launch_lead_us != 0);
    if (!transport) {
        return explain(text, ENGINE_FAILED, transport.error().message());
    }
    auto announcer = platform::open_announcer(config->interface, (*transport)->local_address());
    auto discovery = platform::open_discovery(config->interface);
    if (!announcer || !discovery) {
        auto const& error = announcer ? discovery.error() : announcer.error();
        return explain(text, ENGINE_FAILED, "SAP: " + error.message());
    }
    std::unique_ptr<platform::Player> player;
    if (config->recording != nullptr) {
        auto opened = platform::Player::open(config->recording, config->channels);
        if (!opened) {
            return explain(text, ENGINE_FAILED, opened.error().message());
        }
        player = std::move(*opened);
    }
    auto opened = std::make_unique<engine>(
        std::move(*transport), std::move(*announcer), std::move(*discovery), *config, std::move(player));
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

engine_result engine_set_rate(engine* const engine, uint32_t const rate, char* const text) noexcept
{
    if (!is_supported(rate)) {
        return explain(text, ENGINE_UNSUPPORTED, "the rate can be 48000 or 96000");
    }
    return engine->set_rate(rate, text);
}

uint64_t engine_recording_start(engine const* const engine) noexcept
{
    return engine->recording_start();
}

engine_result engine_configure(
    engine* const engine, engine_end const end, char const* const sdp, size_t const length, char* const text) noexcept
{
    auto session = sdp::parse({sdp, length});
    if (!session && session.error() == sdp::SdpError::unsupported_encoding) {
        return explain(text, ENGINE_UNSUPPORTED, session.error().message());
    }
    if (!session) {
        return explain(text, ENGINE_BAD_SDP, session.error().message());
    }
    return engine->configure(end, std::move(*session), text);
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

uint32_t engine_least_link_offset_us(engine const* const engine) noexcept
{
    return engine->least_link_offset_us();
}

engine_result engine_set_link_offset(engine* const engine, uint32_t const us, char* const text) noexcept
{
    return engine->set_link_offset(us, text);
}

void engine_set_sources(engine* const engine, uint16_t const* const sources) noexcept
{
    engine->set_sources({sources, engine->channels()});
}

engine_status engine_get_status(engine* const engine, engine_end const end) noexcept
{
    return engine->status(end);
}

void engine_set_gain(engine* const engine, engine_end const end, uint16_t const channel, float const db) noexcept
{
    engine->levels(end)->set_gain(channel, db);
}

void engine_set_mute(engine* const engine, engine_end const end, uint16_t const channel, bool const is_muted) noexcept
{
    engine->levels(end)->set_mute(channel, is_muted);
}

void engine_take_peaks(engine* const engine, engine_end const end, float* const peaks, float const least_db) noexcept
{
    auto& levels = *engine->levels(end);
    levels.take_peaks({peaks, levels.size()}, least_db);
}

size_t engine_get_sdp(engine const* const engine, char* const sdp, size_t const size) noexcept
{
    auto const text = engine->sdp();
    std::memcpy(sdp, text.data(), std::min(text.size(), size));
    return text.size();
}

void engine_clear(engine* const engine, engine_end const end) noexcept
{
    engine->clear(end);
}

bool engine_get_flow(engine const* const engine, engine_end const end, engine_flow* const out) noexcept
{
    auto const flow = engine->flow(end);
    if (flow) {
        *out = *flow;
    }
    return flow.has_value();
}

void engine_get_address(engine const* const engine, uint8_t address[4], uint8_t* const prefix) noexcept
{
    auto const local = engine->local_address();
    for (size_t i = 0; i < 4; ++i) {
        address[i] = local.octet(i);
    }
    *prefix = platform::prefix_length(local);
}

void engine_get_mac_address(engine const* const engine, uint8_t address[6]) noexcept
{
    auto const mac = engine->local_mac().value_or(statusbar::ieee::Eui48{});
    std::ranges::copy(mac.value, address);
}

void engine_set_grandmaster(engine* const engine, uint8_t const* const identity, uint8_t const domain) noexcept
{
    std::optional<Grandmaster> grandmaster;
    if (identity != nullptr) {
        uint64_t value = 0;
        for (uint8_t const byte : std::span{identity, 8}) {
            value = value << 8 | byte;
        }
        grandmaster.emplace().identity.from_uint64(value);
        grandmaster->domain = domain;
    }
    engine->set_grandmaster(grandmaster);
}

void engine_set_time(engine* const engine, int64_t const ahead_of_utc) noexcept
{
    engine->set_time(ahead_of_utc);
}

void engine_poll(engine* const engine) noexcept
{
    engine->poll();
}

bool engine_next_source(engine* const engine, engine_source* const out) noexcept
{
    auto const* const source = engine->next_source();
    if (source != nullptr) {
        *out = *source;
    }
    return source != nullptr;
}
