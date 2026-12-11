/*
 * SPDX-FileCopyrightText: 2026 Sebastiano Vigna
 *
 * SPDX-License-Identifier: Apache-2.0 OR MIT
 */

#![doc = include_str!("../README.md")]
#![deny(clippy::undocumented_unsafe_blocks)]

use crossbeam_utils::CachePadded;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, handle_alloc_error};
use std::borrow::{Borrow, BorrowMut};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::panic::UnwindSafe;
use std::ptr::NonNull;
use zerocopy::FromZeros;

/// The default size in bytes of the unit of allocation of a
/// [`CachePaddedSlice`].
///
/// It is the alignment of [`CachePadded`], which depends on the target
/// architecture: for example, it is 128 on x86-64 (Intel processors prefetch
/// cache lines in pairs) and on AArch64 (some ARM cores have cache lines of
/// 128 bytes), 256 on s390x, and 64 or 32 on most other architectures.
///
/// Since the value is taken from `crossbeam-utils` at compile time, it might
/// change, without a new release of this crate, if a new version of
/// `crossbeam-utils` changes the alignment of [`CachePadded`].
///
/// [`CachePadded`]: https://docs.rs/crossbeam-utils/latest/crossbeam_utils/struct.CachePadded.html
pub const CACHE_LINE_SIZE: usize = align_of::<CachePadded<u8>>();

/// Returns the layout of the memory of `len` elements of type `T` padded to a
/// multiple of `LINE` bytes.
///
/// # Panics
///
/// Panics if the size in bytes of the memory exceeds `isize::MAX`.
fn layout<T, const LINE: usize>(len: usize) -> Layout {
    let size = len
        .checked_mul(size_of::<T>())
        .and_then(|size| size.checked_next_multiple_of(LINE))
        .expect("The size of the slice overflows a usize");
    Layout::from_size_align(size, LINE).expect("The size of the slice exceeds isize::MAX")
}

/// The memory of a [`CachePaddedSlice`].
///
/// This structure owns the memory, but not the elements: when dropped, it
/// deallocates the memory without dropping the elements. It is a separate
/// structure so that the memory is deallocated even if dropping an element
/// panics.
struct RawSlice<T, const LINE: usize> {
    /// A pointer to the memory, aligned to `LINE`; it is dangling if the
    /// layout has size zero.
    ptr: NonNull<T>,
    len: usize,
}

impl<T, const LINE: usize> RawSlice<T, LINE> {
    /// Allocates the memory of `len` elements, filled with zeros if `zeroed`
    /// is true, and uninitialized otherwise.
    ///
    /// # Panics
    ///
    /// Panics if the size in bytes of the memory exceeds `isize::MAX`. Fails
    /// to build if `LINE` is not a power of two, or if the alignment of `T` is
    /// greater than `LINE`.
    fn new(len: usize, zeroed: bool) -> Self {
        const {
            assert!(LINE.is_power_of_two(), "LINE must be a power of two");
            assert!(
                align_of::<T>() <= LINE,
                "The alignment of T must be at most LINE"
            );
        };
        let layout = layout::<T, LINE>(len);
        let ptr = if layout.size() == 0 {
            // A dangling pointer aligned to LINE
            NonNull::new(std::ptr::without_provenance_mut(LINE)).expect("LINE is not zero")
        } else {
            // SAFETY: the layout has nonzero size.
            let ptr = unsafe {
                if zeroed {
                    alloc_zeroed(layout)
                } else {
                    alloc(layout)
                }
            };
            NonNull::new(ptr.cast()).unwrap_or_else(|| handle_alloc_error(layout))
        };
        Self { ptr, len }
    }
}

impl<T, const LINE: usize> Drop for RawSlice<T, LINE> {
    fn drop(&mut self) {
        let layout = layout::<T, LINE>(self.len);
        if layout.size() != 0 {
            // SAFETY: the memory was allocated with the global allocator and
            // the same layout (see RawSlice::new).
            unsafe { dealloc(self.ptr.as_ptr().cast(), layout) }
        }
    }
}

/// A boxed slice aligned and padded to whole cache lines.
///
/// This structure is an owned slice of fixed length, like a `Box<[T]>`: it
/// owns its elements, and it dereferences to a slice, but its length cannot
/// change. The memory is aligned to `LINE` bytes and padded to a multiple of
/// `LINE` bytes, where `LINE` defaults to [`CACHE_LINE_SIZE`]. A small block
/// of memory returned by the global allocator, instead, usually shares its
/// cache lines with other blocks, possibly used by other threads: if a thread
/// writes repeatedly one of the blocks while another thread accesses the
/// other, the threads slow down each other ([false sharing]), in a way that
/// depends on the layout chosen by the allocator.
///
/// If `LINE` is at least the size of a cache line, as is the case for the
/// default value, a boxed slice shares no cache line with other heap blocks.
/// A smaller `LINE` reduces the padding, but it gives no such guarantee.
///
/// There are three constructors:
///
/// - [`new`] creates a boxed slice filled with zeros, so it requires that the
///   all-zero bit pattern is a valid value of type `T`, as expressed by the
///   bound [`FromZeros`]; it is the fastest constructor, in particular for
///   large slices, as the allocator can provide memory filled with zeros
///   lazily;
///
/// - [`with_default`] creates a boxed slice filled with default values, so it
///   requires that `T` implements [`Default`];
///
/// - [`with_fn`] creates a boxed slice filled with the values returned by a
///   closure, with no requirement on `T`.
///
/// `LINE` must be a power of two, and `T` must not be more aligned than
/// `LINE`.
///
/// Like for other types with default parameters, such as [`HashMap`], the
/// default value of `LINE` is used only if the type is (partially) specified:
/// for example, `CachePaddedSlice::<u64>::new(10)` and
/// `CachePaddedSlice::<u64, 64>::new(10)` create boxed slices with lines of
/// [`CACHE_LINE_SIZE`] and 64 bytes, respectively, but
/// `CachePaddedSlice::from(&[0_u64; 10])` does not compile, as `LINE`
/// cannot be inferred.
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
/// let copy = CachePaddedSlice::<u32>::from(&[1, 2, 3]);
/// assert_eq!(*copy, [1, 2, 3]);
///
/// // Lines of 64 bytes
/// let slice = CachePaddedSlice::<u64, 64>::new(5);
/// assert_eq!(slice.as_ptr() as usize % 64, 0);
/// ```
///
/// References to a boxed slice can be iterated upon, as in the case of a
/// `Box<[T]>`; equivalently, you can iterate on the slice it dereferences to:
///
/// ```rust
/// # use cache_padded_slice::CachePaddedSlice;
/// let mut slice = CachePaddedSlice::<u32>::from(&[1, 2, 3]);
/// for x in &mut slice {
///     *x *= 2;
/// }
/// let mut sum = 0;
/// for x in &slice {
///     sum += x;
/// }
/// assert_eq!(sum, 12);
///
/// // Equivalent forms
/// for x in slice.iter_mut() {
///     *x /= 2;
/// }
/// assert_eq!(slice.iter().sum::<u32>(), 6);
/// for x in &mut *slice {
///     *x *= 2;
/// }
/// assert_eq!((&*slice).into_iter().sum::<u32>(), 12);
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
/// Elements that cannot be filled with zeros, such as mutexes, can be created
/// by [`with_default`] or [`with_fn`]:
///
/// ```rust
/// # use cache_padded_slice::CachePaddedSlice;
/// use std::sync::Mutex;
///
/// let buffers = CachePaddedSlice::<Mutex<Vec<usize>>>::with_default(4);
/// std::thread::scope(|s| {
///     for (i, buffer) in buffers.iter().enumerate() {
///         s.spawn(move || buffer.lock().unwrap().push(i));
///     }
/// });
/// let lens = CachePaddedSlice::<usize>::with_fn(4, |i| buffers[i].lock().unwrap().len());
/// assert_eq!(*lens, [1, 1, 1, 1]);
/// ```
///
/// # Drop Checking
///
/// A `Box<[T]>` promises to the drop checker, using an unstable feature, that
/// dropping it does not access data borrowed by its elements, except for the
/// accesses of the elements' own drop code. This crate uses only stable Rust,
/// so the data borrowed by the elements of a [`CachePaddedSlice`] must
/// outlive it. For example, the following code does not compile, whereas it
/// would compile using a `Box<[Option<&u64>]>`, because `x` is dropped before
/// `slice`:
///
/// ```compile_fail
/// # use cache_padded_slice::CachePaddedSlice;
/// let mut slice = CachePaddedSlice::<Option<&u64>>::new(1);
/// let x = 5;
/// slice[0] = Some(&x);
/// ```
///
/// Declaring `x` before `slice` solves the problem:
///
/// ```rust
/// # use cache_padded_slice::CachePaddedSlice;
/// let x = 5;
/// let mut slice = CachePaddedSlice::<Option<&u64>>::new(1);
/// slice[0] = Some(&x);
/// ```
///
/// [false sharing]: https://en.wikipedia.org/wiki/False_sharing
/// [`HashMap`]: std::collections::HashMap
/// [`new`]: CachePaddedSlice::new
/// [`with_default`]: CachePaddedSlice::with_default
/// [`with_fn`]: CachePaddedSlice::with_fn
pub struct CachePaddedSlice<T, const LINE: usize = CACHE_LINE_SIZE> {
    raw: RawSlice<T, LINE>,
    _marker: PhantomData<T>,
}

// We implement Clone, Default, Debug, PartialEq, Eq, PartialOrd, Ord, and
// Hash manually because they act on the elements.

impl<T: Clone, const LINE: usize> Clone for CachePaddedSlice<T, LINE> {
    fn clone(&self) -> Self {
        Self::from(&**self)
    }

    /// Reuses the memory of `self` if `source` has the same length.
    fn clone_from(&mut self, source: &Self) {
        if self.len() == source.len() {
            self.clone_from_slice(source);
        } else {
            *self = source.clone();
        }
    }
}

impl<T, const LINE: usize> Default for CachePaddedSlice<T, LINE> {
    /// Creates an empty boxed slice.
    fn default() -> Self {
        Self {
            raw: RawSlice::new(0, false),
            _marker: PhantomData,
        }
    }
}

impl<T: fmt::Debug, const LINE: usize> fmt::Debug for CachePaddedSlice<T, LINE> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: PartialEq, const LINE: usize> PartialEq for CachePaddedSlice<T, LINE> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq, const LINE: usize> Eq for CachePaddedSlice<T, LINE> {}

impl<T: PartialOrd, const LINE: usize> PartialOrd for CachePaddedSlice<T, LINE> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: Ord, const LINE: usize> Ord for CachePaddedSlice<T, LINE> {
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: Hash, const LINE: usize> Hash for CachePaddedSlice<T, LINE> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}

impl<T: FromZeros, const LINE: usize> CachePaddedSlice<T, LINE> {
    /// Creates a new boxed slice of given length filled with zeros.
    ///
    /// # Panics
    ///
    /// Panics if the size in bytes of the slice, rounded up to a multiple of
    /// `LINE`, exceeds `isize::MAX`. Fails to build if `LINE` is not a power
    /// of two, or if the alignment of `T` is greater than `LINE`; since the
    /// check happens during monomorphization, `cargo check` does not report
    /// the error.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use cache_padded_slice::CachePaddedSlice;
    /// let slice = CachePaddedSlice::<u64>::new(3);
    /// assert_eq!(*slice, [0, 0, 0]);
    /// ```
    ///
    /// The size of a line must be a power of two:
    ///
    /// ```compile_fail
    /// # use cache_padded_slice::CachePaddedSlice;
    /// let slice = CachePaddedSlice::<u64, 48>::new(3);
    /// ```
    ///
    /// Elements cannot be more aligned than a line (`u16` has alignment
    /// greater than one on all common platforms):
    ///
    /// ```compile_fail
    /// # use cache_padded_slice::CachePaddedSlice;
    /// let slice = CachePaddedSlice::<u16, 1>::new(3);
    /// ```
    #[must_use]
    pub fn new(len: usize) -> Self {
        Self {
            raw: RawSlice::new(len, true),
            _marker: PhantomData,
        }
    }
}

impl<T, const LINE: usize> CachePaddedSlice<T, LINE> {
    /// Creates a new boxed slice of given length in which the element of
    /// index `i` is `f(i)`.
    ///
    /// The closure is called on the indices in increasing order.
    ///
    /// # Panics
    ///
    /// Panics if the size in bytes of the slice, rounded up to a multiple of
    /// `LINE`, exceeds `isize::MAX`, or if `f` panics, in which case the
    /// elements created so far are dropped. Fails to build under the same
    /// conditions as [`new`].
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use cache_padded_slice::CachePaddedSlice;
    /// let slice = CachePaddedSlice::<String>::with_fn(3, |i| i.to_string());
    /// assert_eq!(*slice, ["0", "1", "2"]);
    /// ```
    ///
    /// [`new`]: CachePaddedSlice::new
    #[must_use]
    pub fn with_fn(len: usize, mut f: impl FnMut(usize) -> T) -> Self {
        /// Drops the initialized elements if the closure panics.
        struct Guard<T> {
            ptr: *mut T,
            init: usize,
        }

        impl<T> Drop for Guard<T> {
            fn drop(&mut self) {
                // SAFETY: the first init elements have been initialized, and
                // they are not accessed again, as the guard is dropped only
                // when the construction fails.
                unsafe {
                    std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(self.ptr, self.init))
                }
            }
        }

        let raw = RawSlice::<T, LINE>::new(len, false);
        // Declared after raw, so that, if f panics, the elements are dropped
        // before the memory is deallocated
        let mut guard = Guard {
            ptr: raw.ptr.as_ptr(),
            init: 0,
        };
        while guard.init < len {
            let value = f(guard.init);
            // SAFETY: the memory is aligned to LINE, and thus to T, and
            // init < len, so the element is within the memory.
            unsafe { guard.ptr.add(guard.init).write(value) };
            guard.init += 1;
        }
        std::mem::forget(guard);
        Self {
            raw,
            _marker: PhantomData,
        }
    }
}

impl<T: Default, const LINE: usize> CachePaddedSlice<T, LINE> {
    /// Creates a new boxed slice of given length filled with default values.
    ///
    /// If the default value of `T` is all zeros and `T` implements
    /// [`FromZeros`], [`new`] is faster, in particular for large slices.
    ///
    /// # Panics
    ///
    /// Panics under the same conditions as [`with_fn`], and fails to build
    /// under the same conditions as [`new`].
    ///
    /// # Examples
    ///
    /// ```rust
    /// # use cache_padded_slice::CachePaddedSlice;
    /// let slice = CachePaddedSlice::<Option<String>>::with_default(3);
    /// assert_eq!(*slice, [None, None, None]);
    /// ```
    ///
    /// [`new`]: CachePaddedSlice::new
    /// [`with_fn`]: CachePaddedSlice::with_fn
    #[must_use]
    pub fn with_default(len: usize) -> Self {
        Self::with_fn(len, |_| T::default())
    }
}

impl<T, const LINE: usize> Deref for CachePaddedSlice<T, LINE> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: the memory is allocated by RawSlice::new, which checks
        // that the alignment of T is at most LINE, and returns a pointer
        // aligned to LINE to len * size_of::<T>() bytes (or more). Instances
        // are created only by new, which asks for memory filled with zeros,
        // which, as T: FromZeros, form len valid values of type T; by
        // with_fn, which writes len valid values of type T before returning;
        // and by default, which has len equal to zero. Afterwards, the memory
        // is accessed only as values of type T, through the slices returned
        // by this method and by deref_mut, so it contains valid values of
        // type T. The memory is owned by self and is not deallocated while
        // self is borrowed.
        unsafe { std::slice::from_raw_parts(self.raw.ptr.as_ptr(), self.raw.len) }
    }
}

impl<T, const LINE: usize> DerefMut for CachePaddedSlice<T, LINE> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: see Deref::deref; moreover, self is borrowed mutably, so
        // the returned slice is the only reference to the memory.
        unsafe { std::slice::from_raw_parts_mut(self.raw.ptr.as_ptr(), self.raw.len) }
    }
}

impl<T, const LINE: usize> AsRef<[T]> for CachePaddedSlice<T, LINE> {
    #[inline(always)]
    fn as_ref(&self) -> &[T] {
        self
    }
}

impl<T, const LINE: usize> AsMut<[T]> for CachePaddedSlice<T, LINE> {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut [T] {
        self
    }
}

impl<T, const LINE: usize> Borrow<[T]> for CachePaddedSlice<T, LINE> {
    #[inline(always)]
    fn borrow(&self) -> &[T] {
        self
    }
}

impl<T, const LINE: usize> BorrowMut<[T]> for CachePaddedSlice<T, LINE> {
    #[inline(always)]
    fn borrow_mut(&mut self) -> &mut [T] {
        self
    }
}

impl<'a, T, const LINE: usize> IntoIterator for &'a CachePaddedSlice<T, LINE> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T, const LINE: usize> IntoIterator for &'a mut CachePaddedSlice<T, LINE> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T, const LINE: usize> Drop for CachePaddedSlice<T, LINE> {
    fn drop(&mut self) {
        if std::mem::needs_drop::<T>() {
            // SAFETY: the elements are valid values of type T (see
            // Deref::deref), and they will not be accessed again, as the
            // memory is deallocated when the field raw is dropped.
            unsafe { std::ptr::drop_in_place(&raw mut **self) }
        }
    }
}

// SAFETY: the memory is accessed only as elements, so the slice can be sent
// to another thread if T can, as in the case of Box<[T]>.
unsafe impl<T: Send, const LINE: usize> Send for CachePaddedSlice<T, LINE> {}

// SAFETY: the memory is accessed only as elements, so the slice can be shared
// among threads if T can, as in the case of Box<[T]>.
unsafe impl<T: Sync, const LINE: usize> Sync for CachePaddedSlice<T, LINE> {}

// The elements are not pinned, even if they are !Unpin, as in the case of
// Box<[T]> (without this implementation, PhantomData<T> would make the slice
// Unpin only if T is).
impl<T, const LINE: usize> Unpin for CachePaddedSlice<T, LINE> {}

// The slice is unwind safe if T is, as in the case of Box<[T]> (without this
// implementation, NonNull<T> would make the slice unwind safe only if T is
// RefUnwindSafe).
impl<T: UnwindSafe, const LINE: usize> UnwindSafe for CachePaddedSlice<T, LINE> {}

impl<T: Clone, const LINE: usize> From<&[T]> for CachePaddedSlice<T, LINE> {
    /// Creates a new boxed slice with the same content as the given slice.
    fn from(slice: &[T]) -> Self {
        Self::with_fn(slice.len(), |i| slice[i].clone())
    }
}

impl<T: Clone, const LINE: usize, const N: usize> From<&[T; N]> for CachePaddedSlice<T, LINE> {
    /// Creates a new boxed slice with the same content as the given array.
    fn from(array: &[T; N]) -> Self {
        Self::from(array.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn test_cache_line_size() {
        assert!(CACHE_LINE_SIZE.is_power_of_two());
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        assert_eq!(CACHE_LINE_SIZE, 128);
    }

    /// Checks that slices are filled with zeros, that their memory is aligned
    /// to a line, and that their layout is padded to a multiple of a line.
    fn check_padding<T: FromZeros + PartialEq + fmt::Debug, const LINE: usize>(len: usize) {
        // Many slices, so that no allocator aligns all of them by chance
        let num_slices = if cfg!(miri) { 2 } else { 64 };
        let slices: Vec<_> = (0..num_slices)
            .map(|_| CachePaddedSlice::<T, LINE>::new(len))
            .collect();
        for slice in &slices {
            assert_eq!(slice.len(), len);
            assert!(slice.iter().all(|x| *x == T::new_zeroed()));
            assert_eq!(slice.as_ptr() as usize % LINE, 0);
            assert_eq!(
                layout::<T, LINE>(len).size(),
                (len * size_of::<T>()).next_multiple_of(LINE)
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

    fn check_padding_types<const LINE: usize>(len: usize) {
        check_padding::<u8, LINE>(len);
        check_padding::<u16, LINE>(len);
        check_padding::<u32, LINE>(len);
        check_padding::<u64, LINE>(len);
        check_padding::<usize, LINE>(len);
        check_padding::<f64, LINE>(len);
        check_padding::<[u8; 3], LINE>(len);
        check_padding::<[u64; 17], LINE>(len);
        check_padding::<Padded, LINE>(len);
        check_padding::<Option<Box<u64>>, LINE>(len);
        check_padding::<(), LINE>(len);
    }

    #[test]
    fn test_padding() {
        for len in [0, 1, 5, 15, 16, 17, 128, 129, 1000] {
            check_padding_types::<CACHE_LINE_SIZE>(len);
            check_padding_types::<16>(len);
            check_padding_types::<64>(len);
            check_padding_types::<256>(len);
            check_padding::<u128, CACHE_LINE_SIZE>(len);
            check_padding::<u8, 1>(len);
        }
    }

    #[test]
    fn test_zero_sized() {
        let mut slice = CachePaddedSlice::<()>::new(1000);
        assert_eq!(slice.len(), 1000);
        assert_eq!(layout::<(), CACHE_LINE_SIZE>(1000).size(), 0);
        assert_eq!(slice.as_ptr() as usize % CACHE_LINE_SIZE, 0);
        slice[999] = ();
        assert_eq!(slice.clone(), slice);
    }

    #[test]
    fn test_content() {
        for len in [0, 1, 16, 17, 100] {
            let values: Vec<u32> = (0..len).map(|i| i * 0x0101_0101 + 1).collect();
            let mut slice = CachePaddedSlice::<u32>::from(values.as_slice());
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

    /// An element whose drop panics if it is not zero.
    #[derive(Clone, PartialEq, Debug, zerocopy::FromZeros)]
    struct PanicOnDrop(Option<Box<u64>>);

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            if self.0.is_some() && !std::thread::panicking() {
                panic!("Dropping a nonzero element");
            }
        }
    }

    #[test]
    fn test_panic_on_drop() {
        let mut slice = CachePaddedSlice::<PanicOnDrop>::new(10);
        slice[2] = PanicOnDrop(Some(Box::new(2)));
        slice[5] = PanicOnDrop(Some(Box::new(5)));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(slice)));
        assert!(result.is_err());
        // Miri checks that the memory of the slice and the box of the
        // second element are deallocated nonetheless
    }

    #[test]
    fn test_interior_mutability() {
        let counters = CachePaddedSlice::<AtomicU64>::new(8);
        std::thread::scope(|s| {
            for (i, counter) in counters.iter().enumerate() {
                s.spawn(move || counter.fetch_add(i as u64, std::sync::atomic::Ordering::Relaxed));
            }
        });
        for (i, counter) in counters.iter().enumerate() {
            assert_eq!(counter.load(std::sync::atomic::Ordering::Relaxed), i as u64);
        }
    }

    #[test]
    fn test_traits() {
        use std::hash::BuildHasher;
        let default = CachePaddedSlice::<u64>::default();
        assert_eq!(default.len(), 0);
        let mut slice = CachePaddedSlice::<u16>::from(&[1, 2, 3][..]);
        assert_eq!(format!("{slice:?}"), "[1, 2, 3]");
        let hasher = std::collections::hash_map::RandomState::new();
        assert_eq!(hasher.hash_one(&slice), hasher.hash_one(&[1_u16, 2, 3][..]));

        let smaller = CachePaddedSlice::<u16>::from(&[1, 2][..]);
        assert_eq!(smaller.cmp(&slice), Ordering::Less);
        assert_eq!(slice.partial_cmp(&smaller), Some(Ordering::Greater));
        assert_eq!(slice.cmp(&slice.clone()), Ordering::Equal);

        let borrowed: &[u16] = slice.borrow();
        assert_eq!(borrowed, [1, 2, 3]);
        let borrowed: &mut [u16] = slice.borrow_mut();
        borrowed[0] = 4;
        assert_eq!(*slice, [4, 2, 3]);
        // Borrow makes it possible to look up a slice in a set
        let set = std::collections::HashSet::from([slice.clone()]);
        assert!(set.contains(&[4_u16, 2, 3][..]));

        for x in &mut slice {
            *x += 1;
        }
        assert_eq!((&slice).into_iter().copied().collect::<Vec<_>>(), [5, 3, 4]);
    }

    #[test]
    fn test_size() {
        // As a Box<[T]>, a pointer and a length, with a niche
        assert_eq!(size_of::<CachePaddedSlice<u64>>(), 2 * size_of::<usize>());
        assert_eq!(
            size_of::<Option<CachePaddedSlice<u64>>>(),
            size_of::<CachePaddedSlice<u64>>()
        );
    }

    #[test]
    fn test_auto_traits() {
        use std::cell::Cell;
        use std::marker::PhantomPinned;
        use std::panic::RefUnwindSafe;
        fn is_send_sync<S: Send + Sync>() {}
        fn is_unpin<S: Unpin>() {}
        fn is_unwind_safe<S: UnwindSafe>() {}
        fn is_ref_unwind_safe<S: RefUnwindSafe>() {}
        is_send_sync::<CachePaddedSlice<u64>>();
        is_send_sync::<CachePaddedSlice<AtomicU64, 64>>();
        // As for Box<[T]>, the following hold for every T, or under the
        // same conditions on T
        is_unpin::<CachePaddedSlice<PhantomPinned>>();
        is_unwind_safe::<CachePaddedSlice<Cell<u64>>>();
        is_ref_unwind_safe::<CachePaddedSlice<AtomicU64>>();
    }

    #[test]
    fn test_clone_from() {
        let source = CachePaddedSlice::<Option<Box<u64>>>::from(&[Some(Box::new(1)), None]);
        // Same length: the memory is reused
        let mut same = CachePaddedSlice::<Option<Box<u64>>>::new(2);
        let ptr = same.as_ptr();
        same.clone_from(&source);
        assert_eq!(same, source);
        assert_eq!(same.as_ptr(), ptr);
        // Different length
        let mut different = CachePaddedSlice::<Option<Box<u64>>>::new(5);
        different.clone_from(&source);
        assert_eq!(different, source);
        assert_eq!(different.as_ptr() as usize % CACHE_LINE_SIZE, 0);
    }

    #[test]
    fn test_from_array() {
        let slice = CachePaddedSlice::<u32>::from(&[1, 2, 3]);
        assert_eq!(*slice, [1, 2, 3]);
        let empty = CachePaddedSlice::<u32, 64>::from(&[]);
        assert!(empty.is_empty());
    }

    #[test]
    fn test_with_fn() {
        for len in [0, 1, 16, 17, 100] {
            let slice = CachePaddedSlice::<u64, 64>::with_fn(len, |i| i as u64 * 3);
            assert_eq!(slice.len(), len);
            assert_eq!(slice.as_ptr() as usize % 64, 0);
            assert!(slice.iter().enumerate().all(|(i, &x)| x == i as u64 * 3));
        }
        // The closure is called on the indices in increasing order
        let mut next = 0;
        let slice = CachePaddedSlice::<usize>::with_fn(10, |i| {
            assert_eq!(i, next);
            next += 1;
            i
        });
        assert_eq!(slice.len(), 10);
        // Zero-sized elements
        let slice = CachePaddedSlice::<()>::with_fn(1000, |_| ());
        assert_eq!(slice.len(), 1000);
        assert_eq!(slice.as_ptr() as usize % CACHE_LINE_SIZE, 0);
    }

    #[test]
    fn test_with_default() {
        /// A type whose default value is not all zeros.
        #[derive(Debug, PartialEq)]
        struct NonZero(u64);

        impl Default for NonZero {
            fn default() -> Self {
                Self(42)
            }
        }

        let slice = CachePaddedSlice::<NonZero>::with_default(17);
        assert_eq!(slice.len(), 17);
        assert!(slice.iter().all(|x| *x == NonZero(42)));
        let slice = CachePaddedSlice::<String>::with_default(5);
        assert!(slice.iter().all(String::is_empty));
    }

    #[test]
    fn test_with_fn_panic() {
        let rc = std::rc::Rc::new(());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            CachePaddedSlice::<std::rc::Rc<()>>::with_fn(10, |i| {
                assert!(i < 5, "Panicking at index 5");
                rc.clone()
            })
        }));
        assert!(result.is_err());
        // The elements created before the panic have been dropped, and Miri
        // checks that the memory of the slice is deallocated
        assert_eq!(std::rc::Rc::strong_count(&rc), 1);
    }

    #[test]
    fn test_non_zeroable() {
        // String does not implement FromZeros
        let default = CachePaddedSlice::<String>::default();
        assert!(default.is_empty());
        let slice = CachePaddedSlice::<String>::from(&["a".to_string(), "b".to_string()]);
        assert_eq!(*slice, ["a", "b"]);
        let mut clone = slice.clone();
        assert_eq!(clone, slice);
        clone[0].push('c');
        assert_eq!(*clone, ["ac", "b"]);
        clone.clone_from(&slice);
        assert_eq!(clone, slice);

        let buffers = CachePaddedSlice::<std::sync::Mutex<Vec<usize>>>::with_default(8);
        std::thread::scope(|s| {
            for (i, buffer) in buffers.iter().enumerate() {
                s.spawn(move || buffer.lock().unwrap().push(i));
            }
        });
        for (i, buffer) in buffers.iter().enumerate() {
            assert_eq!(*buffer.lock().unwrap(), [i]);
        }
    }

    #[test]
    #[should_panic(expected = "overflows a usize")]
    fn test_overflow() {
        let _ = CachePaddedSlice::<u64>::new(usize::MAX / 4);
    }

    #[test]
    #[should_panic(expected = "exceeds isize::MAX")]
    fn test_too_large() {
        let _ = CachePaddedSlice::<u8>::new(usize::MAX / 2 + 1);
    }
}
