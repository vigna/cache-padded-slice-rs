# Change Log

## [Unreleased]

### New

- `CachePaddedSlice`, a boxed slice aligned to a cache line and padded to a
  whole number of cache lines, extracted from `card-est-array` and made
  generic over any element type whose all-zero bit pattern is valid
  (`zerocopy::FromZeros`).
