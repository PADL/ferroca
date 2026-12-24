//! What the generated code is written in, and a vendor's own classes and datatypes can be.

/// Declares a struct encoded as its fields, one after another.
#[macro_export]
macro_rules! record {
    ($(#[$meta:meta])* pub struct $name:ident $(<$generic:ident>)? { $(pub $field:ident: $ty:ty,)* }) => {
        $(#[$meta])*
        pub struct $name $(<$generic>)? { $(pub $field: $ty,)* }

        impl $(<$generic: $crate::wire::Encode>)? $crate::wire::Encode for $name $(<$generic>)? {
            #[allow(unused_variables)]
            fn encode(&self, out: &mut $crate::types::Vec<u8>) -> $crate::wire::Result<()> {
                $($crate::wire::Encode::encode(&self.$field, out)?;)*
                Ok(())
            }
        }

        impl $(<$generic: $crate::wire::Decode>)? $crate::wire::Decode for $name $(<$generic>)? {
            #[allow(unused_variables)]
            fn decode(reader: &mut $crate::wire::Reader<'_>) -> $crate::wire::Result<Self> {
                Ok(Self { $($field: $crate::wire::Decode::decode(reader)?,)* })
            }
        }
    };
}

/// Declares an enumeration. One that vendors may add to has a `Vendor` variant for their
/// values; any other value is refused.
#[macro_export]
macro_rules! enumeration {
    (
        $(#[$meta:meta])*
        pub enum $name:ident: $repr:ident { $($(#[$item_meta:meta])* $item:ident = $value:literal,)* }
        $(vendor from $base:literal)?
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $($(#[$item_meta])* $item,)*
            $(#[doc = concat!("A vendor's own value, ", $base, " or above.")] Vendor($repr),)?
        }

        impl $name {
            pub const fn value(self) -> $repr {
                match self {
                    $(Self::$item => $value,)*
                    $(Self::Vendor(value) => { let _ = $base; value })?
                }
            }
        }

        impl $crate::wire::Encode for $name {
            fn encode(&self, out: &mut $crate::types::Vec<u8>) -> $crate::wire::Result<()> {
                $crate::wire::Encode::encode(&self.value(), out)
            }
        }

        impl $crate::wire::Decode for $name {
            fn decode(reader: &mut $crate::wire::Reader<'_>) -> $crate::wire::Result<Self> {
                match <$repr as $crate::wire::Decode>::decode(reader)? {
                    $($value => Ok(Self::$item),)*
                    $(value @ $base.. => Ok(Self::Vendor(value)),)?
                    #[allow(unreachable_patterns)]
                    _ => Err($crate::wire::WireError::Invalid),
                }
            }
        }
    };
}

/// Declares a set of flags.
#[macro_export]
macro_rules! flags {
    ($(#[$meta:meta])* pub struct $name:ident: $repr:ident { $($flag:ident = $value:literal;)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub $repr);

        impl $name {
            $(pub const $flag: Self = Self($value);)*

            pub const fn contains(self, flags: Self) -> bool {
                self.0 & flags.0 == flags.0
            }
        }

        impl core::ops::BitOr for $name {
            type Output = Self;
            fn bitor(self, other: Self) -> Self {
                Self(self.0 | other.0)
            }
        }

        impl $crate::wire::Encode for $name {
            fn encode(&self, out: &mut $crate::types::Vec<u8>) -> $crate::wire::Result<()> {
                $crate::wire::Encode::encode(&self.0, out)
            }
        }

        impl $crate::wire::Decode for $name {
            fn decode(reader: &mut $crate::wire::Reader<'_>) -> $crate::wire::Result<Self> {
                $crate::wire::Decode::decode(reader).map(Self)
            }
        }
    };
}

/// Declares a control class: a vendor's own is written as the standard ones are.
///
/// ```
/// use ferroca::{Bounded, Operation, Property, classes::Actuator, oca_class};
///
/// oca_class! {
///     /// A dimmer. 0xffff, 0 and 0xabc are how a class ID says whose the class is.
///     pub struct Dimmer: Actuator {
///         class "ExampleDimmer", 1, [1, 1, 1, 0xffff, 0, 0xabc, 1];
///         property level: Bounded<f32> = 1, get 1, set 2;
///         property fitting: Property<String> = 2, get 3;
///         /// Takes the time to do it in; returns nothing.
///         write fade: Operation<f32, (), 1, 0> = 4;
///     }
/// }
/// let dimmer = Dimmer::new("House Lights");
/// assert_eq!(dimmer.level.id().to_string(), "4.1");
/// ```
///
/// Elements are numbered at the class's own level: 4 here, whose it is not counting as one.
/// `read` and `write` say which locks keep other controllers from calling a method. An `Operation`'s numbers
/// are how many parameters it takes and returns.
#[macro_export]
macro_rules! oca_class {
    (
        $(#[$meta:meta])*
        pub struct $name:ident: $parent:ident {
            class $class:literal, $version:literal, [$($id:literal),*];
            $($(#[$item_meta:meta])* $kind:ident $item:ident: $ty:ty = $index:literal $(, get $get:literal)? $(, set $set:literal)? $(, initially $initial:expr)?;)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug)]
        pub struct $name {
            base: $parent,
            $($(#[$item_meta])* pub $item: $ty,)*
        }

        impl $name {
            pub const CLASS: &'static $crate::Class = &$crate::Class {
                name: $class,
                version: $version,
                id: $crate::types::ClassID::new(&[$($id),*]),
            };

            /// Makes one whose role is what it is to its container, such as "Main Gain".
            pub fn new(role: impl Into<$crate::export::String>) -> Self {
                Self::from(<$parent>::new(role))
            }
        }

        impl From<$parent> for $name {
            #[allow(unused_variables, dead_code)] // a class may add nothing to its parent's
            fn from(base: $parent) -> Self {
                const LEVEL: u16 = $name::CLASS.id.level();
                let emitter = $crate::Object::root(&base).emitter();
                let new = Self { $($item: <$ty>::new(emitter, LEVEL, $index),)* base };
                $($(new.$item.set($initial);)?)*
                new
            }
        }

        impl core::ops::Deref for $name {
            type Target = $parent;
            fn deref(&self) -> &$parent {
                &self.base
            }
        }

        impl $crate::Object for $name {
            fn class(&self) -> &'static $crate::Class {
                Self::CLASS
            }

            fn root(&self) -> &$crate::classes::Root {
                $crate::Object::root(&self.base)
            }

            fn slot(&self, level: u16, index: u16) -> Option<$crate::SlotRef<'_>> {
                const LEVEL: u16 = $name::CLASS.id.level();
                if level != LEVEL {
                    return $crate::Object::slot(&self.base, level, index);
                }
                $($crate::oca_class!(@slot self, index, $kind $item $index $($get)?; $($set)?);)*
                None
            }

            fn view(&self, class: $crate::export::TypeId) -> Option<&dyn $crate::export::Any> {
                if class == $crate::export::TypeId::of::<Self>() {
                    Some(self)
                } else {
                    $crate::Object::view(&self.base, class)
                }
            }
        }
    };

    (@slot $self:ident, $wanted:ident, property $item:ident $index:literal $($get:literal)?; $($set:literal)?) => {
        $(if $wanted == $get {
            return Some($crate::SlotRef { slot: &$self.$item, action: $crate::Action::Get });
        })?
        $(if $wanted == $set {
            return Some($crate::SlotRef { slot: &$self.$item, action: $crate::Action::Set });
        })?
    };
    (@slot $self:ident, $wanted:ident, read $item:ident $index:literal;) => {
        if $wanted == $index {
            return Some($crate::SlotRef { slot: &$self.$item, action: $crate::Action::Call($crate::Access::Read) });
        }
    };
    (@slot $self:ident, $wanted:ident, write $item:ident $index:literal;) => {
        if $wanted == $index {
            return Some($crate::SlotRef { slot: &$self.$item, action: $crate::Action::Call($crate::Access::Write) });
        }
    };
    (@slot $self:ident, $wanted:ident, event $item:ident $index:literal;) => {};
}
