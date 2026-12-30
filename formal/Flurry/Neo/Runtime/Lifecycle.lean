import Flurry.Neo.Runtime.Unwind
import Flurry.Neo.Runtime.Evidence
import Flurry.Neo.Memory.Resources
import Flurry.Neo.Concurrency.Atomic

/-!
Transition boundaries of the synthetic runtime in native_pipeline_lower.fl.
A frame has one atomic state word. Owner checks precede compare-exchange.
Yields publish a new suspension, so claiming the same *frame* twice can be
correct. A second successful claim of the same *suspension* is forbidden.
-/
namespace Flurry.Neo.Runtime

inductive Phase where
  | running | suspended | completed | aborted | prepared
  deriving DecidableEq, Repr

def Phase.code : Phase → Nat
  | .running => 0
  | .suspended => 1
  | .completed => 2
  | .aborted => 3
  | .prepared => 4

def Phase.decode : Nat → Option Phase
  | 0 => some .running
  | 1 => some .suspended
  | 2 => some .completed
  | 3 => some .aborted
  | 4 => some .prepared
  | _ => none

theorem state_roundtrip (s : Phase) : Phase.decode s.code = some s := by cases s <;> rfl

structure Pending where
  args : Ptr
  answer : Ptr
  answerBytes : Nat
  operation : Nat
  deriving DecidableEq, Repr

structure Frame where
  ptr : Ptr
  incarnation : Nat
  origin : Nat
  phase : Phase
  pending : Pending
  output : Ptr
  outputBytes : Nat
  cleanup : OwnedStack
  children : List OwnedStack := []
  deriving DecidableEq, Repr

def Frame.stateObject (f : Frame) : Concurrency.Object :=
  ⟨⟨f.ptr.storage, f.ptr.generation, f.ptr.offset + 168, 4⟩, f.incarnation⟩

def claimCAS (expected actual : Phase) : Concurrency.CAS :=
  ⟨expected.code, Phase.running.code, .acqRel, .acquire, false, decide (actual = expected)⟩

def Frame.attempt (f : Frame) (expected : Phase) : Concurrency.Atomic :=
  ⟨f.stateObject, .compare (claimCAS expected f.phase), f.phase.code⟩

theorem attempt_valid (f : Frame) (expected : Phase) :
    (f.attempt expected).Valid := by
  change 0 < 4 ∧ Concurrency.Command.legal f.phase.code (.compare (claimCAS expected f.phase)) = true ∧
    (Concurrency.Command.reads (.compare (claimCAS expected f.phase)) = true → f.phase.code < 256^4) ∧
    (Concurrency.Command.writes (.compare (claimCAS expected f.phase)) = true →
      Concurrency.Command.update (256^4) f.phase.code (.compare (claimCAS expected f.phase)) < 256^4)
  cases f.phase <;> cases expected <;> decide

def claim (caller : Nat) (expected : Phase) (f : Frame) : Option Frame :=
  if caller = f.origin ∧ (claimCAS expected f.phase).succeeded = true
  then some {f with phase := .running}
  else none

theorem claim_iff {caller : Nat} {expected : Phase} {f g : Frame} :
    claim caller expected f = some g ↔
      caller = f.origin ∧ f.phase = expected ∧ {f with phase := Phase.running} = g := by
  by_cases ho : caller = f.origin
  · by_cases hp : f.phase = expected <;> simp [claim, claimCAS, ho, hp]
  · simp [claim, ho]

theorem suspension_linearized {caller : Nat} {f g : Frame}
    (h : claim caller .suspended f = some g) (rival : Nat) :
    claim rival .suspended g = none ∧ claim rival .prepared g = none ∧
    (f.attempt .suspended).after = g.phase.code := by
  obtain ⟨_, hp, rfl⟩ := claim_iff.mp h
  simp [claim, claimCAS, Frame.attempt, Concurrency.Atomic.after,
    Concurrency.Command.update, hp, Phase.code]

/-- In multi-thread mode these are OS thread IDs. The driver substitutes
the constant one in both places only on the single-thread path. -/
def current (singleThread : Bool) (tid : Nat) := if singleThread then 1 else tid

theorem owner_check {owner caller : Nat} (mode : Bool) :
    current mode caller = current mode owner ↔ mode = true ∨ caller = owner := by
  cases mode <;> simp [current]

def nonoverlap (src dst : Ptr) (bytes : Nat) : Prop :=
  src.addr + bytes ≤ dst.addr ∨ dst.addr + bytes ≤ src.addr

instance (src dst : Ptr) (bytes : Nat) : Decidable (nonoverlap src dst bytes) := by
  unfold nonoverlap
  infer_instance

/-- Only ordinary byte-copyable payloads. Zero-byte deliveries do not
dereference either pointer. Affine payloads require a separate transfer. -/
def copyAnswer (m : Memory) (src dst : Ptr) (n : Nat) : Option Memory :=
  if n = 0 then some m
  else if nonoverlap src dst n then m.copyBytes src dst n 1 1
  else none

theorem copy_delivery {m m' : Memory} {src dst : Ptr} {n v : Nat} (positive : n ≠ 0)
    (h : copyAnswer m src dst n = some m') (read : m.read src n 1 = some v) :
    m'.read dst n 1 = some v := by
  rw [copyAnswer, ite_eq_right positive] at h
  split at h
  · exact Memory.copy_value h read
  · contradiction

inductive PrepareResult where
  | failed (reason : Fault) (last : Frame)
  | ready (frame : Frame) (mem : Memory)

/-- Mismatch traps *after* the claim. flurry_rt/osdc_lifecycle.fl instead
restores SUSPENDED and reports AnswerSizeMismatch to its library caller. -/
def prepare (caller : Nat) (f : Frame) (m : Memory) (src : Ptr) (size : Nat) :
    PrepareResult :=
  match claim caller .suspended f with
  | none => .failed .badResume f
  | some g =>
    if size ≠ g.pending.answerBytes then .failed .badType g
    else match copyAnswer m src g.pending.answer size with
      | none => .failed .invalidMemory g
      | some m' => .ready {g with phase := .prepared} m'

theorem prepare_spec {caller size : Nat} {f g : Frame} {m m' : Memory} {src : Ptr}
    (h : prepare caller f m src size = .ready g m') :
    caller = f.origin ∧ f.phase = .suspended ∧ size = f.pending.answerBytes ∧
      g = {f with phase := Phase.prepared} ∧
      copyAnswer m src f.pending.answer size = some m' := by
  unfold prepare at h
  cases hc : claim caller .suspended f with
  | none => rw [hc] at h; contradiction
  | some x =>
    rw [hc] at h
    obtain ⟨ho, hp, rfl⟩ := claim_iff.mp hc
    by_cases hz : size = f.pending.answerBytes
    · cases he : copyAnswer m src f.pending.answer size with
      | none => simp [← hz, he] at h
      | some mm =>
        simp [← hz, he] at h
        obtain ⟨rfl, rfl⟩ := h
        exact ⟨ho, hp, hz, rfl, rfl⟩
    · simp [hz] at h

theorem prepare_then_drive {caller size : Nat} {f g : Frame} {m m' : Memory} {src : Ptr}
    (h : prepare caller f m src size = .ready g m') :
    claim caller .prepared g = some {f with phase := Phase.running} ∧
      claim caller .suspended g = none := by
  obtain ⟨ho, _, _, rfl, _⟩ := prepare_spec h
  simp [claim, claimCAS, ho]

theorem prepare_delivers {caller size v : Nat} {f g : Frame} {m m' : Memory} {src : Ptr}
    (h : prepare caller f m src size = .ready g m') (hn : size ≠ 0)
    (read : m.read src size 1 = some v) :
    m'.read g.pending.answer size 1 = some v := by
  obtain ⟨_, _, _, rfl, cp⟩ := prepare_spec h
  exact copy_delivery hn cp read

/-- Drive tests for suspension before completion. Copy precedes retirement.
The child stack remains owned on suspension. -/
inductive DriveResult where
  | pending (frame : Frame)
  | returned (output : Memory) (snapshot : Lease)
  | failed (reason : Fault) (actions : List CancelAction)

def driveReturn (f : Frame) (m : Memory) (out : Ptr) : DriveResult :=
  match f.phase with
  | .suspended => .pending f
  | .completed =>
    match copyAnswer m f.output out f.outputBytes with
    | none => .failed .invalidMemory []
    | some m' => .returned m' f.cleanup.lease
  | _ => .failed .abort (cancel (f.cleanup :: f.children)).actions

/-- During a forwarded operation, the parent borrows the child's three
buffers. It owns cancellation for the whole child chain until resumption. -/
def forward (caller : Nat) (parent child : Frame) : Option (Frame × Frame) := do
  let held ← claim caller .suspended child
  let p := {parent with
    pending := held.pending, phase := Phase.suspended
    children := held.cleanup :: held.children}
  return (p, held)

def forwardReturn (parent held : Frame) : Frame × Frame :=
  ({parent with children := []}, {held with phase := .prepared})

theorem forward_preserves_buffers {caller : Nat} {parent child p held : Frame}
    (h : forward caller parent child = some (p, held)) :
    p.pending = child.pending ∧ p.children = child.cleanup :: child.children ∧
      p.phase = .suspended ∧ held.phase = .running ∧
      (forwardReturn p held).2.pending = child.pending := by
  cases hc : claim caller .suspended child with
  | none => simp [forward, hc] at h
  | some x =>
    simp [forward, hc] at h
    obtain ⟨_, _, rfl⟩ := claim_iff.mp hc
    obtain ⟨rfl, rfl⟩ := h
    exact ⟨rfl, rfl, rfl, rfl, rfl⟩

/-- Abstract side-state distinguishes RUNNING after an actual switch from
RUNNING while an owner has claimed the token but has not copied the answer.
Only the former can yield. No extra field is required in the frame. -/
inductive Control where
  | executing | parked | held | prepared | terminal
  deriving DecidableEq, Repr

inductive ControlStep : Control → Option Event → Control → Prop where
  | suspend (e op : Nat) (xs : List Value) :
      ControlStep .executing (some (.request e op xs)) .parked
  | resume (token : Nat) (v : Value) : ControlStep .parked (some (.resume token v)) .held
  | abandon (token : Nat) : ControlStep .parked (some (.abandon token)) .terminal
  | publish : ControlStep .held none .prepared
  | enter : ControlStep .prepared none .executing
  | complete : ControlStep .executing none .terminal
  | failure : ControlStep .held none .terminal

def countClaim : Option Event → Nat
  | some (.resume ..) | some (.abandon _) => 1
  | _ => 0

def countYield : Option Event → Nat
  | some (.request ..) => 1
  | _ => 0

def Control.right : Control → Nat
  | .parked => 1
  | _ => 0

inductive ControlRun : Control → List (Option Event) → Control → Prop where
  | nil (s) : ControlRun s [] s
  | cons {s t u ev rest} : ControlStep s ev t → ControlRun t rest u →
      ControlRun s (ev :: rest) u

theorem one_shot_accounting {s t : Control} {es : List (Option Event)}
    (h : ControlRun s es t) :
    s.right + (es.map countYield).sum = (es.map countClaim).sum + t.right := by
  induction h with
  | nil => simp
  | cons step _ ih =>
    cases step <;> simp [Control.right, countYield, countClaim] at * <;> omega

theorem no_duplicate_decision {s t : Control} {es : List (Option Event)}
    (h : ControlRun s es t) (quiet : (es.map countYield).sum = 0) :
    (es.map countClaim).sum ≤ 1 := by
  have a := one_shot_accounting h
  cases s <;> simp [Control.right] at a <;> omega

end Flurry.Neo.Runtime
