use rand::RngCore;
pub use smartstring::alias::String as SmolStr;

use std::hash::{BuildHasher, BuildHasherDefault};
use std::cmp::Ordering;
pub type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub use rustc_hash::{FxHasher, FxSeededState};
pub type FxHashMap<K, V> = std::collections::HashMap<K, V, FxBuildHasher>;
pub type FxHashMapSeed<K, V> = std::collections::HashMap<K, V, FxSeedHasher>;
pub type FxHashSet<V> = std::collections::HashSet<V, FxBuildHasher>;

#[derive(Clone)]
pub struct FxSeedHasher(FxSeededState);

impl Default for FxSeedHasher {
    fn default() -> Self {
        Self(FxSeededState::with_seed(rand::rng().next_u64() as usize))
    }
}

impl BuildHasher for FxSeedHasher {
    type Hasher = <FxSeededState as BuildHasher>::Hasher;

    fn build_hasher(&self) -> Self::Hasher {
        // Delegate to the inner FxSeededState.
        self.0.build_hasher()
    }
}

pub mod error;

mod push_in_cap;
pub use push_in_cap::*;

pub use std::borrow::Cow;
use std::fmt::Arguments;

pub trait CowAscii {
    fn as_ascii_lowercase(&self) -> Cow<'_, str>;
    fn as_ascii_uppercase(&self) -> Cow<'_, str>;
    fn as_ascii_normalized<F>(&self, normalize: F) -> Cow<'_, str> where F: Fn(u8) -> u8;
}

impl CowAscii for Cow<'_, str> {
    #[inline]
    fn as_ascii_lowercase(&self) -> Self {
        match (**self).as_ascii_lowercase() {
            Cow::Borrowed(_) => self.clone(),
            Cow::Owned(o) => Cow::Owned(o),
        }
    }

    #[inline]
    fn as_ascii_uppercase(&self) -> Self {
        match (**self).as_ascii_uppercase() {
            Cow::Borrowed(_) => self.clone(),
            Cow::Owned(o) => Cow::Owned(o),
        }
    }

    #[inline]
    fn as_ascii_normalized<F>(&self, normalize: F) -> Self where F: Fn(u8) -> u8 {
        match (**self).as_ascii_normalized(normalize) {
            Cow::Borrowed(_) => self.clone(),
            Cow::Owned(o) => Cow::Owned(o),
        }
    }
}

impl CowAscii for str {
    fn as_ascii_lowercase(&self) -> Cow<'_, str> {
        if self.bytes().any(|b| b.to_ascii_lowercase() != b) {
            self.to_ascii_lowercase().into()
        } else {
            self.into()
        }
    }

    fn as_ascii_uppercase(&self) -> Cow<'_, str> {
        if self.bytes().any(|b| b.to_ascii_uppercase() != b) {
            self.to_ascii_lowercase().into()
        } else {
            self.into()
        }
    }
    fn as_ascii_normalized<F>(&self, normalize: F) -> Cow<'_, str> where F: Fn(u8) -> u8 {
        as_ascii_normalized(self, normalize)
    }
}

/// Truncates
#[inline(always)]
pub fn pick_top_n_unstable_hash<T>(hash: impl IntoIterator<Item = (T, f32)>, top_n_count: usize) -> Vec<(f32, T)> {
    let mut min = f32::INFINITY;
    let mut out = Vec::with_capacity(top_n_count * 2);
    for (k, v) in hash {
        if out.len() < top_n_count || v < min {
            if v < min {
                min = v;
            }
            out.push((v, k));
        }
    }
    pick_top_n_unstable_by(&mut out, top_n_count, |a, b| b.0.fcmp(a.0));
    out
}

/// Truncates
#[inline(always)]
pub fn pick_top_n_unstable_by<T>(vec: &mut Vec<T>, top_n_count: usize, cmp: impl Fn(&T, &T) -> Ordering) {
    sort_top_n_unstable_by(vec, top_n_count, &cmp);
    vec.truncate(top_n_count);
}

pub fn sort_top_n_unstable_by<T>(mut slice: &mut [T], top_n_count: usize, cmp: impl Copy + Fn(&T, &T) -> Ordering) {
    if top_n_count > 0 {
        if slice.len() / 2 >= top_n_count {
            let (unfinished_sort_before, ..) = slice.select_nth_unstable_by(top_n_count, cmp);
            slice = unfinished_sort_before;
        }
        slice.sort_unstable_by(cmp);
    }
}

pub trait FloatCmp: Sized {
     fn fcmp(self, other: Self) -> Ordering;
     fn fcmp_rev(self, other: Self) -> Ordering {
        other.fcmp(self)
     }
}

impl FloatCmp for f32 {
     fn fcmp(self, other: Self) -> Ordering {
        if self < other {
            Ordering::Less
        }
        else if self > other {
            Ordering::Greater
        } else {
            debug_assert_eq!(self, other);
            Ordering::Equal
        }
    }
}

impl FloatCmp for f64 {
     fn fcmp(self, other: Self) -> Ordering {
        if self < other {
            Ordering::Less
        }
        else if self > other {
            Ordering::Greater
        } else {
            debug_assert_eq!(self, other);
            Ordering::Equal
        }
    }
}

#[inline]
#[cfg_attr(debug_assertions, track_caller)]
fn as_ascii_normalized<F>(s: &str, normalize: F) -> Cow<'_, str> where F: Fn(u8) -> u8 {
    let bytes = s.as_bytes();
    let len_ok = bytes.iter().take_while(|&&b| b > 127 || normalize(b) == b).count();
    if len_ok >= bytes.len() {
        return s.into();
    }
    let (okay, rest) = bytes.split_at(len_ok);

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_in_cap(okay);

    rest.iter().copied().zip(out.spare_capacity_mut()).for_each(move |(b, out)| {
        out.write(if b > 127 { b } else { normalize(b) & 0x7F });
    });
    debug_assert_eq!(out.len() + rest.len(), bytes.len());
    unsafe {
        out.set_len(bytes.len());
    };
    debug_assert!(std::str::from_utf8(&out).is_ok());
    unsafe { String::from_utf8_unchecked(out) }.into()
}

/// Compare letters case-insensitively and ignore separator char differences
#[must_use]
#[allow(clippy::trivially_copy_pass_by_ref)]
pub fn crate_name_fuzzy_eq(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    fn not_sep(&x: &u8) -> bool {
        !(x == b'-' || x == b'_' || x == b' ')
    }
    itertools::Itertools::zip_longest(
        a.as_bytes().iter().copied().filter(not_sep),
        b.as_bytes().iter().copied().filter(not_sep),
    ).all(|x| x.both().is_some_and(|(a, b)| a.eq_ignore_ascii_case(&b)))
}

#[must_use]
pub fn crate_name_trim_common_suffixes(mut name: &str) -> &str {
    if let Some((rest, "rs" | "cli" | "rust")) = name.rsplit_once(['-', '_']) {
        name = rest;
    }
    if let Some((rest, "derive" | "impl" | "core" | "internal" | "sys")) = name.rsplit_once(['-', '_']) {
        name = rest;
    }
    if let Some(("rust" | "cargo", rest)) = name.split_once(['-', '_']) {
        name = rest;
    }
    name
}

#[inline(always)]
#[must_use]
pub fn smol_fmt_write(args: Arguments<'_>) -> SmolStr {
    use std::fmt::Write;
    let mut s = SmolStr::new();
    let _ = s.write_fmt(args);
    s
}

#[macro_export]
macro_rules! smol_fmt {
    ($($arg:tt)*) => {
        $crate::smol_fmt_write(::std::format_args!($($arg)*))
    };
}
