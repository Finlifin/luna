import Flurry.Neo.IIR.Dispatch
import Flurry.Neo.IIR.Scalar

namespace Flurry.Neo.IIR

def need (f : Fault) {α : Type} (x : Option α) : Except Fault α :=
  match x with
  | some a => .ok a
  | none => .error f

def asBool : Value → Except Fault Bool
  | .bits 1 0 => .ok false
  | .bits 1 1 => .ok true
  | _ => .error .badType

def boolValue (b : Bool) : Value := .bits 1 (if b then 1 else 0)

/-- Scalar memory and pointers use different accessors, preserving
provenance across a spill and reload of a pointer. -/
def load (pool : Pool) (mem : Memory) (addr : Ptr) (t : Ty) : Except Fault Value := do
  let layout ← need .badType (pool.layout? t)
  match ← need .badType (pool.kind? t) with
  | .pointer _ => return .ptr (← need .invalidMemory (mem.readPtr addr layout.alignment))
  | .unit => return .unit
  | k =>
    let w ← need .unsupported k.width?
    let x ← need .invalidMemory (mem.read addr layout.size layout.alignment)
    if w > layout.size * 8 || (t.core == 2 && x > 1) then throw .badType
    return .bits w (x % 2 ^ w)

def store (pool : Pool) (mem : Memory) (addr : Ptr) (t : Ty) (v : Value) : Except Fault Memory := do
  let layout ← need .badType (pool.layout? t)
  match ← need .badType (pool.kind? t), v with
  | .pointer _, .ptr p => need .invalidMemory (mem.writePtr addr layout.alignment p)
  | .unit, .unit => return mem
  | k, .bits w x =>
    if k.width? != some w || x >= 2 ^ w || w > layout.size * 8 then throw .badType
    need .invalidMemory (mem.write addr layout.size layout.alignment x)
  | _, _ => throw .unsupported

structure Activation where
  unitIndex : Nat
  locals : Nat → Option Value := fun _ => none
  addresses : List (Nat × Ptr) := []
  temps : List Ptr := []
  consumed : List (Nat × List Nat) := []
  computed : List (Nat × Value) := []

def Activation.bind (a : Activation) (slot : Nat) (v : Value) : Activation :=
  { a with locals := fun j => if j == slot then some v else a.locals j,
           consumed := a.consumed.filter fun e => e.1 != slot }

@[simp] theorem Activation.read_bind (a : Activation) (i : Nat) (v : Value) :
    (a.bind i v).locals i = some v := by simp [Activation.bind]

theorem Activation.read_other (a : Activation) (i j : Nat) (v : Value) (hne : i ≠ j) :
    (a.bind i v).locals j = a.locals j := by simp [Activation.bind, Ne.symm hne]

def activate (id : Nat) (u : IirUnit) (args env : List Value) : Option Activation := do
  guard (args.length == u.params.length && env.length == u.envParams.length)
  let a : Activation := {unitIndex := id}
  let formals := (u.params.zip args).foldl (fun act (p, v) =>
    match p.slot with
    | none => act
    | some idx => act.bind idx v) a
  return (u.envParams.zip env).foldl (fun act (j, v) => act.bind j v) formals

inductive Signal where
  | normal (v : Value)
  | ret (v : Value)
  | leave (labelId : Nat) (v : Value)
  | again (labelId : Nat)
  | propagate (member : Ty) (payload : Value)
  | resume (v : Value)
  | abandon (answer : Value) (restDepth : Nat)

structure Cursor where
  tree : Inst
  subject : Value
  subjects : List (Nat × Value) := []
  miss : Option (Ty × Value) := none

inductive Control where
  | eval (id : Nat)
  | apply (id : Nat) (i : Inst) (vs : List Value)
  | send (result : Signal)
  | decideAt (cursor : Cursor) (node : Nat)
  | halt (exit : Exit)

inductive Frame where
  | collect (id : Nat) (i : Inst) (doneRev : List Value) (todo : List Nat)
  | choose (yes : Nat) (no : Option Nat)
  | logic (isAnd : Bool) (rhs : Nat)
  | loopBody (labelId body : Nat)
  | call (caller : Nat) (answer : Ty)
  | dispatch (tree : Inst)
  | test (cursor : Cursor) (yes no : Nat)
  | subject (cursor : Cursor) (source next : Nat)
  | bindGuard (fallback : Option Nat)
  | catchResult (i : Inst)
  | catchDispatch (i : Inst) (v : Value)
  | trailing (pat body : Nat) (v : Value)
  | cleanup (normal unwind : List Nat)
  | dropping (saved : Signal) (remaining : List Nat)
  | handler (owner : Nat) (slots : List (Slot × Option Value))
  | install (body : Nat) (slot : Slot) (remaining : List Slot) (ready : List (Slot × Option Value))
  | remember (id : Nat)
  | arm (token : Nat)
  | usingPool (provider acquire release : Value)

structure Pending where
  owner : Nat
  mode : EffectABI
  suspended : List Frame

structure State where
  ctrl : Control
  mem : Memory
  stack : List Frame := []
  active : Nat := 0
  acts : Nat → Activation := fun _ => {unitIndex := 0}
  nextId : Nat := 1
  pending : List (Nat × Pending) := []

def State.act (s : State) : Activation := s.acts s.active

def State.setAct (s : State) (a : Activation) : State :=
  { s with acts := fun j => if j == s.active then a else s.acts j }

def State.read (s : State) (pool : Pool) (u : IirUnit) (idx : Nat) : Except Fault Value := do
  if s.act.consumed.contains (idx, []) then throw .invalidMemory
  let ty ← need .invalidIR u.locals[idx]?
  if let some p := s.act.addresses.lookup idx then load pool s.mem p ty
  else need .invalidMemory (s.act.locals idx)

def State.write (s : State) (pool : Pool) (u : IirUnit) (idx : Nat) (v : Value) :
    Except Fault State := do
  let ty ← need .invalidIR u.locals[idx]?
  let s' := s.setAct (s.act.bind idx v)
  if let some p := s.act.addresses.lookup idx then
    return {s' with mem := ← store pool s.mem p ty v}
  return s'

def State.bindAll (s : State) (pool : Pool) (u : IirUnit) (xs : Bindings) : Except Fault State :=
  xs.foldlM (fun st (idx, v) => st.write pool u idx v) s

def State.address (s : State) (pool : Pool) (u : IirUnit) (idx : Nat) : Except Fault (State × Ptr) := do
  if let some p := s.act.addresses.lookup idx then return (s, p)
  let ty ← need .invalidIR u.locals[idx]?
  let layout ← need .badType (pool.layout? ty)
  let (mem, p) ← need .invalidMemory (s.mem.alloc layout.size layout.alignment)
  let mem' ← match s.act.locals idx with
    | some v => store pool mem p ty v
    | none => pure mem
  let s' := s.setAct {s.act with addresses := (idx, p) :: s.act.addresses}
  return ({s' with mem := mem'}, p)

/-- Free the storage of an activation only once its exit signal has
passed all lexical cleanup frames. Reuse cannot revive an escaped pointer. -/
def State.release (s : State) : Except Fault State := do
  let owned := s.act.temps ++ s.act.addresses.map Prod.snd
  let mem ← owned.foldlM (fun m p => need .invalidMemory (m.free p)) s.mem
  let cleared := s.setAct {unitIndex := s.act.unitIndex}
  return {cleared with mem}

abbrev StepM := Except Fault (Trace × State)

def deliver (s : State) (result : Signal) (trace : Trace := []) : StepM :=
  .ok (trace, {s with ctrl := .send result})

def give (s : State) (v : Value) (trace : Trace := []) : StepM := deliver s (.normal v) trace

def evalAt (s : State) (i : Nat) : StepM := .ok ([], {s with ctrl := .eval i})

def push (s : State) (k : Frame) (i : Nat) : StepM :=
  evalAt {s with stack := k :: s.stack} i

def decideAt (s : State) (cursor : Cursor) (node : Nat) : StepM :=
  .ok ([], {s with ctrl := .decideAt cursor node})

def halt (s : State) (exit : Exit) (trace : Trace := []) : StepM :=
  .ok (trace, {s with ctrl := .halt exit})

def collect (s : State) (id : Nat) (i : Inst) (doneRev : List Value) : List Nat → StepM
  | [] => .ok ([], {s with ctrl := .apply id i doneRev.reverse})
  | j :: js => push s (.collect id i doneRev js) j

def drops (s : State) (saved : Signal) : List Nat → StepM
  | [] => deliver s saved
  | d :: ds => push s (.dropping saved ds) d

def service (p : Program) (s : State) (op : Service) (args : List Value)
    (events : Trace := []) : StepM := do
  let o ← need .unsupported (p.world.invoke op args s.mem)
  let next := {s with mem := o.mem}
  let trace := events ++ o.trace
  match o.exit with
  | .returned v => give next v trace
  | .trapped reason => halt next (.trapped reason) trace
  | .error _ tag payload =>
    if tag == 0 then throw .badType
    give next (tagged tag payload) trace

end Flurry.Neo.IIR
