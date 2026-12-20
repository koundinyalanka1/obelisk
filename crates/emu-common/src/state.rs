//! Little-endian save-state fields. Device records only traverse guest state.
//! Arrays and slices carry no wire length: the console fixes their capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidState;

pub type Result<T = ()> = core::result::Result<T, InvalidState>;

pub enum Stream<'a> {
    Write(&'a mut [u8]),
    Read(&'a [u8]),
}

impl Stream<'_> {
    pub fn reading(&self) -> bool {
        matches!(self, Self::Read(_))
    }

    pub fn remaining(&self) -> usize {
        match self {
            Self::Read(bytes) => bytes.len(),
            Self::Write(bytes) => bytes.len(),
        }
    }

    pub fn bytes(&mut self, value: &mut [u8]) -> Result {
        match self {
            Self::Write(bytes) => bytes
                .split_off_mut(..value.len())
                .ok_or(InvalidState)?
                .copy_from_slice(value),
            Self::Read(bytes) => {
                value.copy_from_slice(bytes.split_off(..value.len()).ok_or(InvalidState)?)
            }
        }
        Ok(())
    }

    pub fn words(&mut self, values: &mut [u16]) -> Result {
        #[cfg(target_endian = "little")]
        {
            // Every u16 bit pattern is valid and u8 has no alignment requirement.
            let len = core::mem::size_of_val(values);
            self.bytes(unsafe { core::slice::from_raw_parts_mut(values.as_mut_ptr().cast(), len) })
        }
        #[cfg(target_endian = "big")]
        values.state(self)
    }

    pub fn option<T: State>(&mut self, value: &mut Option<T>, seed: impl FnOnce() -> T) -> Result {
        let mut present = value.is_some();
        present.state(self)?;
        if present {
            value.get_or_insert_with(seed).state(self)
        } else {
            *value = None;
            Ok(())
        }
    }

    /// A disc mount or card allocation is owned by the current session.
    pub fn existing<T: State>(&mut self, value: Option<&mut T>) -> Result {
        let present = value.is_some();
        let mut stored = present;
        stored.state(self)?;
        if stored != present {
            return Err(InvalidState);
        }
        if let Some(inner) = value {
            inner.state(self)?;
        }
        Ok(())
    }
}

pub trait State {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result;
}

macro_rules! integers {
    ($($ty:ty),+) => {$(
        impl State for $ty {
            fn state(&mut self, stream: &mut Stream<'_>) -> Result {
                let mut bytes = self.to_le_bytes();
                stream.bytes(&mut bytes)?;
                if stream.reading() { *self = Self::from_le_bytes(bytes); }
                Ok(())
            }
        }
    )+};
}
integers!(u8, u16, u32, u64, u128, i8, i16, i32, i64);

impl State for usize {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        let mut value = *self as u64;
        value.state(stream)?;
        *self = usize::try_from(value).map_err(|_| InvalidState)?;
        Ok(())
    }
}

impl State for bool {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        let mut value = u8::from(*self);
        value.state(stream)?;
        *self = match value {
            0 => false,
            1 => true,
            _ => return Err(InvalidState),
        };
        Ok(())
    }
}

impl<T: State> State for [T] {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        for x in self {
            x.state(stream)?;
        }
        Ok(())
    }
}
impl<T: State, const N: usize> State for [T; N] {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        self.as_mut_slice().state(stream)
    }
}
impl<T: State + Default> State for Option<T> {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        stream.option(self, T::default)
    }
}
impl<A: State, B: State> State for (A, B) {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        self.0.state(stream)?;
        self.1.state(stream)
    }
}

impl<const SIZE: usize> State for crate::PageRam<SIZE> {
    fn state(&mut self, stream: &mut Stream<'_>) -> Result {
        stream.bytes(self.as_mut_slice())
    }
}

/// Field order is part of the state format. A changed order requires a version bump.
#[macro_export]
macro_rules! state_fields {
    ($ty:ty, $($field:tt),+ $(,)? $(; |$this:ident| $valid:expr)?) => {
        impl $crate::state::State for $ty {
            fn state(&mut self, stream: &mut $crate::state::Stream<'_>) -> $crate::state::Result {
                $(self.$field.state(stream)?;)+
                $(if stream.reading() {
                    let $this = &*self;
                    if !($valid) { return Err($crate::state::InvalidState); }
                })?
                Ok(())
            }
        }
    };
}

/// Each variant has an explicit wire tag. Seed tuple or named payloads only on load.
#[macro_export]
macro_rules! state_enum {
    ($ty:ty, $($n:literal => $v:ident $(($item:ident))? $({$($named:ident),+})?),+ $(,)?) => {
        impl $crate::state::State for $ty {
            fn state(&mut self, stream: &mut $crate::state::Stream<'_>) -> $crate::state::Result {
                let mut tag: u8 = match self {
                    $(Self::$v $(($item))? $({$($named),+})? => {
                        $(let _ = $item;)? $($(let _ = $named;)+)? $n
                    },)+
                };
                tag.state(stream)?;
                if stream.reading() {
                    *self = match tag {
                        $($n => Self::$v $(($crate::state_enum!(@default $item)))?
                            $({$($named: Default::default()),+})?,)+
                        _ => return Err($crate::state::InvalidState),
                    };
                }
                match self {
                    $(Self::$v $(($item))? $({$($named),+})? => {
                        $($item.state(stream)?;)? $($($named.state(stream)?;)+)?
                    },)+
                }
                Ok(())
            }
        }
    };
    (@default $field:ident) => {Default::default()};
}
