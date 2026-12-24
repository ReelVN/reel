use std::{
    cmp::Ordering as NumericOrder,
    sync::atomic::{AtomicU32, Ordering},
};

/// Process-local, never reused. A restored session allocates a new heap identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct HeapId(pub(crate) u32);

// Allocate ids 1..u32::MAX-1, then fail permanently before any wrap/reuse.
static NEXT_HEAP: AtomicU32 = AtomicU32::new(1);

fn fresh_id(next: &AtomicU32) -> Option<HeapId> {
    next.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .ok()
        .map(HeapId)
}

impl HeapId {
    pub(crate) fn fresh() -> Option<Self> {
        fresh_id(&NEXT_HEAP)
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SessionEpoch(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ValueTag {
    Null,
    Bool,
    Int,
    Float,
    Object,
}

/// A heap-local Aside value. A copy does not keep its referent alive.
/// Export object identities through a RootHandle before crossing sessions.
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub struct Value(u64);

// The quiet NaN with subtag zero is the only float NaN. All constructors
// canonicalize it before any of the other positive quiet NaNs can be tags.
const NAN: u64 = 0x7ff8_0000_0000_0000;
const NULL: u64 = 0x7ff9_0000_0000_0000;
const BOOL: u64 = 0x7ffa_0000_0000_0000;
const INT: u64 = 0x7ffb_0000_0000_0000;
const OBJECT: u64 = 0x7ffc_0000_0000_0000;
const BIG_INT: u64 = 0x7ffd_0000_0000_0000;
const DATA: u64 = (1 << 48) - 1;

impl Value {
    /// The Aside null value.
    pub const NULL: Self = Self(NULL);
    pub(crate) const UNINIT: Self = Self(NULL | 1);

    #[inline]
    pub(crate) const fn is_uninit(self) -> bool {
        self.0 == Self::UNINIT.0
    }

    /// Encode a boolean.
    pub const fn bool(value: bool) -> Self {
        Self(BOOL | value as u64)
    }

    /// Encode an integer known to fit in 48 signed bits.
    /// Panics outside that range. Use [Heap::int](crate::Heap::int) for general input.
    #[inline]
    pub const fn int(value: i64) -> Self {
        match Self::try_int(value) {
            Some(v) => v,
            None => panic!("use Heap::int for full-width integers"),
        }
    }

    /// Encode an immediate signed 48-bit integer if it fits.
    #[inline]
    pub const fn try_int(value: i64) -> Option<Self> {
        if value << 16 >> 16 == value {
            Some(Self(INT | (value as u64 & DATA)))
        } else {
            None
        }
    }

    /// Encode a float, preserving signed zero and canonicalizing all NaNs.
    #[inline]
    pub const fn float(value: f64) -> Self {
        Self(if value.is_nan() { NAN } else { value.to_bits() })
    }

    /// The script-visible tag, independent of integer storage.
    #[inline]
    pub const fn tag(self) -> ValueTag {
        match self.0 & !DATA {
            NULL => ValueTag::Null,
            BOOL => ValueTag::Bool,
            INT | BIG_INT => ValueTag::Int,
            OBJECT => ValueTag::Object,
            _ => ValueTag::Float,
        }
    }

    /// Decode a boolean.
    #[inline]
    pub const fn as_bool(self) -> Option<bool> {
        if self.0 & !DATA == BOOL {
            Some(self.0 & 1 != 0)
        } else {
            None
        }
    }

    /// Read an immediate integer. Use [Heap::as_int](crate::Heap::as_int)
    /// to accept the full range of Aside integers.
    #[inline]
    pub const fn as_int(self) -> Option<i64> {
        if self.0 & !DATA == INT {
            Some((self.0 << 16) as i64 >> 16)
        } else {
            None
        }
    }

    /// Decode an IEEE float.
    #[inline]
    pub const fn as_float(self) -> Option<f64> {
        if matches!(self.tag(), ValueTag::Float) {
            Some(f64::from_bits(self.0))
        } else {
            None
        }
    }

    /// Compare storage identity. Aside equality also observes numeric and object semantics.
    #[inline]
    pub const fn same_bits(self, other: Self) -> bool {
        self.0 == other.0
    }

    #[inline]
    pub(crate) const fn object(key: u64) -> Self {
        debug_assert!(key <= DATA);
        Self(OBJECT | key)
    }

    #[inline]
    pub(crate) const fn big_int(key: u64) -> Self {
        debug_assert!(key <= DATA);
        Self(BIG_INT | key)
    }

    #[inline]
    pub(crate) const fn is_boxed_int(self) -> bool {
        self.0 & !DATA == BIG_INT
    }

    #[inline]
    pub(crate) const fn object_key(self) -> Option<u64> {
        if self.0 & !DATA == OBJECT {
            Some(self.0 & DATA)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) const fn reference(self) -> Option<u64> {
        if matches!(self.0 & !DATA, OBJECT | BIG_INT) {
            Some(self.0 & DATA)
        } else {
            None
        }
    }
}

pub(crate) enum Number {
    Int(i64),
    Float(f64),
}

impl Number {
    pub(crate) fn compare(self, other: Self) -> Option<NumericOrder> {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Some(a.cmp(&b)),
            (Self::Int(a), Self::Float(b)) => compare_int_float(a, b),
            (Self::Float(a), Self::Int(b)) => compare_int_float(b, a).map(NumericOrder::reverse),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(&b),
        }
    }
}

impl crate::Heap {
    /// Return a full-width signed integer, allocating only outside the immediate range.
    #[inline]
    pub fn int(&mut self, value: i64) -> Result<Value, crate::HeapError> {
        if let Some(v) = Value::try_int(value) {
            return Ok(v);
        }
        self.box_int(value)
    }

    #[cold]
    fn box_int(&mut self, value: i64) -> Result<Value, crate::HeapError> {
        self.ensure_object_slot()?;
        Ok(self.allocate(
            crate::ObjectKind::BigInt,
            crate::payload::Payload::BigInt(value),
            None,
            0,
        ))
    }

    /// Read an immediate or boxed integer from this heap.
    #[inline]
    pub fn as_int(&self, value: Value) -> Option<i64> {
        if value.is_boxed_int() {
            self.read_box(value)
        } else {
            value.as_int()
        }
    }

    #[cold]
    fn read_box(&self, value: Value) -> Option<i64> {
        match self.object(self.key(value).ok()?).ok()?.payload {
            crate::payload::Payload::BigInt(v) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn number(&self, v: Value) -> Option<Number> {
        if let Some(f) = v.as_float() {
            Some(Number::Float(f))
        } else {
            self.as_int(v).map(Number::Int)
        }
    }

    /// Compare stored values for change detection. Equal integers share a value
    /// even across boxes. Signed zero and object identity remain observable.
    #[inline]
    pub fn same_value(&self, a: Value, b: Value) -> bool {
        a.same_bits(b)
            || (a.is_boxed_int()
                && b.is_boxed_int()
                && self.as_int(a).is_some_and(|x| self.as_int(b) == Some(x)))
    }

    /// Convert either numeric tag to a floating-point input.
    #[inline]
    pub fn as_number(&self, value: Value) -> Option<f64> {
        value
            .as_float()
            .or_else(|| self.as_int(value).map(|v| v as f64))
    }

    /// Compare numbers exactly as Aside does. NaN and non-numeric values are unordered.
    #[inline]
    pub fn numeric_cmp(&self, a: Value, b: Value) -> Option<NumericOrder> {
        self.number(a)?.compare(self.number(b)?)
    }
}

// Compare the integer parts before inspecting any fractional tail.
fn compare_int_float(integer: i64, float: f64) -> Option<NumericOrder> {
    if float.is_nan() {
        return None;
    }
    if float >= 9223372036854775808.0 {
        return Some(NumericOrder::Less);
    }
    if float < -9223372036854775808.0 {
        return Some(NumericOrder::Greater);
    }
    match integer.cmp(&(float as i64)) {
        NumericOrder::Equal => (integer as f64).partial_cmp(&float),
        other => Some(other),
    }
}

// References in an exact snapshot are keys in the source image. Rebase
// them through SnapshotMap before making them visible in the target heap.
impl serde::Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(self.0)
    }
}
impl<'de> serde::Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let bits = <u64 as serde::Deserialize>::deserialize(d)?;
        let valid = match bits & !DATA {
            NULL | BOOL => bits & DATA <= 1,
            INT => true,
            OBJECT | BIG_INT => crate::slots::heap_key(bits & DATA).is_some(),
            _ => bits == NAN || !f64::from_bits(bits).is_nan(),
        };
        if valid {
            Ok(Self(bits))
        } else {
            Err(serde::de::Error::custom("invalid snapshot value"))
        }
    }
}

/// Host-side scoped handle. Long-term retention still requires a RootToken.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RootHandle {
    pub heap: HeapId,
    pub epoch: SessionEpoch,
    pub key: u64,
    pub(crate) _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl serde::Serialize for RootHandle {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.key, s)
    }
}
impl<'de> serde::Deserialize<'de> for RootHandle {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let key = <u64 as serde::Deserialize>::deserialize(d)?;
        if crate::slots::heap_key(key).is_none() {
            return Err(serde::de::Error::custom("invalid snapshot handle"));
        }
        Ok(Self {
            heap: HeapId(0),
            epoch: SessionEpoch(0),
            key,
            _thread: std::marker::PhantomData,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct WeakHandle(pub(crate) RootHandle);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heap_identity_exhaustion_never_wraps() {
        let counter = AtomicU32::new(u32::MAX - 1);
        assert_eq!(fresh_id(&counter).unwrap().get(), u32::MAX - 1);
        assert!(fresh_id(&counter).is_none());
        assert!(fresh_id(&counter).is_none());
        assert_eq!(counter.load(Ordering::Relaxed), u32::MAX);
    }
}
