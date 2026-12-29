import Flurry.Neo.Concurrency.Litmus
import Flurry.Neo.Concurrency.Serial
import Flurry.Neo.Concurrency.Projection

/-!
Execution graphs for Proposal 0015 v0.1, with the §5 read-side rule for
failed compare-exchange. Use History.Consistent before projecting to Core
memory observations with History.Explains. A lost volatile or atomic event
must change the channel, except where the observation itself is identical.
Graph acceptance only establishes the stated clauses. The proposal does
not settle weak fences, mixed SC reads, out-of-thin-air cycles, fairness
or the optimization consequences of a contract violation.
-/
