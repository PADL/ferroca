#include "engine.h"

#include "audio.hpp"
#include "padl/aes67/aes67_receiver.hpp"
#include "padl/aes67/aes67_sender.hpp"
#include "padl/aes67/aes67_udp_transport.hpp"
#include "padl/mediaclock/mediaclock_ptp_clock.hpp"
#include "padl/sap/sap_announcer.hpp"
#include "padl/sap/sap_receiver.hpp"
#include "padl/sdp/sdp_error.hpp"
#include "padl/sdp/sdp_session.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <bit>
#include <cerrno>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <deque>
#include <fcntl.h>
#include <ifaddrs.h>
#include <memory>
#include <mutex>
#include <netinet/in.h>
#include <optional>
#include <net/if.h>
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
/// Beside a packet's own length, how long before it is played it has to have been sent: 2 ms,
/// a tick at each end.
constexpr uint32_t MARGIN = 96;

/// PTP time is TAI, which the system's clock has once it is told how far it is from UTC, as
/// ptp4l or phc2sys does.
auto now_ns() noexcept -> uint64_t
{
    timespec time{};
    clock_gettime(CLOCK_TAI, &time);
    return static_cast<uint64_t>(time.tv_sec) * SECOND_NS + static_cast<uint64_t>(time.tv_nsec);
}

/// Which sample it is now.
auto now() noexcept -> uint64_t
{
    return CLOCK.index_at(now_ns());
}

void put_address(uint8_t (&out)[4], statusbar::ip::IPv4Address const& address) noexcept
{
    for (size_t i = 0; i < 4; ++i) {
        out[i] = address.octet(i);
    }
}

/// Of the first stream in `session`, which has an address, or it would not have been read.
auto flow_of(sdp::Session const& session) -> engine_flow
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
        std::unique_ptr<UdpTransport> transport,
        std::unique_ptr<sap::SapAnnouncer> announcer,
        std::unique_ptr<sap::SapReceiver> discovery,
        engine_config const& config,
        int const recording)
        : transport_{std::move(transport)}
        , announcer_{std::move(announcer)}
        , discovery_{std::move(discovery)}
        , format_{.encoding = sdp::Encoding::l24, .channels = config.channels}
        , is_tone_{config.is_tone}
        , name_{config.name}
        , link_offset_{config.link_offset}
        , playout_{config.link_offset, config.channels}
        , recorded_from_{now() - config.link_offset}
    {
        if (recording >= 0) {
            recorder_.emplace(recording, config.channels);
        }
        playout_.restart(recorded_from_);
        discovery_->set_handler([this](sap::SapDirectory::Event const& event) { found(event); });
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

    [[nodiscard]] auto local_address() const noexcept -> statusbar::ip::IPv4Address { return transport_->local_address(); }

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
            Receiver receiver{format_, {}, trial};
            if (auto const configured = receiver.configure(session); !configured) {
                return explain(text, ENGINE_UNSUPPORTED, configured.error().message());
            }
            if (media.frames_per_packet() + MARGIN > link_offset_) {
                return explain(text, ENGINE_UNSUPPORTED, "its packets are too long for the link offset");
            }
        } else {
            if (auto const configured = make_sender(trial)->configure(session); !configured) {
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
        auto flow = flow_of(*session);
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
            is_playing_ = is_started;
        } else {
            if (!sender_) {
                return false;
            }
            if (is_sending_ && !is_started) {
                sender_->pause();
            }
            count_sending(is_started);
            is_sending_ = is_started;
        }
        return true;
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
            source.out.heard_at = now_ns();
            source.out.flow = flow_of(stream);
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

    [[nodiscard]] auto make_sender(Transport& transport) -> std::unique_ptr<Sender>
    {
        FrameProvider provider = [this](uint64_t const index, uint32_t, std::span<uint8_t> const out) {
            (is_tone_ ? make_tone : make_ramp)(index, format_.channels, out);
            return Supply::frames;
        };
        return std::make_unique<Sender>(format_, std::move(provider), transport, name_);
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
        auto sender = make_sender(*transport_);
        if (last_sender_) {
            sender->continue_from(*last_sender_);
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
        uint64_t const lost = receiver_->counters().lost;  // less, once a packet that was late comes
        received_.gaps += lost > lost_ ? 1 : 0;
        lost_ = lost;
        if (std::exchange(is_heard_, false)) {
            received_.starts += heard_at_ ? 0 : 1;
            received_.is_interrupted = false;
            heard_at_ = index;
        } else if (heard_at_ && index > *heard_at_ + SILENCE) {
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
            }
            if (recorder_ && !recorder_->write(frame)) {
                ++received_.unrecorded;
            }
        }
    }

    static constexpr char const* ANNOUNCED = "output";

    // what does not change, or which only the caller's thread uses
    std::unique_ptr<UdpTransport> transport_;
    std::unique_ptr<sap::SapAnnouncer> announcer_;
    std::unique_ptr<sap::SapReceiver> discovery_;
    std::deque<Source> found_;
    bool is_returned_{false};  ///< the caller has the first
    std::optional<Grandmaster> grandmaster_;
    StreamFormat format_;
    bool is_tone_;
    std::string name_;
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
    uint64_t lost_{0};                  ///< the receiver's count of samples, as last seen
    engine_status received_{};          ///< less what `receiver_` and `playout_` count
    engine_status sent_{};
    bool is_playing_{false};
    bool is_sending_{false};
    bool is_heard_{false};  ///< since the last tick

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
    auto const index = ::if_nametoindex(config->interface);
    auto announcer = sap::SapAnnouncer::open(index, (*transport)->local_address());
    auto discovery = sap::SapReceiver::open(index);
    if (!announcer || !discovery) {
        auto const& error = announcer ? discovery.error() : announcer.error();
        return explain(text, ENGINE_FAILED, "SAP: " + error.message());
    }
    int recording = -1;
    if (config->recording != nullptr) {
        recording = ::open(config->recording, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0666);
        if (recording < 0) {
            return explain(text, ENGINE_FAILED, std::generic_category().message(errno));
        }
    }
    auto opened = std::make_unique<engine>(
        std::move(*transport), std::move(*announcer), std::move(*discovery), *config, recording);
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
    *prefix = 32;
    ifaddrs* all = nullptr;
    if (getifaddrs(&all) != 0) {
        return;
    }
    for (auto const* one = all; one != nullptr; one = one->ifa_next) {
        if (one->ifa_addr == nullptr || one->ifa_netmask == nullptr || one->ifa_addr->sa_family != AF_INET) {
            continue;
        }
        sockaddr_in is{};
        sockaddr_in mask{};
        std::memcpy(&is, one->ifa_addr, sizeof(is));
        std::memcpy(&mask, one->ifa_netmask, sizeof(mask));
        if (std::memcmp(&is.sin_addr, address, 4) == 0) {
            *prefix = static_cast<uint8_t>(std::popcount(mask.sin_addr.s_addr));
        }
    }
    freeifaddrs(all);
}

bool engine_knows_tai() noexcept
{
    timespec utc{};
    clock_gettime(CLOCK_REALTIME, &utc);
    // they are read one after the other, but tens of seconds apart
    return now_ns() / SECOND_NS > static_cast<uint64_t>(utc.tv_sec) + 1;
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
