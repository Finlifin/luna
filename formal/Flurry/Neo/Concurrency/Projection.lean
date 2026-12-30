import Flurry.Neo.Core
import Flurry.Neo.Concurrency.Transport

namespace Flurry.Neo.Concurrency

def Span.basePtr (s : Span) : Ptr := ⟨s.storage, s.generation, s.start⟩

/-- Program-wide object identities. A bare machine address would lose the
generation, range and epoch. An injective ghost encoding is independent of
the finite addresses that actually reside in host registers. -/
structure Names where
  encode : Object → Nat
  injective : ∀ a b, encode a = encode b → a = b

/-- Flow's atomic operation packet uses separate op and order tags. The
Core trace has no event for an ordinary nonvolatile access. Therefore graph
validation must take place before this projection. Failure to represent an
operation is distinct from a silent memory event. -/
def observe (names : Names) (e : Event) : Option (List Flurry.Neo.Event) :=
  match e.action with
  | .plain s (.read v) true | .plain s (.moveOut v) true =>
      some [.volatileRead s.basePtr s.width v]
  | .plain s (.write v) true => some [.volatileWrite s.basePtr s.width v]
  | .atomic a => do
      if a.cmd.initializes then return []
      let code ← a.cmd.flowOpcode
      let old := if a.cmd.reads then a.old else 0
      return [.atomic e.thread (names.encode a.object) code a.cmd.order.flowCode old a.after]
  | .fence ord => some [.atomic e.thread 0 7 ord.flowCode 0 0]
  | .compilerFence ord => some [.atomic e.thread 0 8 ord.flowCode 0 0]
  | _ => some []

/-- Memory-channel projection only. Scheduling, external operations and
cleanup are validated by the surrounding operational model. -/
def memoryChannel : Flurry.Neo.Event → Bool
  | .volatileRead .. | .volatileWrite .. | .atomic .. => true
  | _ => false

namespace History

variable {ι : Type} (h : History ι) (names : Names)

def project : List ι → Option Trace
  | [] => some []
  | i :: tail => do
      let here ← observe names (h.event i)
      let rest ← project tail
      return here ++ rest

/-- Every dynamic event appears once, with all predecessors already seen.
There is no assumption of a serialization of relaxed reads by this list. -/
def Listing (order : List ι) : Prop :=
  order.Nodup ∧ (∀ i, i ∈ order) ∧
  ∀ (before after : List ι) (i j : ι), order = before ++ (j :: after) →
    h.HB i j → i ∈ before

def Explains (order : List ι) (trace : Trace) : Prop :=
  h.Consistent ∧ h.Listing order ∧ h.project names order = some (trace.filter memoryChannel)

theorem retime_project (clock : Clock) (order : List ι) :
    (h.retime clock).project names order = h.project names order := by
  induction order with
  | nil => rfl
  | cons i rest ih =>
    have same : observe names ((h.retime clock).event i) = observe names (h.event i) := rfl
    simp only [project, same, ih]

theorem Explains.retime {g : History ι} {n : Names} {order : List ι} {t : Trace}
    (e : g.Explains n order t) (clock : Clock) : (g.retime clock).Explains n order t := by
  refine ⟨e.1.retime clock, ⟨e.2.1.1, e.2.1.2.1, ?_⟩, ?_⟩
  · intro before after i j cut edge
    exact e.2.1.2.2 before after i j cut ((g.retime_hb clock).mp edge)
  · rw [g.retime_project]
    exact e.2.2

theorem Explains.same_observations {g : History ι} {n : Names} {order : List ι}
    {s t : Trace} (e : g.Explains n order s)
    (eq : s.filter memoryChannel = t.filter memoryChannel) :
    g.Explains n order t :=
  ⟨e.1, e.2.1, e.2.2.trans (congrArg some eq)⟩

theorem Explains.unique_channel {g : History ι} {n : Names} {order : List ι}
    {s t : Trace} (a : g.Explains n order s) (b : g.Explains n order t) :
    s.filter memoryChannel = t.filter memoryChannel :=
  Option.some.inj (a.2.2.symm.trans b.2.2)

end History
end Flurry.Neo.Concurrency
