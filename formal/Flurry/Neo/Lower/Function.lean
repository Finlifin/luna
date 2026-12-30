import Flurry.Neo.Lower.Arithmetic
import Flurry.Neo.IIR.Semantics
import Flurry.Neo.IIR.Verify
import Flurry.Neo.Flow.Execute

/-!
Whole-function witnesses for binary arithmetic. No restrictions are placed
on memory, operands or signs. This is a family of closed first-order units,
not a hypothesis that the lowering pass agrees with an oracle.
-/
namespace Flurry.Neo.Lower.Function

set_option maxRecDepth 8192
set_option maxHeartbeats 1000000

def operation (op : Arith) (s : Bool) : IIR.Inst :=
  { op := .int_binary, inputs := [0,1], aux := [op.code,0], ty := {core := Width.w64.ty s} }

def source (op : Arith) (s : Bool) : IIR.IirUnit :=
  let t : IIR.Ty := {core := Width.w64.ty s}
  { body := [
      {op := .local, data := 0, ty := t},
      {op := .local, data := 1, ty := t},
      operation op s]
    spans := [.source 0 1, .source 4 1, .source 0 5]
    locals := [t,t]
    params := [{slot := some 0, ty := t}, {slot := some 1, ty := t}]
    root := 2
    retTy := t }

def program (op : Arith) (s : Bool) : IIR.Program :=
  {units := [source op s], entry := 0}

theorem source_checked (op : Arith) (s : Bool) :
    IIR.checkProgram (program op s) = true := by
  cases op <;> cases s <;> rfl

def inputs (m : Memory) (a b : Nat) : Input :=
  {mem := m, args := [.bits 64 a,.bits 64 b]}

def middle (op : Arith) (s : Bool) : Flow.Node :=
  binaryNode 0 (some 2) op.flow .checked_trap (Width.w64.ty s) (.arg 0) (.arg 1)

def target (op : Arith) (s : Bool) : Flow.Graph :=
  let t := Width.w64.ty s
  { nodes := [
      {op := .const_unit, ty := 8},
      middle op s,
      scalarExit 0 none t .ret_val (some (.out 1))]
    regions := [{kind := .fn_region, purity := 5, args := [.arg 0,.arg 1],
                 results := [.out 1], nodes := [0,1,2], stateIn := [0], stateOut := [0]}]
    argTypes := [some t,some t] }

theorem translation (op : Arith) (s : Bool) :
    lower 2 (source op s) = .ok (target op s) := by
  cases op <;> cases s <;> rfl

theorem insufficient_depth (op : Arith) (s : Bool) :
    lower 1 (source op s) = .error .depth := by
  cases op <;> cases s <;> rfl

theorem valid (op : Arith) (s : Bool) : (target op s).valid = true :=
  lower_valid (pool := {}) (fuel := 2) (u := source op s) (entry := false) (translation op s)

def outcome (m : Memory) : Option Nat → Outcome
  | none => {exit := .trapped .overflow, mem := m}
  | some x => {exit := .returned (.bits 64 x), mem := m}

private def silent (p : IIR.Program) : Nat → IIR.State → Option IIR.State
  | 0, t => some t
  | k+1, t =>
    match IIR.next? p t with
    | some ([],u) => silent p k u
    | _ => none

private theorem silent_sound {p : IIR.Program} {k : Nat} {t u : IIR.State}
    (h : silent p k t = some u) : (IIR.machine p).Path t [] u := by
  induction k generalizing t with
  | zero => cases h; exact .nil _
  | succ k ih =>
    cases hr : IIR.next? p t with
    | none => simp [silent, hr] at h
    | some pair =>
      obtain ⟨trace,r⟩ := pair
      cases trace with
      | cons => simp [silent, hr] at h
      | nil =>
        have rest : silent p k r = some u := by simpa [silent,hr] using h
        exact Machine.Path.next (a := []) (b := []) (t := r) hr (ih rest)

private def ready (op : Arith) (s : Bool) (m : Memory) (a b : Nat) : IIR.State :=
  { IIR.initial (program op s) (inputs m a b) with
    ctrl := .apply 2 (operation op s) [.bits 64 a,.bits 64 b] }

private theorem prepared (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    (IIR.machine (program op s)).Path (IIR.initial (program op s) (inputs m a b))
      [] (ready op s m a b) := by
  apply silent_sound (k := 7)
  cases op <;> cases s <;> rfl

private def applyResult (t : IIR.State) (result : Option Nat) : IIR.StepM := do
  let v ← IIR.need .overflow result
  IIR.give t (.bits 64 v)

private theorem applied (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    IIR.transition (program op s) (ready op s m a b) =
      applyResult (ready op s m a b) (IIR.Scalar.binary op.code 64 s a b) := by
  change IIR.evalBinary (program op s) (ready op s m a b)
    (source op s) (operation op s) [.bits 64 a,.bits 64 b] = _
  have ty : IIR.inputType (source op s) (operation op s) 0 =
      .ok {core := Width.w64.ty s} := by rfl
  have kind : IIR.need .badType ((program op s).pool.kind? {core := Width.w64.ty s}) =
      .ok (.integer s 64) := by cases s <;> rfl
  have code : (operation op s).a 0 = op.code := by rfl
  have div : (op.code == 67 || op.code == 68) = false := by cases op <;> rfl
  have bind_ok {α : Type} (x : α) (f : α → IIR.StepM) :
      ((Except.ok x : Except Fault α) >>= f) = f x := rfl
  simp only [IIR.evalBinary, ty, bind_ok, kind, code, div, Bool.false_and]
  rfl

theorem source_returns (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    (IIR.machine (program op s)).Returns (inputs m a b)
      (outcome m (IIR.Scalar.binary op.code 64 s a b)) := by
  have tail : IIR.exec (program op s) 2 (ready op s m a b) =
      some (outcome m (IIR.Scalar.binary op.code 64 s a b)) := by
    rw [IIR.exec]
    unfold IIR.next?
    rw [applied]
    cases IIR.Scalar.binary op.code 64 s a b <;> cases op <;> cases s <;> rfl
  obtain ⟨t,path,fin⟩ := IIR.exec_path tail
  exact ⟨t, ⟨_,rfl,(prepared op s m a b).join path⟩,fin⟩

private def advanceCursor (t : Flow.State) (n : Flow.Node) : Flow.State :=
  let a := t.active
  let c := a.cursor
  { t with active := { a with cursor := { c with pending := c.pending.tail },
                               tokens := a.tokens.advance n } }

private def seeded (op : Arith) (s : Bool) (m : Memory) (a b : Nat) : Flow.State :=
  let g := target op s
  let t := Flow.start g (inputs m a b)
  let u := advanceCursor t {op := .const_unit, ty := 8}
  { u.publish 0 [.unit] with tick := 1 }

private theorem seed_step (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    (Flow.machine (target op s)).step (Flow.start (target op s) (inputs m a b))
      [] (seeded op s m a b) := by
  cases op <;> cases s <;> rfl

private def execResult (t : Flow.State) (r : Except Fault Value) : Flow.Transition := do
  let x ← r
  return ([],t.publish 1 [x])

private theorem calculated (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    Flow.advance {} (target op s) (seeded op s m a b) =
      execResult (advanceCursor (seeded op s m a b) (middle op s))
        (checkedValue 64 (IIR.Scalar.binary op.code 64 s a b)) := by
  have sem : Flow.evalPure (middle op s) [.bits 64 a, .bits 64 b] =
      checkedValue 64 (IIR.Scalar.binary op.code 64 s a b) :=
    packet_simulation .w64 op s a b 0 (some 2) (.arg 0) (.arg 1)
  rw [← sem]
  cases op <;> cases s <;> rfl

private def cost : Option Nat → Nat
  | none => 0
  | some _ => 1

private def finalState (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    Option Nat → Flow.State
  | none => { seeded op s m a b with halted := some (.trapped .overflow) }
  | some v =>
    let readyExit := advanceCursor (seeded op s m a b) (middle op s)
    let done := advanceCursor (readyExit.publish 1 [.bits 64 v])
      (scalarExit 0 none (Width.w64.ty s) .ret_val (some (.out 1)))
    { done with tick := 3, halted := some (.returned (.bits 64 v)) }

private theorem target_tail (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    let r := IIR.Scalar.binary op.code 64 s a b
    Flow.drive {} (target op s) (cost r + 1) (seeded op s m a b) =
      some ([], finalState op s m a b r) := by
  intro r
  rw [Flow.drive]
  unfold Flow.stepWith
  have current : (seeded op s m a b).current.getD (target op s) = target op s := by
    cases op <;> cases s <;> rfl
  rw [current, calculated]
  dsimp only [r]
  cases IIR.Scalar.binary op.code 64 s a b <;> cases op <;> cases s <;> rfl

theorem target_returns (op : Arith) (s : Bool) (m : Memory) (a b : Nat) :
    (Flow.machine (target op s)).Returns (inputs m a b)
      (outcome m (IIR.Scalar.binary op.code 64 s a b)) := by
  let r := IIR.Scalar.binary op.code 64 s a b
  have path := Flow.drive_sound (target_tail op s m a b)
  have full : (Flow.machine (target op s)).Path
      (Flow.start (target op s) (inputs m a b)) [] (finalState op s m a b r) :=
    Machine.Path.next (a := []) (b := []) (seed_step op s m a b) path
  refine ⟨finalState op s m a b r, ⟨_,⟨valid op s,rfl⟩, ?_⟩, ?_⟩
  · have silent : (outcome m r).trace = [] := by cases r <;> rfl
    change (Flow.machine (target op s)).Path _ (outcome m r).trace _
    rw [silent]
    exact full
  · change Flow.finish (finalState op s m a b r) = some ((outcome m r).exit,(outcome m r).mem)
    cases r <;> cases op <;> cases s <;> rfl

/-- Both executions agree on the entire outcome, including arbitrary
initial memory, trace and overflow traps. The theorem quantifies over
the actual result of translation, not a separately chosen target. -/
theorem preservation {op : Arith} {s : Bool} {g : Flow.Graph}
    (compiled : lower 2 (source op s) = .ok g) (m : Memory) (a b : Nat) :
    let o := outcome m (IIR.Scalar.binary op.code 64 s a b)
    (IIR.machine (program op s)).Returns (inputs m a b) o ∧
    (Flow.machine g).Returns (inputs m a b) o := by
  rw [translation] at compiled
  injection compiled with same
  subst g
  exact ⟨source_returns op s m a b, target_returns op s m a b⟩

end Flurry.Neo.Lower.Function
