# Cache-Padded Slices

[![crates.io](https://img.shields.io/crates/v/cache-padded-slice.svg)](https://crates.io/crates/cache-padded-slice)
[![docs.rs](https://docs.rs/cache-padded-slice/badge.svg)](https://docs.rs/cache-padded-slice)
[![rustc](https://img.shields.io/badge/rustc-1.85+-red.svg)](https://rust-lang.github.io/rfcs/2495-min-rust-version.html)
[![CI](https://github.com/vigna/cache-padded-slice-rs/actions/workflows/rust.yml/badge.svg)](https://github.com/vigna/cache-padded-slice-rs/actions)
![license](https://img.shields.io/crates/l/cache-padded-slice)
[![downloads](https://img.shields.io/crates/d/cache-padded-slice)](https://crates.io/crates/cache-padded-slice)
[![coveralls](https://coveralls.io/repos/github/vigna/cache-padded-slice-rs/badge.svg?branch=main)](https://coveralls.io/github/vigna/cache-padded-slice-rs?branch=main)

Cache-line-aligned slices padded to whole cache lines, to avoid false sharing.

The slices provided by this crate are _boxed slices_, that is, owned slices of
fixed length, like a `Box<[T]>`: they own their memory, and they dereference to
a slice, but their length cannot change.

## Why

A small block of memory returned by the global allocator usually shares its
cache lines with other blocks, possibly used by other threads: if a thread
writes repeatedly one of the blocks while another thread accesses the other,
the threads slow down each other ([false sharing]), in a way that depends on
the layout chosen by the allocator, and thus can change from run to run.

Aligning the block to a cache line is not sufficient: an allocator can place
another block in the part of the last cache line that is not used by the
block. A [`CachePaddedSlice`] is a boxed slice whose memory is aligned to a
cache line _and_ padded to a whole number of cache lines, so it shares no
cache line with other heap blocks.

[`CachePadded`] from [`crossbeam-utils`] provides the same guarantee for a
single value of fixed size; slices of [`CachePadded`] values, however, pad
each element to a cache line.

## Usage

A [`CachePaddedSlice`] dereferences to a slice, so it can be used as such:

```rust
use cache_padded_slice::CachePaddedSlice;

let mut slice = CachePaddedSlice::<u64>::new(5);
assert_eq!(slice.len(), 5);
slice[2] = 1;
assert_eq!(*slice, [0, 0, 1, 0, 0]);

for x in &mut slice {
    *x += 1;
}
assert_eq!(*slice, [1, 1, 2, 1, 1]);
```

The constructor `new` creates a boxed slice filled with zeros, so it requires
that the all-zero bit pattern is a valid value of the type of the elements, as
expressed by the trait [`FromZeros`] of the [`zerocopy`] crate. For example,
primitive integer and floating-point types, atomic types, optional boxes,
arrays of such types, and structures deriving [`FromZeros`] satisfy the
requirement. It is the fastest constructor, in particular for large slices, as
the allocator can provide memory filled with zeros lazily.

Elements of any other type can be created using the constructors `with_default`,
which fills the boxed slice with default values, and `with_fn`, which fills it
with the values returned by a closure:

```rust
use cache_padded_slice::CachePaddedSlice;
use std::sync::Mutex;

let buffers = CachePaddedSlice::<Mutex<Vec<u64>>>::with_default(4);
buffers[1].lock().unwrap().push(1);

let names = CachePaddedSlice::<String>::with_fn(3, |i| format!("thread {i}"));
assert_eq!(names[2], "thread 2");
```

The size of a cache line is a const parameter that defaults to
[`CACHE_LINE_SIZE`], which is the alignment of [`CachePadded`] for the target
architecture (e.g., 128 bytes on x86-64 and AArch64). You can specify a
different size, for example to reduce the padding when slices are small; if
the size is smaller than the actual size of a cache line, however, slices
might share cache lines with other heap blocks:

```rust
use cache_padded_slice::CachePaddedSlice;

let slice = CachePaddedSlice::<u64, 64>::new(5);
assert_eq!(slice.as_ptr() as usize % 64, 0);
```

[false sharing]: https://en.wikipedia.org/wiki/False_sharing
[`CachePaddedSlice`]: https://docs.rs/cache-padded-slice/latest/cache_padded_slice/struct.CachePaddedSlice.html
[`CachePadded`]: https://docs.rs/crossbeam-utils/latest/crossbeam_utils/struct.CachePadded.html
[`crossbeam-utils`]: https://crates.io/crates/crossbeam-utils
[`FromZeros`]: https://docs.rs/zerocopy/latest/zerocopy/trait.FromZeros.html
[`zerocopy`]: https://crates.io/crates/zerocopy
[`CACHE_LINE_SIZE`]: https://docs.rs/cache-padded-slice/latest/cache_padded_slice/constant.CACHE_LINE_SIZE.html
