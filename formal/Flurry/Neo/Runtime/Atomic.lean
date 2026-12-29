import Flurry.Neo.Runtime.Lifecycle
import Flurry.Neo.Flow.Access
import Flurry.Neo.Concurrency.Order

/-!
The synthetic continuation CAS enters FlowIR through RtFlowBuilder.atomic_cas32.
The writable expected-value slot belongs to the caller. On failure its write
is observable in memory, but there is no atomic modification of the state.
-/
namespace Flurry.Neo.Runtime

def casPacket (addr slot desired : Flow.Val) : Flow.Packet :=
  { inputs := [addr,slot,desired], outputs := [2], stateIn := [0], stateOut := [0]
    aux := [Flow.AtomicOp.cmpxchg.code, 4, Flow.AtomicOrdering.acq_rel.code,
      Flow.AtomicOrdering.acquire.code] }

def casNode : Flow.Node :=
  { op := .atomic_op, flags := .io, ty := 2
    packet := some (casPacket (.arg 0) (.arg 1) (.arg 2)) }

theorem cas_legal :
    (casPacket (.arg 0) (.arg 1) (.arg 2)).atomicValid = true ∧
      casNode.linear ({} : Flow.Graph) = true := by decide

def FlowCAS (m : Memory) (tid : Nat) (weakChoice : Bool) (state expected : Ptr) :=
  Flow.atomicAccess m tid weakChoice casNode [.ptr state, .ptr expected, .bits 32 0]

/-- Exact reduction of the generic Flow implementation at the generated
opcode, byte width, ordering, operand shape and desired value RUNNING. -/
def casResult (m : Memory) (tid : Nat) (state expected : Ptr) (old want : Nat) :
    Except Fault Flow.Action := do
  if want == old && true then
    let m' ← Flow.checked (m.write state 4 4 0)
    return ⟨.bits 1 1, m', [.atomic tid state.addr 3 3 old 0]⟩
  else
    let m' ← Flow.checked (m.write expected 4 1 old)
    return ⟨.bits 1 0, m', [.atomic tid state.addr 3 1 old old]⟩

def casBody (m : Memory) (tid : Nat) (state expected : Ptr) : Except Fault Flow.Action := do
  let old ← Flow.checked (m.read state 4 4)
  let want ← Flow.checked (m.read expected 4 1)
  casResult m tid state expected old want

theorem cas_specialization (m : Memory) (tid : Nat) (weakChoice : Bool) (p slot : Ptr) :
    FlowCAS m tid weakChoice p slot = casBody m tid p slot := rfl

theorem flow_claim_success {f g : Frame} {tid : Nat} {phase : Phase} {slot : Ptr}
    {m m' : Memory} (choice : Bool) (take : claim tid phase f = some g)
    (state : m.read (f.ptr.advance 168) 4 4 = some f.phase.code)
    (expected : m.read slot 4 1 = some phase.code)
    (write : m.write (f.ptr.advance 168) 4 4 0 = some m') :
    FlowCAS m tid choice (f.ptr.advance 168) slot =
      .ok ⟨.bits 1 1, m', [.atomic tid (f.ptr.advance 168).addr 3 3 f.phase.code g.phase.code]⟩ ∧
      loadField m' f.ptr .continuation 10 = some g.phase.code := by
  obtain ⟨_, rfl, rfl⟩ := claim_iff.mp take
  constructor
  · rw [cas_specialization, casBody, state, expected]
    change casResult m tid (f.ptr.advance 168) slot f.phase.code f.phase.code = _
    rw [casResult, write]
    cases f.phase <;> rfl
  · rw [load_cont_state, Memory.read_write write] <;> rfl

theorem flow_claim_failure {f : Frame} {tid : Nat} {phase : Phase} {slot : Ptr}
    {m m' : Memory} (choice : Bool) (different : phase ≠ f.phase)
    (state : m.read (f.ptr.advance 168) 4 4 = some f.phase.code)
    (expected : m.read slot 4 1 = some phase.code)
    (write : m.write slot 4 1 f.phase.code = some m') :
    FlowCAS m tid choice (f.ptr.advance 168) slot =
      .ok ⟨.bits 1 0, m', [.atomic tid (f.ptr.advance 168).addr 3 1 f.phase.code f.phase.code]⟩ ∧
      claim tid phase f = none := by
  constructor
  · rw [cas_specialization, casBody, state, expected]
    change casResult m tid (f.ptr.advance 168) slot f.phase.code phase.code = _
    rw [casResult, write]
    generalize f.phase = actual at different ⊢
    cases actual <;> cases phase <;> first | contradiction | rfl
  · simp [claim, claimCAS, Ne.symm different]

/-- Release publication of the answer before continue's second CAS.
The source equality is essential. Equal integer contents do not identify
the publishing suspension. -/
def publication (f : Frame) (p : Phase) : Concurrency.Atomic :=
  ⟨f.stateObject, .store .release p.code, f.phase.code⟩

theorem publish_before_use {ι : Type} {h : Concurrency.History ι}
    {payload pub cas useSite : ι} {f : Frame}
    (before : h.SB payload pub)
    (release : h.act pub = .atomic (publication f .prepared))
    (acquire : h.act cas = .atomic (({f with phase := Phase.prepared} : Frame).attempt .prepared))
    (reads : h.source cas = pub)
    (after : h.SB cas useSite) :
    h.HB payload useSite := by
  refine .trans (.sb before) (.trans (.sw (.inr ?_)) (.sb after))
  unfold Concurrency.History.AtomicSW
  rw [reads]
  refine ⟨?_, ?_, ?_⟩
  · rw [acquire] <;> rfl
  · unfold Concurrency.History.RF Concurrency.History.Reads Concurrency.History.Writes
      Concurrency.History.Same
    rw [reads, release, acquire]
    exact ⟨rfl, rfl, rfl, rfl, rfl⟩
  · unfold Concurrency.History.ReleaseSeq
    refine ⟨?_, ?_, ?_, rfl, Nat.le_refl _, ?_⟩
    · unfold Concurrency.History.Writes; rw [release] <;> rfl
    · rw [release] <;> rfl
    · unfold Concurrency.History.Writes; rw [release] <;> rfl
    · intro x _ _ lt le
      exact False.elim ((Nat.not_lt_of_ge le) lt)

end Flurry.Neo.Runtime
