# ecs_schedule

Declare the resource names once as fields on a struct. A schedule executes
each callback immediately and returns its zero-based conflict batch.
Commands remain queued until the consuming finish call.

```flurry
struct State { position: i32, velocity: i32 }
var tick = Schedule<State, Command>.new();
let movement = tick.ref.step(move_objects, .reads = [.velocity], .writes = [.position]);
let render = tick.ref.step(draw, .reads = [.position]);
let batches = tick.finish(apply_command);
```

Each step accepts a function taking a pointer to an Events queue. Resource
sets are declarations by the caller, with up to 64 names. They determine
batch boundaries for serial execution. They do not prove callback effects.
