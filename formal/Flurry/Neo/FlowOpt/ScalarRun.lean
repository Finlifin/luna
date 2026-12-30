import Flurry.Neo.FlowOpt.Machine
import Flurry.Neo.Lower.Builder
import Flurry.Neo.Pipeline.Finite

/-! Reference evaluation of an entire scheduled scalar region, including
checked instructions. The schedule ends with a single explicit return.
An invalid operand or a failing operation stops evaluation immediately.
The clock and secondary ports may differ between two runs. -/
namespace Flurry.Neo.FlowOpt.ScalarRun
open Flow Machine

abbrev Rows := List (Nat × Node)

structure Return where
  id : Nat
  ty : Nat
  value : Val

def Return.node (r : Return) := Lower.scalarExit 0 none r.ty .ret_val (some r.value)

def schedule (rows : Rows) (r : Return) := rows.map Prod.fst ++ [r.id]

def eval (r : Return) : Rows → Env → Exit
  | [], e => match e r.value with
    | some v => .returned v
    | none => .trapped .invalidIR
  | (i,n)::tail, e =>
    match e.read n.inputs with
    | none => .trapped .invalidIR
    | some xs => match evalPure n xs with
      | .error f => .trapped f
      | .ok v => eval r tail (e.bind (.out i) v)

/-- No motion or elimination of possibly trapping arithmetic. -/
def live (g : Graph) (row : Nat × Node) : Bool :=
  let n := row.2
  decide (g.node? row.1 = some n) && Constants.arithmetic n.op &&
    !n.flags.dead && n.region == 0 && n.linear g

def running (todo : List Nat) (e : Env) (m : Memory) (t : Nat)
    (ports : Nat → List Value) (tokens : Tokens) : State :=
  {active := {cursor := {rid := 0,pending := todo,env := e,ports},tokens},mem := m,tick := t}

def outcome (m : Memory) (x : Exit) : Outcome := {exit := x, mem := m}

variable {g : Graph} {r : Return} {sv : Services}

theorem trap {s : State} {f : Fault} (act : s.halted = none) (root : s.current = none)
    (bad : advance sv g s = .error f) :
    (machineWith sv g).Complete s (outcome s.mem (.trapped f)) := by
  have edge : (machineWith sv g).step s [] {s with halted := some (.trapped f)} := by
    change stepWith sv g s = _
    simp [stepWith,act,root,bad]
  exact ⟨_,.single edge,rfl⟩

theorem ret (atEnd : g.node? r.id = some r.node)
    (e : Env) (m : Memory) (t : Nat) (p : Nat → List Value) (k : Tokens) :
    (machineWith sv g).Complete (running [r.id] e m t p k) (outcome m (eval r [] e)) := by
  let s := running [r.id] e m t p k
  have read : e.read r.node.inputs = (e r.value).map (fun v => [v]) := by
    change e.read [r.value] = _
    simp [Env.read]
    cases e r.value <;> rfl
  have linear : r.node.linear g = true := rfl
  have liveRow : r.node.flags.dead = false := rfl
  have home : r.node.region = 0 := rfl
  cases h : e r.value with
  | none =>
    rw [eval,h]
    apply trap (s := s) rfl rfl
    simp [s,running,advance,atEnd,linear,liveRow,home,read,h]
    rfl
  | some v =>
    rw [eval,h]
    let u := {running [] e m (t+1) p (k.advance r.node) with halted := some (.returned v)}
    have edge : (machineWith sv g).step s [] u := by
      change stepWith sv g s = _
      simp only [stepWith,Option.getD_none,s,running,advance,atEnd,linear,liveRow,home,read,h]
      rfl
    exact ⟨_,.single edge,rfl⟩

theorem run {rows : Rows} (all : rows.all (live g) = true)
    (atEnd : g.node? r.id = some r.node)
    (e : Env) (m : Memory) (t : Nat) (p : Nat → List Value) (k : Tokens) :
    (machineWith sv g).Complete (running (schedule rows r) e m t p k)
      (outcome m (eval r rows e)) := by
  induction rows generalizing e t p k with
  | nil => exact ret atEnd e m t p k
  | cons pair rows ih =>
    obtain ⟨i,n⟩ := pair
    simp only [List.all_cons,live,Bool.and_eq_true,decide_eq_true_eq,
      Bool.not_eq_true',beq_iff_eq] at all
    obtain ⟨⟨⟨⟨⟨row,op⟩,active⟩,home⟩,linear⟩,tail⟩ := all
    let s := running (i :: schedule rows r) e m t p k
    let u := running (schedule rows r) e m t p (k.advance n)
    cases read : e.read n.inputs with
    | none =>
      rw [eval,read]
      apply trap (s := s) rfl rfl
      simp [s,running,advance,row,linear,active,home,read]
      rfl
    | some xs =>
      have a : advance sv g s = u.dispatch sv g i n xs := by
        simp [s,u,running,advance,row,linear,active,home,read]
      rw [Constants.arithmetic_dispatch sv g u i n xs op] at a
      simp only [eval,read]
      cases calcResult : evalPure n xs with
      | error f =>
        rw [calcResult] at a
        exact trap (s := s) rfl rfl a
      | ok v =>
        rw [calcResult] at a
        let next := {u.publish i [v] with tick := t+1}
        have edge : (machineWith sv g).step s [] next := by
          change stepWith sv g s = _
          have eq : advance sv g s = .ok ([],u.publish i [v]) := a
          simp only [stepWith,show s.halted = none from rfl,
            show s.current = none from rfl,Option.getD_none,eq]
          rfl
        obtain ⟨z,path,fin⟩ := ih tail (e.bind (.out i) v) (t+1)
          (fun j => if j = i then [v] else p j) (k.advance n)
        exact ⟨z,.next edge path,fin⟩

end Flurry.Neo.FlowOpt.ScalarRun
