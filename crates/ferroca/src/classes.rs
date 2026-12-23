//! AES70's control classes, named without their `Oca`.
//!
//! A class holds its own properties, methods and events, and derefs to the class it derives
//! from, so an inherited property reads as its own: `gain.label`.
//!
//! A method that nothing implements answers `NotImplemented`. The library implements those
//! that only concern the tree, such as `GetPath`; a device implements any other with
//! [`Operation::on_call`].

pub use crate::object::Root;
use crate::slots::{Bounded, EventSource, Operation, Property};
use crate::types::*;
use alloc::{collections::BTreeMap, string::String, vec::Vec};

include!("generated/classes.rs");
