//! Checked access to the modeled fields of Windows guest structures.

use std::fmt::{self, Debug, Formatter};
use std::marker::PhantomData;

use crate::err::MwemuError;
use crate::maps::Maps;
use crate::maps::mem64::{Mem64, Permission};

pub(super) fn check_header(map: &Mem64, bytes: u64) -> Result<(), MwemuError> {
    let base = map.get_base();
    if base.checked_add(bytes).is_none() || !map.can_write_range(base, bytes as usize) {
        return Err(MwemuError::new(&format!(
            "cannot write heap header at {base:#x} ({bytes} bytes)"
        )));
    }
    Ok(())
}

pub(crate) trait Structure: Field {
    fn load(addr: u64, maps: &Maps) -> Result<Self, MwemuError> {
        Self::read(maps, Address::base(addr))
    }

    fn load_map(addr: u64, map: &Mem64) -> Result<Self, MwemuError> {
        Self::read(map, Address::base(addr))
    }

    /// A diagnostic view cannot be passed to a handler as a complete record.
    fn load_partial(addr: u64, maps: &Maps) -> Partial<'_, Self> {
        Partial::new(maps, Some(addr))
    }

    fn save(&self, addr: u64, memory: &mut impl Memory) -> Result<(), MwemuError> {
        let base = Address::base(addr);
        // Check the same fields we will write. Gaps and unmodeled tails stay untouched.
        self.write(memory, base, Phase::Check)?;
        self.write(memory, base, Phase::Commit)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Address {
    addr: u64,
    field: &'static str,
}

impl Address {
    fn base(addr: u64) -> Self {
        Self { addr, field: "" }
    }

    pub(crate) fn at(self, offset: u64, field: &'static str) -> Result<Self, MwemuError> {
        let addr = self.addr.checked_add(offset).ok_or_else(|| {
            MwemuError::new(&format!(
                "address overflow for {field} at {:#x} + {offset:#x}",
                self.addr
            ))
        })?;
        Ok(Self { addr, field })
    }

    fn error(self, operation: &str, len: usize) -> MwemuError {
        MwemuError::new(&format!(
            "cannot {operation} {} at {:#x} ({len} bytes)",
            self.field, self.addr
        ))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    Check,
    Commit,
}

pub(crate) trait Memory {
    fn read_exact<const N: usize>(&self, addr: u64) -> Option<[u8; N]>;
    fn write_exact(&mut self, addr: u64, bytes: &[u8], phase: Phase) -> bool;
}

impl Memory for Maps {
    fn read_exact<const N: usize>(&self, addr: u64) -> Option<[u8; N]> {
        self.try_read_bytes(addr, N)?.as_ref().try_into().ok()
    }

    fn write_exact(&mut self, addr: u64, bytes: &[u8], phase: Phase) -> bool {
        match phase {
            Phase::Check => self.can_access_range(addr, bytes.len(), Permission::WRITE),
            Phase::Commit => self.write_bytes(addr, bytes),
        }
    }
}

impl Memory for Mem64 {
    fn read_exact<const N: usize>(&self, addr: u64) -> Option<[u8; N]> {
        self.read_bytes(addr, N).as_ref().try_into().ok()
    }

    fn write_exact(&mut self, addr: u64, bytes: &[u8], phase: Phase) -> bool {
        if !self.can_write_range(addr, bytes.len()) {
            return false;
        }
        if matches!(phase, Phase::Commit) {
            self.write_bytes(addr, bytes);
        }
        true
    }
}

pub(crate) struct Partial<'a, T> {
    maps: &'a Maps,
    addr: Option<u64>,
    marker: PhantomData<T>,
}

impl<'a, T> Partial<'a, T> {
    fn new(maps: &'a Maps, addr: Option<u64>) -> Self {
        Self {
            maps,
            addr,
            marker: PhantomData,
        }
    }

    // Infer the field type from its parent without constructing a partial T.
    pub(crate) fn field<F>(&self, offset: u64, _field: fn(&T) -> &F) -> Partial<'a, F> {
        Partial::new(
            self.maps,
            self.addr.and_then(|addr| addr.checked_add(offset)),
        )
    }
}

impl<T: Field> Debug for Partial<'_, T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.addr {
            Some(addr) => T::display(self, addr, f),
            None => f.write_str("<unreadable>"),
        }
    }
}

pub(crate) trait Field: Sized + Debug {
    fn read(memory: &impl Memory, at: Address) -> Result<Self, MwemuError>;
    fn write(&self, memory: &mut impl Memory, at: Address, phase: Phase) -> Result<(), MwemuError>;

    fn display(view: &Partial<'_, Self>, addr: u64, f: &mut Formatter<'_>) -> fmt::Result {
        match Self::read(view.maps, Address::base(addr)) {
            Ok(value) => value.fmt(f),
            Err(_) => f.write_str("<unreadable>"),
        }
    }
}

macro_rules! integer {
    ($ty:ty) => {
        impl Field for $ty {
            fn read(memory: &impl Memory, at: Address) -> Result<Self, MwemuError> {
                memory
                    .read_exact(at.addr)
                    .map(Self::from_le_bytes)
                    .ok_or_else(|| at.error("read", size_of::<Self>()))
            }

            fn write(
                &self,
                memory: &mut impl Memory,
                at: Address,
                phase: Phase,
            ) -> Result<(), MwemuError> {
                if memory.write_exact(at.addr, &self.to_le_bytes(), phase) {
                    Ok(())
                } else {
                    Err(at.error("write", size_of::<Self>()))
                }
            }
        }
    };
}

integer!(u8);
integer!(u16);
integer!(u32);
integer!(u64);

// The arrays in these layouts contain fixed-width integers only.
impl<T: Field + Default + Copy, const N: usize> Field for [T; N] {
    fn read(memory: &impl Memory, at: Address) -> Result<Self, MwemuError> {
        let mut values = [T::default(); N];
        for (index, value) in values.iter_mut().enumerate() {
            *value = T::read(memory, at.at((index * size_of::<T>()) as u64, at.field)?)?;
        }
        Ok(values)
    }

    fn write(&self, memory: &mut impl Memory, at: Address, phase: Phase) -> Result<(), MwemuError> {
        for (index, value) in self.iter().enumerate() {
            value.write(
                memory,
                at.at((index * size_of::<T>()) as u64, at.field)?,
                phase,
            )?;
        }
        Ok(())
    }

    fn display(view: &Partial<'_, Self>, addr: u64, f: &mut Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for index in 0..N {
            let item = addr.checked_add((index * size_of::<T>()) as u64);
            list.entry(&Partial::<T>::new(view.maps, item));
        }
        list.finish()
    }
}

macro_rules! fields {
    // Use this form only for repr(C) layouts with explicit guest widths and padding.
    ($name:ident $(<$ptr:ident>)? { $($field:ident),+ $(,)? }) => {
        layout::fields! {
            $name $(<$ptr>)? {
                $($field: std::mem::offset_of!(Self, $field) as u64,)+
            }
        }
    };
    ($name:ident $(<$ptr:ident>)? { $($field:ident: $offset:expr),+ $(,)? }) => {
        impl $(<$ptr: layout::Field>)? layout::Structure for $name $(<$ptr>)? {}

        impl $(<$ptr: layout::Field>)? layout::Field for $name $(<$ptr>)? {
            fn read(
                memory: &impl layout::Memory,
                base: layout::Address,
            ) -> Result<Self, $crate::err::MwemuError> {
                Ok(Self {
                    $($field: layout::Field::read(memory, base.at($offset, stringify!($field))?)?,)+
                })
            }

            fn write(
                &self,
                memory: &mut impl layout::Memory,
                base: layout::Address,
                phase: layout::Phase,
            ) -> Result<(), $crate::err::MwemuError> {
                $(layout::Field::write(&self.$field, memory, base.at($offset, stringify!($field))?, phase)?;)+
                Ok(())
            }

            fn display(
                view: &layout::Partial<'_, Self>,
                _addr: u64,
                f: &mut std::fmt::Formatter<'_>,
            ) -> std::fmt::Result {
                let mut record = f.debug_struct(stringify!($name));
                $(record.field(stringify!($field), &view.field($offset, |value| &value.$field));)+
                record.finish()
            }
        }
    };
}

pub(crate) use fields;
