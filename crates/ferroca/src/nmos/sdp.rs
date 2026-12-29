//! What NMOS has to know of an SDP, or change in one. The rest of it is left as it was.

use crate::aes67::{MediaIDType, select_media};
use crate::types::MediaStreamMode;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::Ipv4Addr;

/// The port that RTP has unless something says otherwise.
pub(super) const DEFAULT_PORT: u16 = 5004;

/// Where a stream goes, and who alone may send it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Address {
    pub(super) destination: Ipv4Addr,
    pub(super) port: u16,
    pub(super) source: Option<Ipv4Addr>,
}

/// The SDPs of each stream that is in one.
pub(super) fn split(sdp: &str) -> Vec<String> {
    (1usize..)
        .map_while(|place| select_media(sdp, MediaIDType::Ordinal, &place.to_string()).ok())
        .collect()
}

/// `IN IP4 239.1.2.3/32`: the address, and the rest from the slash.
fn connection(line: &str) -> Option<(Ipv4Addr, &str)> {
    let address = line.strip_prefix("IN IP4 ")?.trim_end();
    let end = address.find('/').unwrap_or(address.len());
    Some((address[..end].parse().ok()?, &address[end..]))
}

/// `incl IN IP4 239.1.2.3 192.0.2.1`: the only sender, if just one is named.
fn source_filter(line: &str) -> Option<Ipv4Addr> {
    let mut words = line.split_ascii_whitespace();
    let is_one = words.next() == Some("incl") && words.clone().count() == 4;
    words.nth(3).filter(|_| is_one)?.parse().ok()
}

/// Reads the SDP of one stream, if that is of linear PCM.
pub(super) fn read(sdp: &str) -> Option<Address> {
    let mut port = None;
    let mut destination = None;
    let mut source = None;
    let mut is_pcm = false;
    for line in sdp.lines() {
        if let Some(media) = line.strip_prefix("m=audio ") {
            port = media
                .split([' ', '/'])
                .next()
                .and_then(|port| port.parse().ok());
        } else if let Some(line) = line.strip_prefix("c=") {
            destination = Some(connection(line)?.0);
        } else if let Some(filter) = line.strip_prefix("a=source-filter:") {
            source = source_filter(filter);
        } else if let Some(map) = line.strip_prefix("a=rtpmap:") {
            let encoding = map.split_once(' ').map_or("", |(_, encoding)| encoding);
            is_pcm |= ["L16/", "L24/", "L32/"]
                .iter()
                .any(|name| encoding.starts_with(name));
        }
    }
    Some(Address {
        destination: destination?,
        port: port?,
        source,
    })
    .filter(|_| is_pcm)
}

/// Has the SDP of one stream say that it goes elsewhere.
pub(super) fn readdress(sdp: &str, address: Address) -> String {
    let ttl = sdp
        .lines()
        .filter_map(|line| connection(line.strip_prefix("c=")?))
        .next_back();
    // only a multicast address has one, and IPv4's always does
    let ttl = match (address.destination.is_multicast(), ttl) {
        (false, _) => "",
        (true, Some((_, ttl))) if !ttl.is_empty() => ttl,
        (true, _) => "/32",
    };
    let mut out = String::new();
    let mut line_out = |line: &str| {
        out.push_str(line);
        out.push_str("\r\n");
    };
    for line in sdp.lines() {
        if line.starts_with("c=") || line.starts_with("a=source-filter:") {
            continue;
        }
        let Some(media) = line.strip_prefix("m=audio ") else {
            line_out(line);
            continue;
        };
        let rest = media.split_once(' ').map_or("", |(_, rest)| rest);
        line_out(&format!("m=audio {} {rest}", address.port));
        line_out(&format!("c=IN IP4 {}{ttl}", address.destination));
        if let Some(source) = address.source {
            let destination = address.destination;
            line_out(&format!(
                "a=source-filter: incl IN IP4 {destination} {source}"
            ));
        }
    }
    out
}

/// Has the SDP of one stream give its address with the stream, and not for the whole session. That
/// means the same, but not every controller looks there.
pub(super) fn with_media_address(sdp: &str) -> String {
    let (session, media) = match sdp.find("\nm=") {
        Some(end) => sdp.split_at(end + 1),
        None => return sdp.into(),
    };
    let Some(address) = session.lines().find(|line| line.starts_with("c=")) else {
        return sdp.into();
    };
    if media.lines().any(|line| line.starts_with("c=")) {
        return sdp.into();
    }
    let mut out = String::new();
    let mut is_due = false;
    for line in sdp.lines().filter(|line| *line != address) {
        // only a title comes before it
        if is_due && !line.starts_with("i=") {
            out.push_str(address);
            out.push_str("\r\n");
            is_due = false;
        }
        out.push_str(line);
        out.push_str("\r\n");
        is_due |= line.starts_with("m=");
    }
    if is_due {
        out.push_str(address);
        out.push_str("\r\n");
    }
    out
}

/// An SDP for a stream of which only the address is known: it is taken to be as the last one was.
pub(super) fn describe(mode: &MediaStreamMode, address: Address) -> String {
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

    #[test]
    fn a_stream_is_found_among_others() {
        let all = split(&[HEAD, FILM, SOUND].concat());
        assert_eq!(all, [[HEAD, FILM].concat(), [HEAD, SOUND].concat()]);
        assert_eq!(read(&all[0]), None);
        let known = address([239, 1, 2, 3], 5006, Some([192, 0, 2, 1]));
        assert_eq!(read(&all[1]), Some(known));
        assert!(split("What?").is_empty());
        assert!(split(HEAD).is_empty());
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
