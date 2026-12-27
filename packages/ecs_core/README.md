# ECS simulation packages

Keep the world in the application. Use one `Entities<P>` per population
and one `Components<C>` per optional component. The primary payload P
contains data shared by every member of that population. Both stores
retain the allocator parameters and error rows of `slot_map`.

- Spawn with `entities.insert(payload)`. An `Entity` identifies a slot and
  generation within that population only. Keep columns paired with their
  owner. Check `entities.contains(id)` before attaching external IDs.
- `join(entities.ref, column.ref, system_fn)` scans the dense component
  column once. The repeatable callback receives the live ID and pointers to both
  payloads. It may update them in place. Keep pointers local to the call
  and defer insertions and removals until the pass finishes.
- `entities.remove(id)` hides that generation from joins immediately.
  Direct column access can still see the old value. Call
  `column.prune_dead(entities.ref)` on each column to release it.
  Swap removal changes iteration order. Use an explicit tie breaker
  for contested work.

## Driving a simulation

`ecs_time.FixedClock.new(period_ns)` rejects zero. Pass elapsed nanoseconds,
a tick budget and a callback to `advance`. Ticks start at one. Excess time
stays queued, so passing zero elapsed time drains backlog. Arithmetic
overflow leaves the clock unchanged and invokes no callbacks. Run systems
in the desired order within each tick and apply deferred changes afterward.

`ecs_grid.Grid.new(width, height, levels)` rejects empty and overflowing
volumes. Indices vary fastest along X, then Y, then Z. `neighbors` visits
valid faces in −X, +X, −Y, +Y, −Z, +Z order and ignores invalid origins.
`faces(cell)` yields the same cells as a step iterator.
`Cell.toward` takes one axis-aligned step on open terrain or stays at the
goal. The application decides which faces are traversable.

Use `join_pair(entities.ref, left.ref, right.ref, visit)` for the intersection
of two distinct columns. The first column determines traversal order. Put
the smaller column first. The callback receives the live entity ID and
pointers to the primary payload and both components, in that order.
