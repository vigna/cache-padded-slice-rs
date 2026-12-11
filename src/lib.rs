/*
 * SPDX-FileCopyrightText: 2026 Sebastiano Vigna
 *
 * SPDX-License-Identifier: Apache-2.0 OR MIT
 */

#![doc = include_str!("../README.md")]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::cell::UnsafeCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ops::{Deref, DerefMut};
use zerocopy::FromZeros;

/// The size in bytes of the unit of allocation of a [`CachePaddedSlice`].
///
/// It is the value used by [`CachePadded`] on x86-64 and AArch64: Intel
/// processors prefetch cache lines in pairs, and some ARM cores have cache
/// lines of 128 bytes. It is used on all architectures, as it is an upper
/// bound on the cache-line size of most of them.
///
/// [`CachePadded`]: https://docs.rs/crossbeam-utils/latest/crossbeam_utils/struct.CachePadded.html
pub const CACHE_LINE_SIZE: usize = 128;

/// The unit of allocation of a [`CachePaddedSlice`].
///
/// The bytes are accessed only as elements of the slice. They are
/// [`MaybeUninit`] because elements might contain padding, and they are in an
/// [`UnsafeCell`] because elements might have interior mutability: without
/// it, a shared reference to the lines would make the bytes immutable.
#[repr(C, align(128))]
struct CacheLine(UnsafeCell<[MaybeUninit<u8>; CACHE_LINE_SIZE]>);

const _: () = assert!(align_of::<CacheLine>() == CACHE_LINE_SIZE);
const _: () = assert!(size_of::<CacheLine>() == CACHE_LINE_SIZE);

impl CacheLine {
    /// Returns a line filled with zeros.
    const fn zeroed() -> Self {
        Self(UnsafeCell::new([MaybeUninit::new(0); CACHE_LINE_SIZE]))
    }
}

/// A boxed slice that shares no cache line with other heap blocks.
///
/// This structure is an owned slice of fixed length, like a `Box<[T]>`: it
/// owns its elements, and it dereferences to a slice, but its length cannot
/// change. The memory is aligned to a cache line and padded to a whole number
/// of [`CACHE_LINE_SIZE`] bytes. A small block of memory returned by the
/// global allocator, instead, usually shares its cache lines with other
/// blocks, possibly used by other threads: if a thread writes repeatedly one
/// of the blocks while another thread accesses the other, the threads slow
/// down each other ([false sharing]), in a way that depends on the layout
/// chosen by the allocator.
///
/// The boxed slice is created filled with zeros, so the only requirement on
/// the type `T` of the elements is that the all-zero bit pattern is a valid
/// value, as expressed by the bound [`FromZeros`] of the constructors, and
/// that `T` is not more aligned than a cache line.
///
/// # Examples
///
/// ```rust
/// # use cache_padded_slice::{CachePaddedSlice, CACHE_LINE_SIZE};
/// let mut slice = CachePaddedSlice::<u64>::new(5);
/// assert_eq!(slice.len(), 5);
/// assert_eq!(slice.as_ptr() as usize % CACHE_LINE_SIZE, 0);
/// slice[2] = 1;
/// assert_eq!(*slice, [0, 0, 1, 0, 0]);
///
/// let copy = CachePaddedSlice::from(&[1_u32, 2, 3][..]);
/// assert_eq!(*copy, [1, 2, 3]);
/// ```
///
/// Elements with interior mutability, such as atomic integers, can be
/// modified through a shared reference:
///
/// ```rust
/// # use cache_padded_slice::CachePaddedSlice;
/// use std::sync::atomic::{AtomicU64, Ordering};
///
/// let counters = CachePaddedSlice::<AtomicU64>::new(4);
/// std::thread::scope(|s| {
///     for counter in counters.iter() {
///         s.spawn(|| counter.fetch_add(1, Ordering::Relaxed));
///     }
/// });
/// assert!(counters.iter().all(|c| c.load(Ordering::Relaxed) == 1));
/// ```
///
/// [false sharing]: https://en.wikipedia.org/wiki/False_sharing
pub struct CachePaddedSlice<T> {
    lines: Box<[CacheLine]>,
    len: usize,
    _marker: PhantomData<T>,
}

// We implement Clone, Debug, PartialEq, Eq, and Hash manually because they
// act on the elements.

impl<T: FromZeros> CachePaddedSlice<T> {
    /// Creates a new boxed slice of given length filled with zeros.
    ///
    /// # Panics
    ///
    /// Panics if the size in bytes of the slice, rounded up to a multiple of
    /// [`CACHE_LINE_SIZE`], exceeds `isize::MAX`. Fails to compile if the
    /// alignment of `T` is greater than [`CACHE_LINE_SIZE`].
    pub fn new(len: usize) -> Self {
        const { assert!(align_of::<T>() <= CACHE_LINE_SIZE) };
        let num_lines = len
            .checked_mul(size_of::<T>())
            .expect("The size of the slice overflows a usize")
            .div_ceil(CACHE_LINE_SIZE);
        Self {
            lines: (0..num_lines).map(|_| CacheLine::zeroed()).collect(),
            len,
            _marker: PhantomData,
        }
    }
}

impl<T: FromZeros + Clone> Clone for CachePaddedSlice<T> {
    fn clone(&self) -> Self {
        Self::from(&**self)
    }
}

impl<T: FromZeros> Default for CachePaddedSlice<T> {
    /// Creates an empty boxed slice.
    fn default() -> Self {
        Self::new(0)
    }
}

impl<T: fmt::Debug> fmt::Debug for CachePaddedSlice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: PartialEq> PartialEq for CachePaddedSlice<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq> Eq for CachePaddedSlice<T> {}

impl<T: Hash> Hash for CachePaddedSlice<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}

impl<T> Deref for CachePaddedSlice<T> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: instances are created only by new, which checks that the
        // alignment of T is at most that of a cache line, and allocates at
        // least len * size_of::<T>() bytes filled with zeros, which, as T:
        // FromZeros, form len valid values of type T. Afterwards, the bytes
        // are accessed only as values of type T, through the slices returned
        // by this method and by deref_mut, so they remain valid values of type
        // T (MaybeUninit<u8> can contain padding). As the bytes are inside an
        // UnsafeCell, values of type T with interior mutability can be
        // modified through the returned shared slice.
        unsafe { std::slice::from_raw_parts(self.lines.as_ptr().cast(), self.len) }
    }
}

impl<T> DerefMut for CachePaddedSlice<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: see Deref::deref
        unsafe { std::slice::from_raw_parts_mut(self.lines.as_mut_ptr().cast(), self.len) }
    }
}

impl<T> AsRef<[T]> for CachePaddedSlice<T> {
    #[inline(always)]
    fn as_ref(&self) -> &[T] {
        self
    }
}

impl<T> AsMut<[T]> for CachePaddedSlice<T> {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut [T] {
        self
    }
}

impl<T> Drop for CachePaddedSlice<T> {
    fn drop(&mut self) {
        if std::mem::needs_drop::<T>() {
            // SAFETY: the elements are valid values of type T (see
            // Deref::deref), and they will not be accessed again, as the
            // lines containing them are going to be deallocated.
            unsafe { std::ptr::drop_in_place(&mut **self as *mut [T]) }
        }
    }
}

// SAFETY: the lines are accessed only as elements, so the slice can be sent
// to another thread if T can, as in the case of Box<[T]>. Without this
// implementation, the UnsafeCell of the lines would prevent sending.
unsafe impl<T: Send> Send for CachePaddedSlice<T> {}

// SAFETY: the lines are accessed only as elements, so the slice can be
// shared among threads if T can, as in the case of Box<[T]>. Without this
// implementation, the UnsafeCell of the lines would prevent sharing.
unsafe impl<T: Sync> Sync for CachePaddedSlice<T> {}

impl<T: FromZeros + Clone> From<&[T]> for CachePaddedSlice<T> {
    /// Creates a new boxed slice with the same content as the given slice.
    fn from(slice: &[T]) -> Self {
        let mut result = Self::new(slice.len());
        result.clone_from_slice(slice);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Checks that the first and the last byte of each slice are in cache
    /// lines that are entirely contained in the block of the slice.
    fn check_padding<T: FromZeros + PartialEq + fmt::Debug>(len: usize) {
        // Many slices, so that no allocator pads all of them by chance
        let num_slices = if cfg!(miri) { 2 } else { 64 };
        let slices: Vec<_> = (0..num_slices)
            .map(|_| CachePaddedSlice::<T>::new(len))
            .collect();
        for slice in &slices {
            assert_eq!(slice.len(), len);
            assert!(slice.iter().all(|x| *x == T::new_zeroed()));
            assert_eq!(slice.as_ptr() as usize % CACHE_LINE_SIZE, 0);
            assert_eq!(
                slice.lines.len(),
                (len * size_of::<T>()).div_ceil(CACHE_LINE_SIZE)
            );
        }
    }

    /// A structure with padding.
    #[derive(Clone, Debug, PartialEq, zerocopy::FromZeros)]
    #[repr(C)]
    struct Padded {
        a: u8,
        b: u64,
    }

    #[test]
    fn test_padding() {
        for len in [0, 1, 5, 15, 16, 17, 128, 129, 1000] {
            check_padding::<u8>(len);
            check_padding::<u16>(len);
            check_padding::<u32>(len);
            check_padding::<u64>(len);
            check_padding::<u128>(len);
            check_padding::<usize>(len);
            check_padding::<f64>(len);
            check_padding::<[u8; 3]>(len);
            check_padding::<[u64; 17]>(len);
            check_padding::<Padded>(len);
            check_padding::<Option<Box<u64>>>(len);
        }
    }

    #[test]
    fn test_zero_sized() {
        let mut slice = CachePaddedSlice::<()>::new(1000);
        assert_eq!(slice.len(), 1000);
        assert_eq!(slice.lines.len(), 0);
        slice[999] = ();
        assert_eq!(slice.clone(), slice);
    }

    #[test]
    fn test_content() {
        for len in [0, 1, 16, 17, 100] {
            let values: Vec<u32> = (0..len).map(|i| i * 0x0101_0101 + 1).collect();
            let mut slice = CachePaddedSlice::from(values.as_slice());
            assert_eq!(*slice, *values);
            assert_eq!(slice.as_ref(), values.as_slice());
            let clone = slice.clone();
            assert_eq!(clone, slice);
            assert_eq!(clone.as_ptr() as usize % CACHE_LINE_SIZE, 0);
            for word in slice.iter_mut() {
                *word = !*word;
            }
            assert!(
                slice
                    .iter()
                    .zip(&values)
                    .all(|(&word, &value)| word == !value)
            );
            assert_eq!(slice.as_mut().len(), len as usize);
            // The clone has its own memory
            assert_eq!(*clone, *values);
            assert_eq!(clone == slice, len == 0);
        }
    }

    #[test]
    fn test_padded_elements() {
        let mut slice = CachePaddedSlice::<Padded>::new(10);
        slice[3] = Padded { a: 1, b: 2 };
        // Cloning copies the padding bytes, which might be uninitialized
        let clone = slice.clone();
        assert_eq!(clone, slice);
        assert_eq!(clone[3], Padded { a: 1, b: 2 });
    }

    #[test]
    fn test_drop() {
        let mut slice = CachePaddedSlice::<Option<Box<u64>>>::new(10);
        slice[1] = Some(Box::new(1));
        slice[7] = Some(Box::new(7));
        let clone = slice.clone();
        // Overwriting drops the old element
        slice[1] = Some(Box::new(2));
        assert_eq!(slice[1].as_deref(), Some(&2));
        assert_eq!(clone[1].as_deref(), Some(&1));
        assert_eq!(clone[7].as_deref(), Some(&7));
        // Miri checks that there are no leaks or double frees
    }

    #[test]
    fn test_interior_mutability() {
        let counters = CachePaddedSlice::<AtomicU64>::new(8);
        std::thread::scope(|s| {
            for (i, counter) in counters.iter().enumerate() {
                s.spawn(move || counter.fetch_add(i as u64, Ordering::Relaxed));
            }
        });
        for (i, counter) in counters.iter().enumerate() {
            assert_eq!(counter.load(Ordering::Relaxed), i as u64);
        }
    }

    #[test]
    fn test_traits() {
        use std::hash::BuildHasher;
        let default = CachePaddedSlice::<u64>::default();
        assert_eq!(default.len(), 0);
        let slice = CachePaddedSlice::from(&[1_u16, 2, 3][..]);
        assert_eq!(format!("{slice:?}"), "[1, 2, 3]");
        let hasher = std::collections::hash_map::RandomState::new();
        assert_eq!(hasher.hash_one(&slice), hasher.hash_one(&[1_u16, 2, 3][..]));
    }

    #[test]
    #[should_panic]
    fn test_overflow() {
        let _ = CachePaddedSlice::<u64>::new(usize::MAX / 4);
    }
}
