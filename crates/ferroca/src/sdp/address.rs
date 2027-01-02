//! Where a stream goes, as its SDP says, and how to say otherwise.

use super::{Sdp, read_connection};
use crate::types::MediaStreamMode;
use alloc::{format, string::String, vec::Vec};
use core::net::Ipv4Addr;

/// The port that RTP has unless something says otherwise.
pub(crate) const DEFAULT_PORT: u16 = 5004;

/// Where a stream goes, and who alone may send it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Address {
    pub(crate) destination: Ipv4Addr,
    pub(crate) port: u16,
    pub(crate) source: Option<Ipv4Addr>,
}

/// One of the streams in an SDP.
#[derive(Debug, PartialEq)]
pub(crate) struct Stream {
    /// Which it is, from one, unless it is the only one.
    pub(crate) place: Option<usize>,
    /// Its own SDP.
    pub(crate) sdp: String,
    pub(crate) address: Address,
}

/// `incl IN IP4 239.1.2.3 192.0.2.1`: the only sender, if just one is named.
fn read_source(line: &str) -> Option<Ipv4Addr> {
    let mut words = line.split_ascii_whitespace();
    let is_one = words.next() == Some("incl") && words.clone().count() == 4;
    words.nth(3).filter(|_| is_one)?.parse().ok()
}

/// The last filter in some lines, if there is one.
fn find_filter<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let mut lines = lines.iter().rev();
    lines.find_map(|line| line.strip_prefix("a=source-filter:"))
}

/// Whether one of a stream's lines says that it is of linear PCM.
fn is_pcm(line: &str) -> bool {
    let map = line.strip_prefix("a=rtpmap:");
    let encoding = map.and_then(|map| map.split_once(' '));
    encoding.is_some_and(|(_, encoding)| {
        let mut known = ["L16/", "L24/", "L32/"].iter();
        known.any(|name| encoding.starts_with(name))
    })
}

/// The first stream in an SDP that is audio of linear PCM and has an address.
pub(crate) fn find_audio(sdp: &str) -> Option<Stream> {
    let sdp = Sdp::parse(sdp).ok()?;
    let session_filter = find_filter(&sdp.session.lines);
    (1..).zip(&sdp.streams).find_map(|(place, stream)| {
        let is_audio = stream.lines[0].starts_with("m=audio ");
        if !is_audio || !stream.lines.iter().any(|line| is_pcm(line)) {
            return None;
        }
        let address = Address {
            destination: stream.address?,
            port: stream.port?,
            source: find_filter(&stream.lines)
                .or(session_filter)
                .and_then(read_source),
        };
        Some(Stream {
            place: (sdp.streams.len() > 1).then_some(place),
            sdp: sdp.extract(stream),
            address,
        })
    })
}

/// Has the SDP of one stream give `connection` with the stream, and not for the whole session,
/// and `filter` if there is one. These go where RFC 8866 has them: only a title comes before a
/// connection, and all but attributes before an attribute.
fn place_address<'a>(
    mut lines: Vec<&'a str>,
    connection: &'a str,
    filter: Option<&'a str>,
) -> String {
    let is_media = |line: &&str| line.starts_with("m=");
    let media = lines.iter().position(is_media).unwrap_or(lines.len());
    let has_title = |line: &&str| line.starts_with("i=");
    let place = media + 1 + usize::from(lines.get(media + 1).is_some_and(has_title));
    let place = place.min(lines.len());
    lines.insert(place, connection);
    if let Some(filter) = filter {
        let is_attribute = |line: &&str| line.starts_with("a=");
        let attributes = lines[place..].iter().position(is_attribute);
        lines.insert(
            attributes.map_or(lines.len(), |first| place + first),
            filter,
        );
    }
    lines.join("\r\n") + "\r\n"
}

/// Has the SDP of one stream say that it goes elsewhere.
pub(crate) fn readdress(sdp: &str, address: Address) -> String {
    let Address {
        destination,
        port,
        source,
    } = address;
    let known = sdp
        .lines()
        .filter_map(|line| read_connection(line.strip_prefix("c=")?))
        .next_back();
    // only a multicast address has one, and IPv4's always does
    let ttl = match (destination.is_multicast(), known) {
        (false, _) => "",
        (true, Some((_, ttl))) if !ttl.is_empty() => ttl,
        (true, _) => "/32",
    };
    let connection = format!("c=IN IP4 {destination}{ttl}");
    let filter = source.map(|one| format!("a=source-filter: incl IN IP4 {destination} {one}"));
    let mut media = String::new();
    if let Some(line) = sdp.lines().find_map(|line| line.strip_prefix("m=audio ")) {
        let rest = line.split_once(' ').map_or("", |(_, rest)| rest);
        media = format!("m=audio {port} {rest}");
    }
    let lines = sdp.lines().filter_map(|line| match line {
        line if line.starts_with("m=audio ") => Some(&media[..]),
        line if line.starts_with("c=") || line.starts_with("a=source-filter:") => None,
        line => Some(line),
    });
    place_address(lines.collect(), &connection, filter.as_deref())
}

/// Has the SDP of one stream give its address with the stream, and not for the whole session. That
/// means the same, but not every controller looks there.
pub(crate) fn with_media_address(sdp: &str) -> String {
    let mut lines = Vec::from_iter(sdp.lines());
    let find = |prefix: &str| lines.iter().position(|line| line.starts_with(prefix));
    let (Some(address), Some(media)) = (find("c="), find("m=")) else {
        return sdp.into();
    };
    let has_own = lines[media..].iter().any(|line| line.starts_with("c="));
    if address > media || has_own {
        return sdp.into();
    }
    let connection = lines.remove(address);
    place_address(lines, connection, None)
}

/// An SDP for a stream of which only the address is known: it is taken to be as the last one was.
pub(crate) fn describe(mode: &MediaStreamMode, address: Address) -> String {
    let encoding = mode.encoding_type.strip_prefix("audio/").unwrap_or("L24");
    let rate = (mode.sampling_rate + 0.5) as u32;
    let channels = mode.channel_count.max(1);
    let microseconds = match (mode.packet_time * 1e6 + 0.5) as u32 {
        0 => 1000,
        known => known,
    };
    let packet_time = format!("{}.{:03}", microseconds / 1000, microseconds % 1000);
    let packet_time = packet_time.trim_end_matches('0').trim_end_matches('.');
    let sdp = format!(
        "v=0\r\no=- 0 0 IN IP4 0.0.0.0\r\ns=NMOS\r\nt=0 0\r\nm=audio {DEFAULT_PORT} RTP/AVP 97\r\n\
         a=rtpmap:97 {encoding}/{rate}/{channels}\r\na=ptime:{packet_time}\r\na=recvonly\r\n\
         a=mediaclk:direct=0\r\n"
    );
    readdress(&sdp, address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aes67::l24;

    const HEAD: &str = "v=0\r\no=- 1 1 IN IP4 192.0.2.1\r\ns=Desk\r\nt=0 0\r\n";
    const FILM: &str = "m=video 6000 RTP/AVP 98\r\nc=IN IP4 239.1.2.9/32\r\na=rtpmap:98 raw/9\r\n";
    const SOUND: &str = "m=audio 5006 RTP/AVP 96\r\nc=IN IP4 239.1.2.3/15\r\n\
         a=rtpmap:96 L24/48000/2\r\na=source-filter: incl IN IP4 239.1.2.3 192.0.2.1\r\na=x\r\n";

    fn address(destination: [u8; 4], port: u16, source: Option<[u8; 4]>) -> Address {
        Address {
            destination: destination.into(),
            port,
            source: source.map(Into::into),
        }
    }

    fn read(sdp: &str) -> Option<Address> {
        find_audio(sdp).map(|stream| stream.address)
    }

    #[test]
    fn a_stream_is_found_among_others() {
        let known = address([239, 1, 2, 3], 5006, Some([192, 0, 2, 1]));
        let stream = |place| Stream {
            place,
            sdp: [HEAD, SOUND].concat(),
            address: known,
        };
        let all = [HEAD, FILM, SOUND, SOUND].concat();
        assert_eq!(find_audio(&all), Some(stream(Some(2))));
        assert_eq!(find_audio(&[HEAD, SOUND].concat()), Some(stream(None)));
        for none in ["What?", HEAD, &[HEAD, FILM].concat()] {
            assert_eq!(find_audio(none), None);
        }
    }

    #[test]
    fn what_the_session_says_is_so_of_a_stream() {
        let (connection, filter) = (
            "c=IN IP4 239.1.2.3/15\r\n",
            "a=source-filter: incl IN IP4 239.1.2.3 192.0.2.1\r\n",
        );
        let stream = SOUND.replace(connection, "").replace(filter, "");
        let sdp = [HEAD, connection, filter, &stream].concat();
        let known = address([239, 1, 2, 3], 5006, Some([192, 0, 2, 1]));
        assert_eq!(read(&sdp), Some(known));
    }

    /// One SDP cannot keep the device busy, however many streams it says that it has.
    #[test]
    fn many_streams_are_read_once() {
        let sdp = [HEAD, &"a=x\r\n".repeat(10_000), &"m=\r\n".repeat(50_000)].concat();
        let start = std::time::Instant::now();
        assert_eq!(find_audio(&sdp), None);
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn what_is_not_understood_is_not_read() {
        let sdp = [HEAD, SOUND].concat();
        for (from, to) in [
            ("L24/", "opus/"),
            ("IP4 239.1.2.3/15", "IP6 ff02::1"),
            ("audio 5006", "audio x"),
        ] {
            assert_eq!(read(&sdp.replace(from, to)), None, "{to}");
        }
        // that all but one may send says nothing of who does
        let others = sdp.replace("incl", "excl");
        assert_eq!(read(&others).unwrap().source, None);
    }

    #[test]
    fn only_the_address_is_changed() {
        let sdp = [HEAD, SOUND].concat();
        let other = address([239, 9, 9, 9], 5010, None);
        let changed = readdress(&sdp, other);
        assert_eq!(read(&changed), Some(other));
        assert!(changed.starts_with(HEAD));
        assert!(changed.contains("c=IN IP4 239.9.9.9/15\r\n") && changed.ends_with("a=x\r\n"));
        let unicast = address([192, 0, 2, 7], 5010, Some([192, 0, 2, 1]));
        let changed = readdress(&sdp, unicast);
        assert_eq!(read(&changed), Some(unicast));
        assert!(changed.contains("c=IN IP4 192.0.2.7\r\n"));

        // each line has its place, whatever else there is
        let (title, rest) = ("i=Left\r\nb=AS:9\r\n", "a=rtpmap:96 L24/48000/2\r\n");
        let sdp = [HEAD, "m=audio 1 RTP/AVP 96\r\n", title, rest].concat();
        let ordered = "m=audio 5010 RTP/AVP 96\r\ni=Left\r\nc=IN IP4 192.0.2.7\r\nb=AS:9\r\n\
             a=source-filter: incl IN IP4 192.0.2.7 192.0.2.1\r\n";
        assert_eq!(readdress(&sdp, unicast), [HEAD, ordered, rest].concat());
    }

    #[test]
    fn an_address_is_given_with_the_stream() {
        let (address, rest) = ("c=IN IP4 239.1.2.3/32\r\n", "m=audio 5004 RTP/AVP 96\r\n");
        let sdp = ["v=0\r\ns=Desk\r\n", address, "t=0 0\r\n", rest].concat();
        let moved = ["v=0\r\ns=Desk\r\nt=0 0\r\n", rest, address].concat();
        assert_eq!(with_media_address(&sdp), moved);
        let (title, more) = ("i=Left\r\n", "a=x\r\n");
        assert_eq!(
            with_media_address(&[&sdp, title, more].concat()),
            moved.replace(address, &[title, address, more].concat())
        );
        for same in [&moved[..], &[HEAD, SOUND].concat(), &[HEAD, rest].concat()] {
            assert_eq!(with_media_address(same), same);
        }
    }

    #[test]
    fn a_stream_can_be_described_by_its_address() {
        let known = address([239, 1, 2, 3], 5004, None);
        let sdp = describe(&l24(96000.0, 8, 125e-6), known);
        assert_eq!(read(&sdp), Some(known));
        assert!(sdp.contains("L24/96000/8\r\na=ptime:0.125\r\n"), "{sdp}");
        assert!(describe(&l24(48000.0, 2, 1e-3), known).contains("a=ptime:1\r\n"));
    }
}
