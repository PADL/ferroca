//! AES70's datatypes, named without their `Oca`.
//!
//! The numbers, strings and containers are Rust's own: `OcaBlob` is `Vec<u8>`, `OcaMap` is
//! `BTreeMap` and `OcaMultiMap` is `Vec<(K, V)>`.
#![allow(non_camel_case_types)] // some of the model's names are clearest with their underscores

pub use crate::wire::{Array2D, Bitstring, ClassID, List32, LongBlob, Variant};
use crate::wire::{Encode, Result};
#[doc(hidden)]
pub use alloc::vec::Vec;
use alloc::{collections::BTreeMap, string::String};
use core::fmt;

include!("generated/types.rs");

// The 2024 model leaves these to the adaptations: they are the 2023 model's.

pub type IP4Address = String;

pub type IP4AddressAndPrefix = String;

enumeration! {
    pub enum IP4AutoconfigMode: u8 {
        #[default]
        None = 0,
        DHCP = 1,
        DHCP_LINKLOCAL = 2,
        LINKLOCAL = 3,
    }
}

record! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
    pub struct IP4Gateway {
        pub destination_prefix: IP4AddressAndPrefix,
        pub gateway_address: IP4Address,
        pub metric: u16,
    }
}

record! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
    pub struct IP4NetworkSettings {
        pub address_and_prefix: IP4AddressAndPrefix,
        pub autoconfig_mode: IP4AutoconfigMode,
        pub dhcp_server_address: IP4Address,
        pub default_gateway_address: IP4Address,
        pub additional_gateways: Vec<IP4Gateway>,
        pub dns_server_addresses: Vec<IP4Address>,
        pub additional_parameters: ParameterRecord,
    }
}

pub type IP6Address = String;

pub type IP6AddressAndPrefix = String;

enumeration! {
    pub enum IP6AutoconfigMode: u8 {
        #[default]
        NONE = 0,
        SLAAC = 1,
        DHCP_STATELESS = 2,
        DHCP_STATEFUL = 3,
    }
}

record! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
    pub struct IP6Gateway {
        pub destination_prefix: IP6AddressAndPrefix,
        pub gateway_address: IP6Address,
        pub metric: u16,
    }
}

record! {
    #[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
    pub struct IP6NetworkSettings {
        pub address_and_prefix: IP6AddressAndPrefix,
        pub autoconfig_mode: IP6AutoconfigMode,
        pub link_local_address: IP6Address,
        pub dhcp_server_address: IP6Address,
        pub default_gateway_address: IP6Address,
        pub additional_gateways: Vec<IP6Gateway>,
        pub dns_server_addresses: Vec<IP6Address>,
        pub additional_parameters: ParameterRecord,
    }
}

/// In hexadecimal, without the reserved byte, as DNS-SD has it.
impl fmt::Display for ModelGUID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = self.mfr_code.iter().chain(&self.model_code);
        bytes.try_for_each(|byte| write!(f, "{byte:02X}"))
    }
}

/// An object that a search of a block found. It holds, and is encoded as, only what the
/// search's [`ActionObjectSearchResultFlags`] asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionObjectSearchResult {
    pub ono: Option<ONo>,
    pub class_identification: Option<ClassIdentification>,
    pub container_path: Option<ONoPath>,
    pub role: Option<String>,
    pub label: Option<String>,
}

impl Encode for ActionObjectSearchResult {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        fn encode_some(value: &Option<impl Encode>, out: &mut Vec<u8>) -> Result<()> {
            value.as_ref().map_or(Ok(()), |value| value.encode(out))
        }
        encode_some(&self.ono, out)?;
        encode_some(&self.class_identification, out)?;
        encode_some(&self.container_path, out)?;
        encode_some(&self.role, out)?;
        encode_some(&self.label, out)
    }
}

macro_rules! element_ids {
    ($($name:ident $index:ident)*) => {$(
        impl $name {
            /// The element `index` of the class that is `level` deep in the class tree.
            pub const fn new(level: u16, index: u16) -> Self {
                Self { def_level: level, $index: index }
            }
        }
        impl core::fmt::Display for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "{}.{}", self.def_level, self.$index)
            }
        }
    )*};
}
element_ids!(MethodID method_index PropertyID property_index EventID event_index);

impl core::fmt::Display for Status {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self, f)
    }
}

impl core::error::Error for Status {}

impl From<core::convert::Infallible> for Status {
    fn from(never: core::convert::Infallible) -> Self {
        match never {}
    }
}
