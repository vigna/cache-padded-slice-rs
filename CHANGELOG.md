# Change Log

## [0.2.0] - 2026-12-11

### New

- `IntoIterator` implementations for references to `CachePaddedSlice`, so
  that `for x in &slice` works as with a `Box<[T]>`.

- `Borrow<[T]>`, `BorrowMut<[T]>`, `PartialOrd`, and `Ord` implementations
  for `CachePaddedSlice`.

### Changed

- `CachePaddedSlice` has a new const parameter `LINE` specifying the size of
  the unit of allocation, which defaults to `CACHE_LINE_SIZE`. As a
  consequence, an expression such as `CachePaddedSlice::from(&[0_u64][..])`
  no longer compiles, as `LINE` cannot be inferred: the type must be
  specified at least partially, as in `CachePaddedSlice::<u64>::from(...)`.

- `CachePaddedSlice` is now two words long, like a `Box<[T]>`.

- `CACHE_LINE_SIZE` is now the alignment of `crossbeam_utils::CachePadded`,
  which depends on the architecture: it is still 128 on x86-64, AArch64, and
  PowerPC64, but it is 256 on s390x, and 64 or less on other architectures.

### Improved

- Memory is now allocated directly with the global allocator using zeroed
  allocation, which is faster for large slices.

## [0.1.0] - 2026-12-11

### New

- First release.
