//! Saved states: everything a chip remembers, as bytes.
//!
//! `state!` lists the fields of a type. A field that is in none of its lists does
//! not compile, so nothing can be forgotten when a chip grows. Each type also
//! leaves a mark made from its name and fields, by which a state of another
//! version is found out instead of misread.

use std::collections::VecDeque;

/// What is left of a saved state.
pub struct Reader<'a>(pub &'a [u8]);

/// The state does not fit: it is damaged, from another version or another Mac.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unfit;
pub type Loaded = Result<(), Unfit>;

impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8], Unfit> {
        let (a, b) = self.0.split_at_checked(n).ok_or(Unfit)?;
        self.0 = b;
        Ok(a)
    }
    /// A length. Everything takes a byte or more, so it can't be over the rest.
    fn count(&mut self) -> Result<usize, Unfit> {
        let mut n = 0u64;
        n.load(self)?;
        usize::try_from(n).ok().filter(|&n| n <= self.0.len()).ok_or(Unfit)
    }
}

pub trait State {
    fn save(&self, out: &mut Vec<u8>);
    fn load(&mut self, from: &mut Reader) -> Loaded;
    /// Many at once, which bytes do faster.
    fn save_all(all: &[Self], out: &mut Vec<u8>)
    where
        Self: Sized,
    {
        all.iter().for_each(|v| v.save(out));
    }
    fn load_all(all: &mut [Self], from: &mut Reader) -> Loaded
    where
        Self: Sized,
    {
        all.iter_mut().try_for_each(|v| v.load(from))
    }
}

impl State for u8 {
    fn save(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        *self = from.take(1)?[0];
        Ok(())
    }
    fn save_all(all: &[u8], out: &mut Vec<u8>) {
        out.extend_from_slice(all);
    }
    fn load_all(all: &mut [u8], from: &mut Reader) -> Loaded {
        all.copy_from_slice(from.take(all.len())?);
        Ok(())
    }
}
macro_rules! numbers {
    ($($t:ty),*) => {$(
        impl State for $t {
            fn save(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn load(&mut self, from: &mut Reader) -> Loaded {
                *self = <$t>::from_le_bytes(from.take(size_of::<$t>())?.try_into().unwrap());
                Ok(())
            }
        }
    )*};
}
numbers!(i8, u16, i16, u32, i32, u64, i64, f64);

impl State for usize {
    fn save(&self, out: &mut Vec<u8>) {
        (*self as u64).save(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let mut v = 0u64;
        v.load(from)?;
        *self = v as usize;
        Ok(())
    }
}
impl State for bool {
    fn save(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        *self = match from.take(1)?[0] {
            0 => false,
            1 => true,
            _ => return Err(Unfit),
        };
        Ok(())
    }
}
impl State for String {
    fn save(&self, out: &mut Vec<u8>) {
        self.as_bytes().to_vec().save(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let mut v = vec![];
        v.load(from)?;
        *self = String::from_utf8(v).map_err(|_| Unfit)?;
        Ok(())
    }
}
impl<T: State, const N: usize> State for [T; N] {
    fn save(&self, out: &mut Vec<u8>) {
        T::save_all(self, out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        T::load_all(self, from)
    }
}
impl<T: State + Default> State for Vec<T> {
    fn save(&self, out: &mut Vec<u8>) {
        (self.len() as u64).save(out);
        T::save_all(self, out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let n = from.count()?;
        self.resize_with(n, T::default);
        T::load_all(self, from)
    }
}
impl<T: State + Default> State for VecDeque<T> {
    fn save(&self, out: &mut Vec<u8>) {
        (self.len() as u64).save(out);
        let (a, b) = self.as_slices();
        T::save_all(a, out);
        T::save_all(b, out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let mut v = vec![];
        Vec::<T>::load(&mut v, from)?;
        *self = v.into();
        Ok(())
    }
}
impl<T: State + Default> State for Option<T> {
    fn save(&self, out: &mut Vec<u8>) {
        self.is_some().save(out);
        if let Some(v) = self {
            v.save(out);
        }
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let mut some = false;
        some.load(from)?;
        *self = some.then(T::default);
        self.as_mut().map_or(Ok(()), |v| v.load(from))
    }
}
impl<T: State + ?Sized> State for Box<T> {
    fn save(&self, out: &mut Vec<u8>) {
        (**self).save(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        (**self).load(from)
    }
}
macro_rules! tuples {
    ($($($t:ident $i:tt),+;)*) => {$(
        impl<$($t: State),+> State for ($($t,)+) {
            fn save(&self, out: &mut Vec<u8>) {
                $(self.$i.save(out);)+
            }
            fn load(&mut self, from: &mut Reader) -> Loaded {
                $(self.$i.load(from)?;)+
                Ok(())
            }
        }
    )*};
}
tuples!(A 0, B 1; A 0, B 1, C 2; A 0, B 1, C 2, D 3;);

/// Parts that are there or not from the start: the state has to agree.
pub trait Part {
    fn save_part(&self, out: &mut Vec<u8>);
    fn load_part(&mut self, from: &mut Reader) -> Loaded;
}
impl<T: State> Part for Option<T> {
    fn save_part(&self, out: &mut Vec<u8>) {
        self.is_some().save(out);
        if let Some(v) = self {
            v.save(out);
        }
    }
    fn load_part(&mut self, from: &mut Reader) -> Loaded {
        let mut some = false;
        some.load(from)?;
        match self {
            Some(v) if some => v.load(from),
            None if !some => Ok(()),
            _ => Err(Unfit),
        }
    }
}
impl<T, const N: usize> Part for [Option<T>; N]
where
    Option<T>: Part,
{
    fn save_part(&self, out: &mut Vec<u8>) {
        self.iter().for_each(|v| v.save_part(out));
    }
    fn load_part(&mut self, from: &mut Reader) -> Loaded {
        self.iter_mut().try_for_each(|v| v.load_part(from))
    }
}
/// Memory, whose size is given by the Mac.
impl Part for Vec<u8> {
    fn save_part(&self, out: &mut Vec<u8>) {
        self.save(out);
    }
    fn load_part(&mut self, from: &mut Reader) -> Loaded {
        if from.count()? != self.len() {
            return Err(Unfit);
        }
        u8::load_all(self, from)
    }
}

/// FNV-1a.
pub const fn mark(text: &str) -> u16 {
    let (b, mut h, mut i) = (text.as_bytes(), 0x811c_9dc5u32, 0);
    while i < b.len() {
        h = (h ^ b[i] as u32).wrapping_mul(0x0100_0193);
        i += 1;
    }
    (h ^ h >> 16) as u16
}
pub fn expect(mark: u16, from: &mut Reader) -> Loaded {
    let mut v = 0u16;
    v.load(from)?;
    if v == mark {
        Ok(())
    } else {
        Err(Unfit)
    }
}

/// `state!(Type { fields; part fields of fixed presence or size; skip others })`, or
/// `state!(enum Type { One, Other(x) })`. Without a payload's braces: only tuples.
#[macro_export]
macro_rules! state {
    (enum $t:ty { $($v:ident $(($($x:ident),+))?),+ $(,)? }) => {
        impl $crate::state::State for $t {
            fn save(&self, out: &mut Vec<u8>) {
                let _n = 0u8;
                $(
                    if let Self::$v $(($($x),+))? = self {
                        out.push(_n);
                        $($($crate::state::State::save($x, out);)+)?
                    }
                    let _n = _n + 1;
                )+
            }
            fn load(&mut self, from: &mut $crate::state::Reader) -> $crate::state::Loaded {
                let which = from.take(1)?[0];
                let _n = 0u8;
                $(
                    if which == _n {
                        $($(
                            let mut $x = Default::default();
                            $crate::state::State::load(&mut $x, from)?;
                        )+)?
                        *self = Self::$v $(($($x),+))?;
                        return Ok(());
                    }
                    let _n = _n + 1;
                )+
                // Every one has to be in the list.
                match self {
                    $(Self::$v { .. } => {})+
                }
                Err($crate::state::Unfit)
            }
        }
    };
    (@ [$($g:tt)*] $t:ty {
        $($f:ident),* $(,)?
        $(; part $($p:ident),+)?
        $(; skip $($s:ident),+)?
    }) => {
        impl $($g)* $crate::state::State for $t {
            fn save(&self, out: &mut Vec<u8>) {
                let Self { $($f,)* $($($p,)+)? $($($s: _,)+)? } = self;
                const MARK: u16 = $crate::state::mark(concat!($(stringify!($f), " ",)* $($(stringify!($p), " ",)+)?));
                $crate::state::State::save(&MARK, out);
                $($crate::state::State::save($f, out);)*
                $($($crate::state::Part::save_part($p, out);)+)?
            }
            fn load(&mut self, from: &mut $crate::state::Reader) -> $crate::state::Loaded {
                let Self { $($f,)* $($($p,)+)? $($($s: _,)+)? } = self;
                const MARK: u16 = $crate::state::mark(concat!($(stringify!($f), " ",)* $($(stringify!($p), " ",)+)?));
                $crate::state::expect(MARK, from)?;
                $($crate::state::State::load($f, from)?;)*
                $($($crate::state::Part::load_part($p, from)?;)+)?
                Ok(())
            }
        }
    };
    (generic $g:ident $t:ty { $($rest:tt)* }) => {
        $crate::state!(@ [<const $g: u32>] $t { $($rest)* });
    };
    ($t:ty { $($rest:tt)* }) => {
        $crate::state!(@ [] $t { $($rest)* });
    };
}
