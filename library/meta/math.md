# meta.math

The scalar functions in `builtin.math` have `pure comptime fn` counterparts
in `meta.math`. Both use the public primitive type aliases.
The comptime module is explicitly qualified as `meta.math`, so importing the
meta prelude does not replace the default runtime `math` module.

```flurry
pure comptime fn table_scale() -> f64 {
    meta.math.ldexp<f64>(meta.math.sqrt<f64>(81.0), 2)
}

const scale = table_scale();

fn has_expected_scale() -> bool {
    inline if scale == 36.0 {true} else {false}
}

pure comptime fn reversed_mask() -> u8 {
    meta.math.bit_reverse<u8>(3)
}
```

As in `builtin.math`, the scalar wrappers support IEEE `f32`/`f64`,
`f16`/`bf16` for the operations detailed below, fixed-width integers, and
`usize`/`isize` with an explicitly selected compilation target.
These wrappers do not implicitly convert arbitrary-precision `Integer` or
decimal `Float` values to machine scalars. The [algorithms](#algorithms)
have their own input domains, including exact integers.

| Domain | Operations |
| --- | --- |
| Floating point | `fma`, `sqrt`, `copysign`, `floor`, `ceil`, `trunc`, `roundeven`, `round`, `abs`, `sin`, `cos`, `exp`, `exp2`, `log`, `log2`, `log10`, `pow`, `powi`, `ldexp` |
| Floating selection | `minimum`, `maximum`, `minimumnum`, `maximumnum` |
| Floating classification | `isnan`, `isinf`, `isfinite`, `isnormal`, `issubnormal`, `signbit` |
| Unsigned bits | `bit_reverse`, `count_ones`, `leading_zeros`, `trailing_zeros`, `byte_swap`, `funnel_shift_left`, `funnel_shift_right`, `rotate_left`, `rotate_right` |
| Integers | `saturating_add`, `saturating_sub`, `min`, `max`, `bit_and`, `bit_or`, `bit_xor`; signed integers also support `wrapping_abs` |

`byte_swap` requires an even number of bytes. Zero leading/trailing counts
return the selected width. Shift amounts are reduced modulo that width.
Saturation clamps to the selected integer range; `wrapping_abs(INT_MIN)`
returns `INT_MIN`.

`fma` performs one rounding. `roundeven` resolves ties to even and `round`
resolves ties away from zero. Floating minimum/maximum propagate NaN and order
negative zero below positive zero; the `num` forms select a numeric operand
when only one operand is NaN. `ldexp` scales without first constructing a
potentially overflowing or underflowing power of two. Transcendental operations
currently use the compiler host's scalar math implementation; no cross-host
bit-for-bit reproducibility or equality with LLVM's transcendental results is
promised by this implementation.

The sysroot's `comptime-intrinsic.*` bindings identify the VM operations by
source declaration identity. They are separate from `host-intrinsic.*` bindings.
An unbound or runtime tag cannot execute at comptime, and a comptime tag cannot
remain in runtime code. Ordinary arguments are evaluated once in source order.

Explicit package-set drivers can supply each binding with
`--comptime-intrinsic sqrt=meta.numeric.scalar_math.target.Scalar.sqrt` (and the
corresponding flag for every other operation). They must also provide meta
with a `builtin` dependency. Sysroot users receive these bindings automatically.

The six floating classification functions also accept `f16` and `bf16`.
They classify the original representation: a half subnormal stays subnormal
for `issubnormal`, even though widening it could produce a normal value.
`signbit` observes negative zero and signed NaNs without changing the payload.
`abs`, `copysign`, `minimum`, `maximum`, `minimumnum`, and `maximumnum`
also accept both half formats. Sign operations preserve all non-sign bits,
including signaling NaN payloads. Extrema order negative zero below positive
zero; propagating variants return NaN if either operand is NaN, while number
variants choose the number when exactly one operand is NaN.

`floor`, `ceil`, `trunc`, `roundeven`, and `round` also accept both half
formats and return the original floating type. Ties go to even for
`roundeven` and away from zero for `round`. Zero signs and infinities are
preserved; NaNs remain NaNs. The VM rounds the source significand directly
with bounded integer operations.

`sqrt` also accepts both formats and rounds to nearest-even. It preserves
negative zero and positive infinity, and produces NaN for negative nonzero
inputs and NaNs. NaN payloads are not part of this interface contract. The
VM compares the input with exact squared midpoints in a bounded binary
search; it does not first round through a host floating type.

`ldexp` accepts both half formats with an `i32` exponent, including its
minimum and maximum values. It rounds subnormal results to nearest-even,
returns signed infinity on overflow and signed zero on complete underflow,
and preserves zeros and infinities for any exponent. NaNs remain NaNs.
The VM adjusts exponents with bounded integer work and rounds only at the
final subnormal boundary.

`fma` also accepts f16/bf16 and rounds the exact product plus addend only
once. The VM uses budgeted exact integer arithmetic, including cases where
the intermediate product would overflow the target format but the fused
result is finite. Opposite infinite terms and zero times infinity produce
NaN. Signed zeros follow nearest-even fused arithmetic; NaN payloads are
not an interface promise. Other floating math wrappers do not yet admit
half precision.

Public half-format coverage is exercised through both `sysroot-meta-math`
and `native-math` in `development/library_check.py`. These paths cover the
supported arithmetic, rounding, selection and classification wrappers,
including signed zeros, smallest subnormals, overflow, invalid square roots,
and a binary16 fused result whose unfused product would overflow. The
`library_meta_math` source tests additionally check exact result-format bits;
this coverage does not extend the admitted domain of transcendental or
`powi` wrappers to half formats.

## Algorithms

Use `meta.math.algo` for compile-time operations. List transformations
return new values and leave the input unchanged. Indices use `Integer`.
The [runtime algorithms](../builtin/math.md#运行时算法) operate on slices.
To merge two sorted runs at compile time, pass the two lists to `merge`.
Only the runtime API provides `inplace_merge`.

### Ordered list search

Searches take a `meta.List<T>` in ascending `ComptimeOrd` order by default.
Pass the key by value.

```flurry
comptime fn count_threes() -> Integer {
    let values: meta.List<Integer> = [1, 3, 3, 7];
    let start = meta.math.algo.lower_bound(values, 3);
    let end = meta.math.algo.upper_bound(values, 3);
    end - start
}
```

- `binary_search(values, key)` returns `meta.math.algo.BinarySearch`.
  A hit gives `.found(i)` for any matching index. A miss gives
  `.not_found(i)` at the sorted insertion position.
- `lower_bound` and `upper_bound` locate the first element greater than
  or equal to the key and the first strictly greater element, respectively.
  The two positions coincide for an absent key.
- `binary_search_by(values, compare)` takes a comptime callback from `T` to
  `Order`. In index order its results must form consecutive runs of
  `.less`, `.equal` and `.greater`. Any run may be empty.
- `partition_point(values, pred)` returns the length of the true prefix
  when every remaining element tests false.

These searches make O(log n) probes and rely on the caller to establish
the ordering or partition. Empty lists make no calls. A boundary may equal
the list length. See [runtime slice search](../builtin/math.md#有序切片查找)
and the [two-stage tests](../../tests/language/math_algo.fl).

### Sequence operations

`equal_range` returns the half-open range of matching indices.
`first_true(start, end, pred)` searches a false then true partition of
`[start, end)`. `last_true` searches a true then false partition. Both accept
negative endpoints and return null for an empty interval or an absent match.

`is_sorted` permits ties. `argmin` and `argmax` choose the first matching
index. `minmax` returns the two values. All three extrema queries return
null on empty lists. `partition` returns a stable partition and the size of
its true prefix as a pair. `unique` keeps the first of each adjacent run.

`merge`, `set_union`, `set_intersection` and `set_difference` take two sorted
lists and return a new list. For equal keys with multiplicities m and n they
emit m+n, max(m,n), min(m,n) and max(m−n,0) items respectively, preferring
the left input on ties.

### Ordering and scans

`sort` and `sort_by` are stable. The latter takes a three-way comparator.
`reverse`, left `rotate`, `stable_partition` and all heap operations return
snapshots. `stable_partition` also returns the split index. An invalid
rotation or prefix length gives null.

`make_heap` builds a max heap. `push_heap` incorporates an appended item.
`pop_heap` moves the maximum to the last slot without shortening the list.
`is_heap` checks heap order. `sort_heap` drains a heap into ascending order.
`sort_unstable` builds and drains a heap. `partial_sort` sorts the smallest
requested prefix with a bounded heap. `nth_element` returns the selected
value or null for an invalid index.

`inclusive_scan` starts at the first item. `exclusive_scan` emits the
accumulator before combining each item. `adjacent_difference` preserves
the first value and combines each subsequent value with its predecessor.
These operations return new lists. `transform_reduce` maps then folds from
the left. `inner_product` adds products to the initial value in order and
returns null for unequal lengths.

### Discrete algorithms

`gcd`, `lcm`, `extended_gcd`, `is_prime`, `factorial` and `binomial`
operate on exact integers. The extended result is (g, x, y) with
a·x + b·y = g ≥ 0. Negative counting arguments give null, k > n gives
zero and 0! is one. `midpoint` truncates toward zero. `ceil_div` and
`floor_div` return null for zero divisors. `isqrt` and `ilog` round down
and return null outside their domains.
`prime_factors(n)` returns the prime factors of a positive integer in
ascending order, retaining duplicates. One gives an empty list and
nonpositive inputs give null. Trial division takes O(√n) checks in the
worst case and is intended for small integers.

`next_permutation` and `prev_permutation` return an optional adjacent
lexicographic ordering. `next_combination(indices, n)` advances strictly
increasing indices in 0..n. Invalid or exhausted indices give null.
`combinations(n, k)` lazily yields index lists. `cartesian_product(a, b)`
yields pairs with the right index varying fastest. Both support
`ComptimeIterator.next` with value-reference state.

### Numerical methods and ranks

`lerp`, descending-coefficient `horner` and compensated `kahan_sum` operate
on f32 or f64. For continuous functions `bisect` requires a bracket and
bounds the absolute position error. `newton` tests the absolute residual.
Both return null on invalid input, nonfinite samples, stagnation or an
exhausted iteration budget. An unusable derivative also fails Newton's method.

`quantile(sorted, numerator, denominator)` selects the element at the floor
of (length−1) times the given fraction. The denominator must be positive and
the fraction in [0,1]. Invalid fractions and empty lists give null.
`median` selects the lower middle element.

### Matching and subsequences

`mismatch` returns the first differing index, including a length mismatch,
or null on equality. `prefix_function` and `z_function` return integer tables
with zero at the first position. `find_subsequence` uses the prefix table
to find the first contiguous match, returning zero for an empty pattern
and null on a miss.

`edit_distance` counts unit insertions, deletions and substitutions.
`longest_common_subsequence` and `longest_increasing_subsequence` return
indices into the first input. Increasing means strictly increasing. The
functions `longest_common_subsequence_length` and
`longest_increasing_subsequence_length` skip index reconstruction.
All workspace is local to the comptime invocation. List updates and
comparisons consume the usual comptime budget.

### Sampling

Pass a comptime `draw(bound)` that returns a uniform index in `0..bound`.
`sample(values, k, draw)` returns k items without replacement. `shuffle`
returns a full permutation. `reservoir_sample(k, next, draw)` consumes
`next() -> ?T` until exhaustion and returns at most k items. A zero capacity
makes no calls. Invalid counts and out-of-range draws yield `SampleErr`.

### Fourier transforms and convolution

`fft(values)` and `ifft(values)` return a new `List<Tuple<f64, f64>>`
of real and imaginary pairs. The forward transform uses a negative exponent
without scaling. The inverse uses a positive exponent and divides by the
length. Empty and single-element lists are unchanged. Other lengths must
be powers of two or the result is null.

`convolution(left, right)` computes the linear convolution of two real
`List<f64>` inputs directly. The result is empty if either input is empty.
Otherwise its length is m + n − 1.
