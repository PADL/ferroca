//! What `src/ptp.c` says of Zephyr's PTP stack.

use ferroca::aes67::Ptp;
use ferroca::types::TimeSourceSyncStatus;

/// How far, in nanoseconds, the clock may be from the grandmaster's to be called synchronized,
/// and to go on being called so while it settles. A packet is 1 ms.
const CLOSE: u64 = 100_000;
const STILL_CLOSE: u64 = 1_000_000;

#[repr(C)]
#[derive(Default)]
struct Status {
    grandmaster: [u8; 8],
    domain: u8,
    is_following: bool,
    is_measured: bool,
    offset: i64,
}

unsafe extern "C" {
    fn ptp_get_status(status: *mut Status);
    fn address_start();
    fn launch_lead() -> u32;
    fn system_link_offset() -> u32;
    fn system_most_link_offset() -> u32;
    fn system_get_address(address: *mut u8, prefix: *mut u8);
}

/// How long before a packet is to go it is to be made: zero if the hardware does not send at times
/// that it is given.
pub fn launch_lead_us() -> u32 {
    // SAFETY: it only asks the interface's driver
    let ns = unsafe { launch_lead() };
    ns / 1000
}

/// How long after its own time a sample is played, as the firmware was configured, and the longest that
/// can be made, in microseconds.
pub fn link_offsets_us() -> (u32, u32) {
    // SAFETY: they only return what they were built with
    unsafe { (system_link_offset(), system_most_link_offset()) }
}

/// The grandmaster that is followed, if one is. `last` is what this returned before.
pub fn status(last: Option<Ptp>) -> Option<Ptp> {
    let mut status = Status::default();
    // SAFETY: C fills it in, and does not keep the pointer
    unsafe { ptp_get_status(&mut status) };
    let was_close = last.is_some_and(|last| {
        last.sync_status == TimeSourceSyncStatus::Synchronized
            && last.grandmaster == status.grandmaster
    });
    let most = if was_close { STILL_CLOSE } else { CLOSE };
    let is_close = status.is_measured && status.offset.unsigned_abs() < most;
    status.is_following.then_some(Ptp {
        grandmaster: status.grandmaster,
        domain: status.domain,
        sync_status: match is_close {
            true => TimeSourceSyncStatus::Synchronized,
            false => TimeSourceSyncStatus::Synchronizing,
        },
    })
}

/// Asks the network for an address, and says on the console when it has one.
pub fn start_address() {
    unsafe { address_start() }
}

pub fn has_address() -> bool {
    let (mut address, mut prefix) = ([0; 4], 0);
    // SAFETY: C fills them in, and does not keep the pointers
    unsafe { system_get_address(address.as_mut_ptr(), &mut prefix) };
    address != [0; 4]
}
