# Collections Module (`std.collections`)

`library/std/collections/` implements owned collections and slices exported under
`std.collections` in `library/std/lib.fl`:

- `slice.fl`: borrowed contiguous `Slice<T>` view with `AsCell` reachability.
- `vec.fl`: `Vec<T, .A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default>` and `VecIter<T, .A, .allocator>` using zero-overhead runtime-dependent allocator clauses (distinct allocator identity per runtime instance, `Drop` env delivery, cross-allocator `Vec.append`), `IntoIterator`/`Iterator`, `Eq`, and `ByteWriter for Vec<u8, .A = A, .allocator = alloc>`.
- `vec_deque.fl`: power-of-two double-ended ring buffer `VecDeque<T, .A: Type = DefaultAllocator, quote .allocator: lift *A = DefaultAllocator.default>` and `VecDequeIter<T, .A, .allocator>` supporting wrap-around `push_front`/`push_back`/`pop_front`/`pop_back`, linearized ring growth, ZST no-allocation support, affine `Drop`, `Clone` (`try_clone`), `IntoIterator`/`Iterator`, and `Eq`.
- `binary_heap.fl`: allocator-parametric max-heap `BinaryHeap<T, .A, .allocator>`.
- `hash_map.fl` / `swiss_group.fl`: SwissTable open-addressed `HashMap<K, V, .S, .A, .allocator>` and `HashMapIter<K, V, .S, .A, .allocator>` with `V: Once` value support, ZST support, affine `Drop`, `try_clone`, and `IntoIterator`/`Iterator`.
- `hash_set.fl`: `HashSet<T, .S, .A, .allocator>` and `HashSetIter<T, .S, .A, .allocator>` structurally wrapping `HashMap<T, void, .S, .A, .allocator>` with cross-allocator `is_subset`/`is_disjoint`, `try_clone`, and `IntoIterator`/`Iterator`.
