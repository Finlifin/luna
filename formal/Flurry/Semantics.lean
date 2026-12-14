import Flurry.Heap

/-! A typed, finite fragment of host execution after instantiation.
    The Lean functions in bind represent substitution for local bindings. -/
namespace Flurry

/-- Each layer retains its own null. -/
inductive OptionalValue (α : Type) where
  | present (value : α)
  | absent
  deriving DecidableEq, Repr

/-- E is the already selected error row, including its payloads. -/
inductive Fallible (E α : Type) where
  | value (v : α)
  | error (e : E)
  deriving DecidableEq, Repr

inductive Verdict where
  | pass | reject | lost
  deriving DecidableEq, Repr

inductive Event where
  | read (r : Ref)
  | write (r : Ref)
  | kill (r : Ref)
  | check (label : String) (verdict : Verdict)
  | abort
  deriving DecidableEq, Repr

/-- A fault records an invalid access in the model. A failed check is a
    synchronous stop, even if the monitor lost its evidence. -/
inductive Stop where
  | fault
  | failed (label : String)
  | abort
  deriving DecidableEq, Repr

inductive Exit (α : Type) where
  | ok (v : α)
  | stop (s : Stop)
  deriving DecidableEq, Repr

structure Obs (α : Type) where
  exit : Exit α
  heap : Heap
  trace : List Event

variable {α β E : Type}

def Obs.prepend (es : List Event) (o : Obs α) : Obs α :=
  { o with trace := es ++ o.trace }

inductive Prim : Type → Type 1 where
  | read (r : Ref) : Prim Nat
  | write (r : Ref) (v : Nat) : Prim Unit
  | kill (r : Ref) : Prim Unit
  | check (label : String) (verdict : Verdict) : Prim Unit
  | abort {α : Type} : Prim α

def inspect (r : Ref) (h : Heap) : Obs Nat :=
  match h r.slot with
  | .empty => ⟨.stop .fault, h, []⟩
  | .half c | .full c =>
    if c.generation = r.generation then ⟨.ok c.value, h, [.read r]⟩
    else ⟨.stop .fault, h, []⟩

def change (r : Ref) (op : Cell → Piece) (event : Event) (h : Heap) : Obs Unit :=
  match h r.slot with
  | .full c =>
    if c.generation = r.generation then ⟨.ok (), put h r.slot (op c), [event]⟩
    else ⟨.stop .fault, h, []⟩
  | _ => ⟨.stop .fault, h, []⟩

def Prim.eval : Prim α → Heap → Obs α
  | .read r, h => inspect r h
  | .write r v, h => change r (fun c => .full (c.write v)) (.write r) h
  | .kill r, h => change r (fun _ => .empty) (.kill r) h
  | .check l v, h =>
    ⟨if v = .pass then .ok () else .stop (.failed l), h, [.check l v]⟩
  | .abort, h => ⟨.stop .abort, h, [.abort]⟩

inductive Cmd : Type → Type 1 where
  | ret {α : Type} (v : α) : Cmd α
  | step {α : Type} (op : Prim α) : Cmd α
  | bind {α β : Type} (first : Cmd α) (next : α → Cmd β) : Cmd β
  /-- Finite external nondeterminism. A concrete if selects only one arm. -/
  | choice {α : Type} (left right : Cmd α) : Cmd α

instance : Monad Cmd where
  pure := Cmd.ret
  bind := Cmd.bind

/-- Only ordinary delivery enters the continuation. Error elimination
    and optional elimination take place explicitly inside that continuation. -/
def advance (k : α → Heap → List (Obs β)) (o : Obs α) : List (Obs β) :=
  match o.exit with
  | .stop s => [⟨.stop s, o.heap, o.trace⟩]
  | .ok x => (k x o.heap).map (Obs.prepend o.trace)

def run {α : Type} : Cmd α → Heap → List (Obs α)
  | .ret v, h => [⟨.ok v, h, []⟩]
  | .step op, h => [op.eval h]
  | .choice l r, h => run l h ++ run r h
  | .bind c k, h => (run c h).flatMap (advance (fun x => run (k x)))

theorem progress (c : Cmd α) (h : Heap) : ∃ o, o ∈ run c h := by
  induction c generalizing h with
  | ret | step => simp [run]
  | choice l r ih _ =>
    obtain ⟨o, ho⟩ := ih h
    exact ⟨o, List.mem_append_left _ ho⟩
  | bind c k ih ik =>
    obtain ⟨⟨e, m, tr⟩, ho⟩ := ih h
    cases e with
    | stop s => exact ⟨_, List.mem_flatMap.mpr ⟨_, ho, List.mem_singleton_self _⟩⟩
    | ok x =>
      obtain ⟨o, hx⟩ := ik x m
      exact ⟨_, List.mem_flatMap.mpr ⟨_, ho, List.mem_map.mpr ⟨_, hx, rfl⟩⟩⟩

/-- The continuation includes the rest of the current return boundary. -/
def propagate (c : Cmd (Fallible E α)) (k : α → Cmd (Fallible E β)) :
    Cmd (Fallible E β) :=
  .bind c fun
    | .value x => k x
    | .error e => .ret (.error e)

def handleError (c : Cmd (Fallible E α)) (recover : E → Cmd α) : Cmd α :=
  .bind c fun
    | .value x => .ret x
    | .error e => recover e

/-- Already elaborated live cleanup obligations, in declaration order.
    Traps have no invented normal return edge. -/
def scope (body : Cmd α) (live : List (Cmd Unit)) : Cmd α :=
  .bind body fun v => live.foldl (fun rest drop => .bind drop fun _ => rest) (.ret v)

/-- One direct-passing installation for a copyable scalar. The body sees
    the installed value, so requests never rerun the provider. -/
def install (provide : Cmd Nat) (body : Nat → Cmd α) : Cmd α :=
  .bind provide body

end Flurry
