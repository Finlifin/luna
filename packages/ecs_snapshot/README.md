# Saving and replaying ECS simulations

Choose a checkpoint after a complete simulation tick. Run all systems,
drain structural commands and account for any remaining events. Record
the tick number and a canonical byte sequence for the state needed to
resume. The application owns that encoding and its schema number.

Include live assignments, reservation ownership, entity generations,
pending inputs, random generator state and clock backlog when they affect
the next tick. Use stable IDs or remap references on load. Rebuild derived
data such as flow fields from the saved terrain. Raw pointers, allocator
handles and the native layout of a world are unsuitable for a save file.

## Frame format

All numbers use little-endian byte order. For N payload bytes, allocate
N + 28 bytes with checked arithmetic. Pass exactly the prefix returned by
`save` to `restore`.

| Offset | Width | Contents |
|---|---|---|
| 0 | 4 | ASCII ECS1 |
| 4 | 4 | Application schema number |
| 8 | 8 | Last completed tick |
| 16 | 8 | N |
| 24 | N | Application state |
| 24 + N | 4 | CRC32C over all preceding bytes |

`restore` requires an exact-size destination. It checks the whole frame
before copying, returns the saved tick and supports overlapping buffers.
The checksum detects accidental damage. Validate application invariants
before installing decoded state in the world.

## Input ordering

Keep the input log separately. Pass the restored tick as `after` and the
last desired tick as `through`. The log must cover only that interval,
excluding `after`, in nondecreasing tick order. `replay` validates it
before calling the step function once per tick, including empty ticks.
Treat the log as immutable. Apply equal-tick inputs in slice order and
use the same system order, tie breaks and random seed as live execution.
