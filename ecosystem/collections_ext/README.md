# `lang.flurry.collections_ext` (Tier 2 Official Thin Protocol Package)

## Package Boundary

`collections_ext` provides the official Tier 2 thin protocol contracts for extended data structures deliberately excluded from Tier 1 `std.collections` (per Flurry's three-tier ecosystem boundary and WL-10 §3.17 / Q3):

- **Persistent / Structural-Sharing Collections**: `PersistentSeq`, `PersistentMap`, `PersistentSet` (with Flurry's runtime-dependent allocator clause on allocating updates and zero-allocation push iteration via `builtin.iterator.emit_item`), plus compile-time `pure comptime trait` duals `ComptimePersistentSeq` and `ComptimePersistentMap` (`self` value-reference semantics, identical method names).
- **Graph Protocols**: `GraphView`, `DirectedGraphView`, `MutGraph`, `EdgeDirection` (push-based neighbor iteration via `#emit_item<Tuple<EdgeId, NodeId>>`).
- **DOD / ECS Protocols**: `GenerationKey`, `GenerationalArena`, `SoaTable`, `SoaColumnView<column: Symbol>` (using `builtin.Slice`, no `MutSlice`).
- **Domain Metadata Attributes (`attrs`)**: `soa_column`, `soa_align`, `hot_column`, `cold_column` (domain-prefixed keys, never `__flurry_*`).
- **Domain Error**: `GraphErr`.

## Explicitly Excluded (Tier 1 / Tier 3 Boundary)

- **Tier 1 (`builtin` / `std.collections`)**: `Slice` lives in `builtin` (with no `MutSlice`), while `Vec`, `VecDeque`, `HashMap`, `HashSet`, `BTreeMap`, `BTreeSet`, `BinaryHeap`, `Arena` (runtime-dependent `NodeIndex` baseline), and `RingBuffer` belong in Tier 1 `std.collections`.
- **Tier 3 (community/vendor implementations)**: concrete RRB-Tree, HAMT, persistent B-Tree, adjacency-list/CSR graphs, `SlotMap<K, V>`, reflection-generated `SoA<T>`, `SkipList`, `RoaringBitSet`, and ECS worlds live strictly in Tier 3 packages implementing `collections_ext` protocols.

## Exported APIs

| Module | Public Exports |
|---|---|
| `errors` | `GraphErr` |
| `persistent` | `PersistentSeq`, `PersistentMap`, `PersistentSet`, `ComptimePersistentSeq`, `ComptimePersistentMap` |
| `graph` | `EdgeDirection`, `GraphView`, `DirectedGraphView`, `MutGraph` |
| `dod` | `GenerationKey`, `GenerationalArena`, `SoaTable`, `SoaColumnView` |
| `attrs` | `soa_column`, `soa_align`, `hot_column`, `cold_column` |

## Tier 3 Usage Sketch

```flurry
-- In a Tier 3 package `petgraph_flurry` or `ecs_dod`:
use builtin.iterator.emit_item;
use builtin.{Tuple, usize, void}
use collections_ext.{GraphErr, GraphView, MutGraph};
use std.mem.{AllocErr, Allocator, DefaultAllocator};

-- Generic BFS/DFS visit over any GraphView with zero iterator heap allocation:
inline fn visit_neighbors(graph: *G, start: G.as(GraphView).NodeId, visit: %c fn(G.as(GraphView).NodeId))
where
    G :- GraphView,
    c: Type.vars.Closure,
{
    graph.neighbors(start)# {
        emit_item<Tuple<G.as(GraphView).EdgeId, G.as(GraphView).NodeId>>(pair) => {
            let (_edge, next_node) = pair;
            visit(next_node);
        },
    }
}
```
