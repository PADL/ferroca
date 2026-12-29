//! The clock that a device's streams go by, as AES67 and Milan both have it.

use crate::classes::{Block, MediaClock3, TimeSource};
use crate::cm4::refuse;
use crate::types::*;
use crate::{AddError, Device, Object, Status};
use alloc::{collections::BTreeMap, format, rc::Rc, string::String, vec::Vec};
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
        format!("ptp=IEEE1588-2008:{}:{}", self.identity(), self.domain)
    }

    fn identity(&self) -> String {
        let mut identity = String::new();
        for (index, byte) in self.grandmaster.iter().enumerate() {
            let before = if index == 0 { "" } else { "-" };
            // to a string, this cannot fail
            let _ = write!(identity, "{before}{byte:02X}");
        }
        identity
    }
}

/// The clock that a device plays and samples by, which is PTP's. Controllers can only change how
/// many samples it has in a second, and that only if the device [lets](Self::on_set_rate) them.
#[derive(Debug, Clone)]
pub struct Clock {
    pub time_source: Rc<TimeSource>,
    pub media_clock: Rc<MediaClock3>,
}

impl Clock {
    /// Adds the objects to a block, numbered from `first_ono`: the time source and the media
    /// clock. `mechanism` says which PTP that is, such as `IEEE1588_2008` for AES67 and
    /// `IEEE8021AS` for Milan. The clock runs at the first of `sampling_rates`, and could at the
    /// others.
    ///
    /// The streams use it once they are told to:
    /// [`aes67::Endpoints::set_clock`](crate::aes67::Endpoints::set_clock) or
    /// [`milan::Entity::set_clock`](crate::milan::Entity::set_clock).
    pub fn add(
        device: &Device,
        block: &Block,
        first_ono: ONo,
        mechanism: TimeDeliveryMechanism,
        sampling_rates: &[Frequency],
    ) -> Result<Self, AddError> {
        let time_source = TimeSource::new("PTP");
        time_source.time_delivery_mechanism.set(mechanism);
        // AES70 has deprecated these, but controllers may still ask
        time_source.protocol.set(match mechanism {
            TimeDeliveryMechanism::IEEE8021AS => TimeProtocol::IEEE_802_1AS,
            _ => TimeProtocol::IEEE1588_2008,
        });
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
        let rates = Vec::from_iter(sampling_rates.iter().map(|&nominal_rate| MediaClockRate {
            nominal_rate,
            ..Default::default()
        }));
        media_clock
            .availability
            .set(MediaClockAvailability::Available);
        media_clock.time_source_ono.set(first_ono);
        media_clock
            .current_rate
            .set(rates.first().cloned().unwrap_or_default());
        let rates = BTreeMap::from([(first_ono, rates)]);
        media_clock.supported_rates.set(rates);
        refuse! {
            media_clock.availability.on_set;
            media_clock.offset.on_set;
        }
        let media_clock = device.add_numbered(block, first_ono + 1, media_clock)?;
        let this = Rc::downgrade(&media_clock);
        media_clock.get_current_rate.on_call(move |()| {
            let clock = this.upgrade().ok_or(Status::ProcessingFailed);
            ready(clock.map(|clock| (clock.current_rate.get(), clock.time_source_ono.get())))
        });

        let this = Self {
            time_source,
            media_clock,
        };
        this.set(None);
        Ok(this)
    }

    /// How many samples it has in a second.
    pub fn sampling_rate(&self) -> Frequency {
        self.media_clock.current_rate.borrow().nominal_rate
    }

    /// Says that it has another of the rates that it was added with, if something other than this
    /// clock's own controllers has changed it.
    pub fn set_sampling_rate(&self, rate: Frequency) {
        let supported = self.media_clock.supported_rates.borrow();
        let mut rates = supported.values().flatten();
        let rate = rates.find(|has| has.nominal_rate == rate).cloned();
        drop(supported);
        if let Some(rate) = rate {
            self.media_clock.current_rate.set(rate);
        }
    }

    /// Lets controllers choose among the rates that the clock was added with. `handler` is given
    /// one that it does not have now, and it has that once this succeeds.
    ///
    /// What becomes of the streams depends on what they are. AES67's have the clock's rate, so its
    /// handler is to refuse while there are any that would be broken off, with
    /// [`InvalidRequest`](Status::InvalidRequest), and otherwise to call
    /// [`aes67::Endpoints::set_sampling_rate`](crate::aes67::Endpoints::set_sampling_rate). Milan's
    /// have rates of their own, and only play while that is the clock's.
    pub fn on_set_rate<F>(&self, handler: impl Fn(Frequency) -> F + 'static)
    where
        F: Future<Output = Result<(), Status>> + 'static,
    {
        let this = Rc::downgrade(&self.media_clock);
        let handler = Rc::new(handler);
        self.media_clock.set_current_rate.on_call(
            move |(wanted, source): (MediaClockRate, ONo)| {
                let (clock, handler) = (this.upgrade(), handler.clone());
                async move {
                    let clock = clock.ok_or(Status::ProcessingFailed)?;
                    let supported = clock.supported_rates.get().remove(&source);
                    let rate = supported
                        .ok_or(Status::BadONo)?
                        .into_iter()
                        .find(|rate| rate.nominal_rate == wanted.nominal_rate)
                        .ok_or(Status::ParameterOutOfRange)?;
                    if rate != clock.current_rate.get() {
                        handler(rate.nominal_rate).await?;
                        clock.current_rate.set(rate);
                    }
                    Ok(())
                }
            },
        );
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
        let is_gptp = source.time_delivery_mechanism.get() == TimeDeliveryMechanism::IEEE8021AS;
        let reference = ptp.map(|ptp| match is_gptp {
            true => format!("ptp=IEEE802.1AS-2011:{}", ptp.identity()),
            false => ptp.reference(),
        });
        let reference = reference.unwrap_or_default();
        let reference_id = ptp.map(|ptp| format!("{}:{}", ptp.identity(), ptp.domain));
        source.reference_id.set(reference_id.unwrap_or_default());
        source.parameters.set(reference.clone());
        source.reference_sdp_description.set(reference);
        let status = ptp.map(|ptp| ptp.sync_status);
        source
            .sync_status
            .set(status.unwrap_or(TimeSourceSyncStatus::Unsynchronized));
    }
}
