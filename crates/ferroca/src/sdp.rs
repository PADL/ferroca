//! SDP, by which both AES70 and NMOS controllers say what a stream is.

#[cfg(feature = "nmos")]
mod address;

#[cfg(feature = "nmos")]
pub(crate) use address::*;

use crate::Status;
use crate::aes67::MediaIDType;
use alloc::{string::String, vec::Vec};
use core::net::Ipv4Addr;

/// What an SDP says of one stream, or of the whole session.
#[derive(Debug, Default)]
struct Section<'a> {
    /// Each with its end.
    lines: Vec<&'a str>,
    port: Option<u16>,
    address: Option<Ipv4Addr>,
    label: Option<&'a str>,
    mid: Option<&'a str>,
}

/// An SDP, which is read once however many streams are in it.
#[derive(Debug)]
struct Sdp<'a> {
    session: Section<'a>,
    streams: Vec<Section<'a>>,
}

/// `IN IP4 239.1.2.3/32`: the address, and the rest from the slash.
fn read_connection(line: &str) -> Option<(Ipv4Addr, &str)> {
    let line = line.strip_prefix("IN IP4 ")?.trim_end();
    let (address, rest) = line.split_at(line.find('/').unwrap_or(line.len()));
    Some((address.trim().parse().ok()?, rest))
}

impl<'a> Sdp<'a> {
    fn parse(sdp: &'a str) -> Result<Self, Status> {
        if sdp.lines().next().map(str::trim_end) != Some("v=0") {
            return Err(Status::BadFormat);
        }
        let mut session = Section::default();
        let mut streams: Vec<Section<'_>> = Vec::new();
        for whole in sdp.split_inclusive('\n') {
            let line = whole.trim_end();
            if let Some(line) = line.strip_prefix("m=") {
                // audio 5004 RTP/AVP 96, and a port may say how many, as 5004/1
                let port = line
                    .split(' ')
                    .nth(1)
                    .and_then(|port| port.split('/').next());
                streams.push(Section {
                    port: port.and_then(|port| port.parse().ok()),
                    address: session.address,
                    ..Default::default()
                });
            }
            let section = streams.last_mut().unwrap_or(&mut session);
            section.lines.push(whole);
            if let Some(line) = line.strip_prefix("c=") {
                section.address = read_connection(line).map(|(address, _)| address);
            } else if let Some(label) = line.strip_prefix("a=label:") {
                section.label = Some(label);
            } else if let Some(mid) = line.strip_prefix("a=mid:") {
                section.mid = Some(mid);
            }
        }
        if streams.is_empty() {
            return Err(Status::BadFormat);
        }
        Ok(Self { session, streams })
    }

    /// The SDP of just one of the streams.
    fn extract(&self, stream: &Section<'_>) -> String {
        // a group is of streams that are no longer there
        let session = self.session.lines.iter();
        let session = session.filter(|line| !line.starts_with("a=group:"));
        session.chain(&stream.lines).copied().collect()
    }
}

/// The SDP of one of the streams in `sdp`: the only one that has the `id` which a controller
/// gives. This reads no more of it than it needs to for that.
pub(crate) fn select(sdp: &str, kind: MediaIDType, id: &str) -> Result<String, Status> {
    let sdp = Sdp::parse(sdp)?;
    let is_wanted = |index: usize, stream: &Section<'_>| match kind {
        MediaIDType::None => true,
        MediaIDType::Ordinal => id.parse() == Ok(index + 1),
        MediaIDType::Label => stream.label == Some(id),
        MediaIDType::Mid => stream.mid == Some(id),
        MediaIDType::PortNo => stream.port.is_some() && id.parse().ok() == stream.port,
        MediaIDType::TransportAddress4 => id.rsplit_once(':').is_some_and(|(address, port)| {
            let (address, port) = (address.parse().ok(), port.parse().ok());
            address.is_some() && port.is_some() && (address, port) == (stream.address, stream.port)
        }),
        MediaIDType::TransportAddress6 => false,
    };
    let mut wanted = (0..)
        .zip(&sdp.streams)
        .filter(|(index, stream)| is_wanted(*index, stream));
    match (wanted.next(), wanted.next()) {
        (Some((_, stream)), None) => Ok(sdp.extract(stream)),
        _ => Err(Status::ParameterError),
    }
}
