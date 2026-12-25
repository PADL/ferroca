//! The base types' encodings (AES70-3 Table 2).

use super::{Decode, Encode, Reader, Result, WireError};
use alloc::{borrow::Cow, collections::BTreeMap, string::String, vec::Vec};
use core::fmt;

macro_rules! numbers {
    ($($ty:ty)*) => {$(
        impl Encode for $ty {
            fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
                out.extend_from_slice(&self.to_be_bytes());
                Ok(())
            }
        }
        impl Decode for $ty {
            fn decode(reader: &mut Reader<'_>) -> Result<Self> {
                reader.array().map(Self::from_be_bytes)
            }
        }
    )*};
}
numbers!(i8 i16 i32 i64 u16 u32 u64 f32 f64);

// u8 is apart only so that the lists and arrays of it below read naturally
impl Encode for u8 {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        out.push(*self);
        Ok(())
    }
}

impl Decode for u8 {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        reader.array().map(|[byte]| byte)
    }
}

impl Encode for bool {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        u8::from(*self).encode(out)
    }
}

impl Decode for bool {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        Ok(u8::decode(reader)? != 0)
    }
}

fn encode_count(count: usize, out: &mut Vec<u8>) -> Result<()> {
    u16::try_from(count)
        .map_err(|_| WireError::TooLong)?
        .encode(out)
}

impl Encode for str {
    /// The count is of code points, not of bytes.
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        encode_count(self.chars().count(), out)?;
        out.extend_from_slice(self.as_bytes());
        Ok(())
    }
}

impl Encode for String {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        self.as_str().encode(out)
    }
}

impl Decode for String {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let count = usize::from(u16::decode(reader)?);
        let mut ahead = reader.clone();
        for _ in 0..count {
            let continuation = match ahead.array()? {
                [0x00..=0x7f] => 0,
                [0xc2..=0xdf] => 1,
                [0xe0..=0xef] => 2,
                [0xf0..=0xf4] => 3,
                _ => return Err(WireError::Invalid),
            };
            ahead.take(continuation)?;
        }
        let bytes = reader.take(reader.remaining() - ahead.remaining())?;
        core::str::from_utf8(bytes)
            .map(Into::into)
            .map_err(|_| WireError::Invalid)
    }
}

impl<T: Encode> Encode for [T] {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        encode_count(self.len(), out)?;
        self.iter().try_for_each(|item| item.encode(out))
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        self.as_slice().encode(out)
    }
}

impl<T: Decode> Decode for Vec<T> {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let count = usize::from(u16::decode(reader)?);
        decode_items(reader, count)
    }
}

fn decode_items<T: Decode>(reader: &mut Reader<'_>, count: usize) -> Result<Vec<T>> {
    // a count is not to be believed until the items have been seen
    let mut items = Vec::with_capacity(count.min(reader.remaining()).min(64));
    for _ in 0..count {
        items.push(T::decode(reader)?);
    }
    Ok(items)
}

/// A fixed number of items, with no count.
impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        self.iter().try_for_each(|item| item.encode(out))
    }
}

impl<T: Decode + Default + Copy, const N: usize> Decode for [T; N] {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let mut items = [T::default(); N];
        for item in &mut items {
            *item = T::decode(reader)?;
        }
        Ok(items)
    }
}

impl<K: Encode, V: Encode> Encode for BTreeMap<K, V> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        encode_count(self.len(), out)?;
        self.iter().try_for_each(|(key, value)| {
            key.encode(out)?;
            value.encode(out)
        })
    }
}

impl<K: Decode + Ord, V: Decode> Decode for BTreeMap<K, V> {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let count = u16::decode(reader)?;
        let mut map = BTreeMap::new();
        for _ in 0..count {
            if map.insert(K::decode(reader)?, V::decode(reader)?).is_some() {
                return Err(WireError::Invalid);
            }
        }
        Ok(map)
    }
}

impl<T: Encode + ?Sized> Encode for &T {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        (**self).encode(out)
    }
}

macro_rules! tuples {
    ($(($($name:ident)*))*) => {$(
        /// One value after another: a method's parameters, or a multimap's item.
        impl<$($name: Encode),*> Encode for ($($name,)*) {
            #[allow(non_snake_case, unused_variables)]
            fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
                let ($($name,)*) = self;
                $($name.encode(out)?;)*
                Ok(())
            }
        }
        impl<$($name: Decode),*> Decode for ($($name,)*) {
            #[allow(unused_variables)]
            fn decode(reader: &mut Reader<'_>) -> Result<Self> {
                Ok(($($name::decode(reader)?,)*))
            }
        }
    )*};
}
tuples! {
    () (A B) (A B C) (A B C D) (A B C D E) (A B C D E F) (A B C D E F G) (A B C D E F G H)
    (A B C D E F G H I) (A B C D E F G H I J) (A B C D E F G H I J K) (A B C D E F G H I J K L)
    (A B C D E F G H I J K L M)
}

/// Bytes with a 32-bit count, where a blob, `Vec<u8>`, has a 16-bit one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LongBlob(pub Vec<u8>);

impl Encode for LongBlob {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        u32::try_from(self.0.len())
            .map_err(|_| WireError::TooLong)?
            .encode(out)?;
        out.extend_from_slice(&self.0);
        Ok(())
    }
}

impl Decode for LongBlob {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let count = u32::decode(reader)?;
        Ok(Self(
            reader
                .take(usize::try_from(count).map_err(|_| WireError::Truncated)?)?
                .into(),
        ))
    }
}

/// Items with a 32-bit count, where a list, `Vec<T>`, has a 16-bit one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List32<T>(pub Vec<T>);

impl<T: Encode> Encode for List32<T> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        u32::try_from(self.0.len())
            .map_err(|_| WireError::TooLong)?
            .encode(out)?;
        self.0.iter().try_for_each(|item| item.encode(out))
    }
}

impl<T: Decode> Decode for List32<T> {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let count = usize::try_from(u32::decode(reader)?).map_err(|_| WireError::Truncated)?;
        decode_items(reader, count).map(Self)
    }
}

/// A grid, encoded as its numbers of columns and rows and then its items, a row at a time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Array2D<T> {
    columns: u16,
    rows: u16,
    items: Vec<T>,
}

impl<T> Array2D<T> {
    /// Makes one of the items, a row at a time, or nothing if they do not fill it exactly.
    pub fn new(columns: u16, rows: u16, items: Vec<T>) -> Option<Self> {
        (items.len() == usize::from(columns) * usize::from(rows)).then_some(Self {
            columns,
            rows,
            items,
        })
    }

    pub fn columns(&self) -> u16 {
        self.columns
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// A row at a time.
    pub fn items(&self) -> &[T] {
        &self.items
    }

    pub fn get(&self, column: u16, row: u16) -> Option<&T> {
        let index = usize::from(row) * usize::from(self.columns) + usize::from(column);
        self.items.get(index).filter(|_| column < self.columns)
    }
}

impl<T: Encode> Encode for Array2D<T> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        (self.columns, self.rows).encode(out)?;
        self.items.iter().try_for_each(|item| item.encode(out))
    }
}

impl<T: Decode> Decode for Array2D<T> {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let (columns, rows) = Decode::decode(reader)?;
        let count = usize::from(columns) * usize::from(rows);
        Ok(Self {
            columns,
            rows,
            items: decode_items(reader, count)?,
        })
    }
}

/// A string of bits, the first of them the most significant bit of the first byte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bitstring {
    len: u16,
    bytes: Vec<u8>,
}

impl Bitstring {
    /// `len` bits, all clear.
    pub fn new(len: u16) -> Self {
        Self {
            len,
            bytes: alloc::vec![0; usize::from(len).div_ceil(8)],
        }
    }

    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u16 {
        self.len
    }

    pub fn get(&self, index: u16) -> Option<bool> {
        (index < self.len).then(|| self.bytes[usize::from(index / 8)] & (0x80 >> (index % 8)) != 0)
    }

    /// Sets a bit, returning whether there is such a bit.
    pub fn set(&mut self, index: u16, value: bool) -> bool {
        if index >= self.len {
            return false;
        }
        let (byte, mask) = (&mut self.bytes[usize::from(index / 8)], 0x80 >> (index % 8));
        if value {
            *byte |= mask
        } else {
            *byte &= !mask
        }
        true
    }
}

impl Encode for Bitstring {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        self.len.encode(out)?;
        out.extend_from_slice(&self.bytes);
        Ok(())
    }
}

impl Decode for Bitstring {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let len = u16::decode(reader)?;
        Ok(Self {
            len,
            bytes: reader.take(usize::from(len).div_ceil(8))?.into(),
        })
    }
}

/// A value of either of two types, told apart by a selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Variant<A, B> {
    First(A),
    Second(B),
}

impl<A: Default, B> Default for Variant<A, B> {
    fn default() -> Self {
        Self::First(A::default())
    }
}

impl<A: Encode, B: Encode> Encode for Variant<A, B> {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Self::First(value) => (0u16, value).encode(out),
            Self::Second(value) => (1u16, value).encode(out),
        }
    }
}

impl<A: Decode, B: Decode> Decode for Variant<A, B> {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        match u16::decode(reader)? {
            0 => A::decode(reader).map(Self::First),
            1 => B::decode(reader).map(Self::Second),
            _ => Err(WireError::Invalid),
        }
    }
}

/// A class's place in the class tree: `1.1.1.5` for a gain. Owned or `'static`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ClassID(Cow<'static, [u16]>);

impl ClassID {
    pub const fn new(fields: &'static [u16]) -> Self {
        Self(Cow::Borrowed(fields))
    }

    pub fn fields(&self) -> &[u16] {
        &self.0
    }

    /// How deep in the class tree the class is, which its own elements are numbered at. The
    /// three fields that say whose a vendor's class is are not a level each.
    pub const fn level(&self) -> u16 {
        let fields = match &self.0 {
            Cow::Borrowed(fields) => fields,
            Cow::Owned(fields) => fields.as_slice(),
        };
        let (mut level, mut index) = (0, 0);
        while index < fields.len() {
            if fields[index] == 0xffff {
                index += 3;
            } else {
                level += 1;
                index += 1;
            }
        }
        level
    }

    /// Whether this is `ancestor`, or a class derived from it.
    pub fn is_a(&self, ancestor: &ClassID) -> bool {
        self.0.starts_with(&ancestor.0)
    }
}

impl fmt::Display for ClassID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, field) in self.0.iter().enumerate() {
            write!(f, "{}{field}", if index == 0 { "" } else { "." })?;
        }
        Ok(())
    }
}

impl fmt::Debug for ClassID {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Encode for ClassID {
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        (*self.0).encode(out)
    }
}

impl Decode for ClassID {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        Vec::decode(reader).map(|fields| Self(Cow::Owned(fields)))
    }
}
