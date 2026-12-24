use crate::classes::{Block, MediaClock3, TimeSource};
use crate::cm4::refuse;
use crate::types::*;
use crate::{AddError, Device, Object, Status};
use alloc::{collections::BTreeMap, format, rc::Rc, string::String, vec};
use core::fmt::Write;
use futures_util::future::ready;

/// How a device keeps to the network's time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ptp {
    /// The identity of the clock that it follows, or its own if that is what others do.
    pub grandmaster: [u8; 8],
    pub domain: u8,
    pub sync_status: TimeSourceSyncStatus,
}

impl Ptp {
    /// The clock, as an SDP's `ts-refclk` has it: `ptp=IEEE1588-2008:00-11-...:0`.
    pub fn reference(&self) -> String {
        let mut reference = String::from("ptp=IEEE1588-2008");
        for (index, byte) in self.grandmaster.iter().enumerate() {
            let before = if index == 0 { ':' } else { '-' };
            // to a string, this cannot fail
            let _ = write!(reference, "{before}{byte:02X}");
        }
        format!("{reference}:{}", self.domain)
    }
}

/// The clock that a device plays and samples by, which is PTP's. Controllers cannot change it.
#[derive(Debug, Clone)]
pub struct Clock {
    pub time_source: Rc<TimeSource>,
    pub media_clock: Rc<MediaClock3>,
}

impl Clock {
    /// Adds the objects to a block, numbered from `first_ono`: the time source and the media
    /// clock. [`Endpoints::set_clock`](super::Endpoints::set_clock) has the streams use it.
    pub fn add(
        device: &Device,
        block: &Block,
        first_ono: ONo,
        sampling_rate: Frequency,
    ) -> Result<Self, AddError> {
        let time_source = TimeSource::new("PTP");
        time_source
            .time_delivery_mechanism
            .set(TimeDeliveryMechanism::IEEE1588_2008);
        // AES70 has deprecated these, but controllers may still ask
        time_source.protocol.set(TimeProtocol::IEEE1588_2008);
        time_source.reference_type.set(TimeReferenceType::TAI);
        time_source.time_delivery_parameters.set("{}".into());
        refuse! {
            time_source.time_delivery_mechanism.on_set;
            time_source.reference_sdp_description.on_set;
            time_source.reference_type.on_set;
            time_source.protocol.on_set;
            time_source.parameters.on_set;
            time_source.reference_id.on_set;
            time_source.time_delivery_parameters.on_set;
        }
        let time_source = device.add_numbered(block, first_ono, time_source)?;

        let media_clock = MediaClock3::new("Media Clock");
        let rate = MediaClockRate {
            nominal_rate: sampling_rate,
            ..Default::default()
        };
        media_clock
            .availability
            .set(MediaClockAvailability::Available);
        media_clock.time_source_ono.set(first_ono);
        media_clock.current_rate.set(rate);
        let rates = BTreeMap::from([(first_ono, vec![rate])]);
        media_clock.supported_rates.set(rates);
        media_clock
            .get_current_rate
            .on_call(move |()| ready(Ok::<_, Status>((rate, first_ono))));
        refuse! {
            media_clock.availability.on_set;
            media_clock.offset.on_set;
        }
        let media_clock = device.add_numbered(block, first_ono + 1, media_clock)?;

        let this = Self {
            time_source,
            media_clock,
        };
        this.set(None);
        Ok(this)
    }

    /// What controllers know the media clock by.
    pub fn ono(&self) -> ONo {
        self.media_clock.root().ono()
    }

    /// Says how the device is keeping to PTP, or that it is not.
    pub fn set(&self, ptp: Option<Ptp>) {
        use TimeSourceAvailability::{Available, Unavailable};
        let source = &self.time_source;
        source
            .availability
            .set(ptp.map_or(Unavailable, |_| Available));
        let reference = ptp.map(|ptp| ptp.reference()).unwrap_or_default();
        source.parameters.set(reference.clone());
        source.reference_sdp_description.set(reference);
        let status = ptp.map(|ptp| ptp.sync_status);
        source
            .sync_status
            .set(status.unwrap_or(TimeSourceSyncStatus::Unsynchronized));
    }
}
