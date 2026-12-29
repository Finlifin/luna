import Flurry.Neo.Runtime.Lifecycle
import Flurry.Neo.Concurrency.Order

/-!
Scope protocol from proposal 0015 v0.1 §4. This is the contract for the
spawn thunk and its scheduler. The direct ABI does not itself implement
waiter registration, I/O cancellation or thread-safe dispatch.
-/
namespace Flurry.Neo.Runtime.Async

abbrev Signal := Concurrency.Action

structure Waiter where
  caller : Nat
  token : Nat
  deriving DecidableEq, Repr

/-- One Future handle, one consumer. Slot indices stay affine across all
payload moves, even when two distinct results have equal contents. -/
inductive Slot where
  | pending
  | parked (w : Waiter)
  | ready (payload : Nat)
  | scheduled (w : Waiter) (payload : Nat)
  | detached
  | delivered
  | discarded
  | withdrawn
  deriving DecidableEq, Repr

inductive OutcomeRoute where
  | register (w : Waiter)
  | deliver (payload : Nat)
  | enqueue (w : Waiter) (payload : Nat)
  | store (payload : Nat)
  | drop (payload : Nat)
  | forget
  deriving DecidableEq, Repr

def waitFor (w : Waiter) : Slot → Option (Slot × OutcomeRoute)
  | .pending => some (.parked w, .register w)
  | .ready payload => some (.delivered, .deliver payload)
  | _ => none

def publish (payload : Nat) : Slot → Option (Slot × OutcomeRoute)
  | .pending => some (.ready payload, .store payload)
  | .parked w => some (.scheduled w payload, .enqueue w payload)
  | .detached => some (.discarded, .drop payload)
  | _ => none

def forget : Slot → Option (Slot × OutcomeRoute)
  | .pending => some (.detached, .forget)
  | .ready payload => some (.discarded, .drop payload)
  | _ => none

def wake (caller : Nat) : Slot → Option (Slot × OutcomeRoute)
  | .scheduled w payload =>
    if caller = w.caller then some (.delivered, .deliver payload) else none
  | _ => none

/-- Registered suspension ownership belongs to the scheduler until
either wakeup or explicit abandonment succeeds. -/
def abandon (caller : Nat) : Slot → Option (Slot × OutcomeRoute)
  | .parked w => if caller = w.caller then some (.detached, .forget) else none
  | .scheduled w payload =>
    if caller = w.caller then some (.discarded, .drop payload) else none
  | _ => none

theorem no_lost_wakeup (w : Waiter) (payload : Nat) :
    (do
      let (s, _) ← waitFor w .pending
      let (t, _) ← publish payload s
      wake w.caller t) = some (.delivered, .deliver payload) ∧
    (do
      let (s, _) ← publish payload .pending
      waitFor w s) = some (.delivered, .deliver payload) := by
  simp [waitFor, publish, wake]

theorem cancel_race (w : Waiter) (payload : Nat) :
    (do
      let (s, _) ← abandon w.caller (.parked w)
      publish payload s) = some (.discarded, .drop payload) ∧
    (do
      let (s, _) ← publish payload (.parked w)
      abandon w.caller s) = some (.discarded, .drop payload) := by
  simp [publish, abandon]

def Slot.consumed : Slot → Nat
  | .delivered | .discarded => 1
  | _ => 0

def OutcomeRoute.consumes : OutcomeRoute → Nat
  | .drop _ | .deliver _ => 1
  | _ => 0

inductive Action where
  | register (w : Waiter)
  | complete (payload : Nat)
  | detach
  | resume (caller : Nat)
  | cancelWait (caller : Nat)

def step : Action → Slot → Option (Slot × OutcomeRoute)
  | .register w => waitFor w
  | .complete payload => publish payload
  | .detach => forget
  | .resume caller => wake caller
  | .cancelWait caller => abandon caller

theorem step_consumes {a : Action} {s t : Slot} {r : OutcomeRoute}
    (h : step a s = some (t, r)) :
    s.consumed + r.consumes = t.consumed := by
  cases a <;> cases s <;>
    simp only [step, waitFor, publish, forget, wake, abandon] at h
  all_goals
    first
    | contradiction
    | split at h <;> cases h <;> rfl
    | cases h; rfl

inductive Run : Slot → List OutcomeRoute → Slot → Prop where
  | nil (s) : Run s [] s
  | cons {s t u a r rs} : step a s = some (t, r) → Run t rs u → Run s (r :: rs) u

theorem resource_balance {s t : Slot} {rs} (h : Run s rs t) :
    s.consumed + (rs.map OutcomeRoute.consumes).sum = t.consumed := by
  induction h with
  | nil => simp
  | cons e _ ih =>
    simp only [List.map_cons, List.sum_cons, ← Nat.add_assoc, step_consumes e, ih]

theorem at_most_once {s t : Slot} {rs} (h : Run s rs t) :
    (rs.map OutcomeRoute.consumes).sum ≤ 1 := by
  have eq := resource_balance h
  have ht : t.consumed ≤ 1 := by cases t <;> simp [Slot.consumed]
  omega

theorem terminal_stable (a : Action) :
    step a .delivered = none ∧ step a .discarded = none := by
  cases a <;> exact ⟨rfl, rfl⟩

/-- A completed result does not imply completed cleanup. Pending I/O
counts issued requests whose access rights have not been relinquished. -/
structure Child where
  id : Nat
  owner : Nat
  slot : Slot := .pending
  cancelling : Bool := false
  cleanupDone : Bool := false
  outstanding : List Nat := []
  deriving DecidableEq, Repr

def Child.requestCancel (c : Child) : Child × Signal :=
  ({c with cancelling := true}, .cancelRequest c.id)

def Child.dropFuture (c : Child) : Option (Child × OutcomeRoute) := do
  let (s, r) ← forget c.slot
  return ({c with slot := s}, r)

theorem detach_does_not_cancel (id tid : Nat) :
    Child.dropFuture {id, owner := tid} =
      some ({id, owner := tid, slot := .detached}, .forget) := rfl

def Child.issue (c : Child) (ticket : Nat) : Option Child :=
  if c.cleanupDone = false ∧ ticket ∉ c.outstanding then
    some {c with outstanding := ticket :: c.outstanding}
  else none

def Child.retireIO (c : Child) (ticket : Nat) : Option Child :=
  if ticket ∈ c.outstanding then some {c with outstanding := c.outstanding.erase ticket}
  else none

/-- Cancellation can complete without manufacturing a payload. This path
requires release of the Future and of any pending waiter. If publication
won first, the actual payload must instead be delivered or dropped. -/
def Child.confirmStopped (c : Child) (caller : Nat) : Option Child :=
  if c.cancelling = true ∧ caller = c.owner ∧ c.slot = .detached then
    some {c with slot := .withdrawn}
  else none

theorem withdrawn_cannot_publish (payload : Nat) : publish payload .withdrawn = none := rfl

def Slot.settled (s : Slot) : Bool := decide (s.consumed = 1 ∨ s = .withdrawn)

def Child.finishCleanup (c : Child) (caller : Nat) : Option Child :=
  if caller = c.owner ∧ c.cleanupDone = false ∧ c.slot.settled = true then
    some {c with cleanupDone := true}
  else none

def Child.reclaimable (c : Child) : Bool :=
  c.cleanupDone && c.outstanding.isEmpty && c.slot.settled

theorem cancel_gives_no_lease (c : Child) :
    c.requestCancel.1.reclaimable = c.reclaimable := rfl

theorem cannot_issue_after_drain (c : Child) (h : c.reclaimable = true) (ticket : Nat) :
    c.issue ticket = none := by
  have done := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp h).1).1
  simp [Child.issue, done]

structure Scope where
  children : List Child := []
  closing : Bool := false
  deriving DecidableEq, Repr

def Scope.spawn (s : Scope) (id tid : Nat) : Option (Scope × Signal) :=
  if s.closing = true ∨ id ∈ s.children.map Child.id then none
  else some ({s with children := {id, owner := tid} :: s.children}, .publish (.spawn id))

def Scope.close (s : Scope) (early : Bool) : Scope × List Signal :=
  let events := if early then s.children.map (fun c => c.requestCancel.2) else []
  let cs := if early then s.children.map (fun c => c.requestCancel.1) else s.children
  (⟨cs, true⟩, events)

def Scope.collect (s : Scope) : Option (List Signal) :=
  if s.closing && s.children.all Child.reclaimable then
    some (s.children.map (fun c => .receive (.drained c.id)))
  else none

theorem scope_safe_to_destroy {s : Scope} {events : List Signal}
    (h : s.collect = some events) :
    s.closing = true ∧ ∀ c ∈ s.children,
      c.cleanupDone = true ∧ c.outstanding = [] ∧ (c.slot.consumed = 1 ∨ c.slot = .withdrawn) := by
  unfold Scope.collect at h
  split at h
  · rename_i ready
    obtain ⟨closed, cs⟩ := Bool.and_eq_true_iff.mp ready
    refine ⟨closed, ?_⟩
    intro c hc
    have ok := List.all_eq_true.mp cs c hc
    simpa [Child.reclaimable, Slot.settled, and_assoc] using ok
  · contradiction

theorem no_registration_after_close (s : Scope) (early : Bool) (id tid : Nat) :
    (s.close early).1.spawn id tid = none := by simp [Scope.spawn, Scope.close]

/-- Order through a particular ticket, even when await took the ready
path. A drain ticket is required to order work after publication. -/
theorem handoff {ι : Type} {h : Concurrency.History ι}
    {start pub recv finish : ι} {t : Concurrency.Ticket}
    (a : h.SB start pub) (b : h.act pub = .publish t)
    (c : h.act recv = .receive t) (d : h.SB recv finish) :
    h.HB start finish :=
  .trans (.sb a) (.trans (.sw (.inl ⟨t, b, c⟩)) (.sb d))

theorem cancel_not_publication (id : Nat) (a : Signal) :
    ¬ Concurrency.Action.HandsOff (.cancelRequest id) a := by
  simp [Concurrency.Action.HandsOff]

end Flurry.Neo.Runtime.Async
