//! Device-side AES70 (OCA).
//!
//! A [`Device`] is a tree of objects that controllers read, set and subscribe to over
//! OCP.1. Make the objects from [`classes`], say what setting them does, add them, and
//! serve:
//!
//! ```
//! use ferroca::{Device, classes::Gain};
//!
//! let device = Device::new();
//! let gain = Gain::new("Main Gain");
//! gain.gain.set_range(-80.0, 10.0);
//! gain.gain.on_set(|db| async move {
//!     // tell the hardware; the controller is answered once this is done
//!     Ok(db)
//! });
//! let gain = device.add(&device.root(), gain)?;
//! // the device may change it too, and subscribers are told
//! gain.gain.set(-6.0);
//! # Ok::<(), ferroca::AddError>(())
//! ```
//!
//! Everything runs on one thread and nothing is spawned: a device is served by the futures
//! that `serve` returns, which are not `Send`.
#![no_std]
#![allow(async_fn_in_trait)] // futures here are deliberately not Send

extern crate alloc;
#[cfg(any(feature = "mdns", feature = "tokio"))]
extern crate std;

#[macro_use]
mod macros;

mod access;
pub mod aes67;
mod behaviour;
pub mod classes;
mod cm4;
mod counters;
mod device;
#[cfg(feature = "nmos")]
mod local;
mod media_clock;
pub mod milan;
pub mod net;
#[cfg(feature = "nmos")]
pub mod nmos;
mod object;
mod sdp;
mod session;
mod slots;
mod sync;
pub mod types;
pub mod wire;

pub use access::Request;
pub use device::{AddError, Config, Device};
pub use object::{Access, Action, Class, Object, Slot, SlotRef};
pub use session::{Clock, Datagrams, ServeError};
pub use slots::{Bounded, EventSource, Limits, Operation, Property, Reply};
pub use types::Status;

#[doc(hidden)]
pub mod export {
    pub use alloc::{rc::Rc, string::String};
    pub use core::any::{Any, TypeId};
}
