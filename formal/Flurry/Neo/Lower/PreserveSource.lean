import Flurry.Neo.Lower.Arithmetic
import Flurry.Neo.IIR.Semantics
import Flurry.Neo.Pipeline.OptimizingDiagram

/-!
Translation validation of strict, checked arithmetic trees. A plan assigns
source instruction IDs and allocated Flow node IDs independently. A shared
source operand may be visited more than once. No uniqueness or ordering
between the two ID spaces is required.
-/
namespace Flurry.Neo.Lower.Tree

inductive Expr where
  | arg (id : Nat) (second : Bool)
  | lit (id node word : Nat)
  | bin (id node : Nat) (op : Arith) (l r : Expr)
  deriving Repr

def Expr.id : Expr → Nat
  | .arg i _ | .lit i .. | .bin i .. => i

def Expr.eval (s : Bool) (x y : Nat) : Expr → Option Nat
  | .lit _ _ word => some (word % 2^64)
  | .arg _ second => some (if second then y else x)
  | .bin _ _ op l r => do
    let a ← l.eval s x y
    let b ← r.eval s x y
    IIR.Scalar.binary op.code 64 s a b

def ty (s : Bool) : IIR.Ty := { core := Width.w64.ty s }

def Expr.inst (s : Bool) : Expr → IIR.Inst
  | .lit _ _ word => {op := if s then .lit_i64 else .lit_u64, ty := ty s, data := word}
  | .arg _ second => {op := .local, data := second.toNat, ty := ty s}
  | .bin _ _ op l r =>
    {op := .int_binary, inputs := [l.id,r.id], aux := [op.code,0], ty := ty s}

def signature (u : IIR.IirUnit) (s : Bool) : Bool :=
  match u.params with
  | [a,b] => decide (a.slot = some 0 ∧ b.slot = some 1 ∧ a.ty = ty s ∧ b.ty = ty s ∧
      u.locals[0]? = some (ty s) ∧ u.locals[1]? = some (ty s) ∧ u.envParams = [] ∧
      u.retTy = ty s)
  | _ => false

def program (u : IIR.IirUnit) : IIR.Program := { units := [u], entry := 0 }

def input (m : Memory) (x y : Nat) : Input :=
  {mem := m,args := [.bits 64 x,.bits 64 y]}

def result : Option Nat → Exit
  | none => .trapped .overflow
  | some x => .returned (.bits 64 x)

def saves (u : IIR.IirUnit) (id : Nat) :=
  u.body.any fun j => j.op == .drop_call_ptr && j.a 0 == id

def present (u : IIR.IirUnit) (s : Bool) (e : Expr) :=
  decide (u.get? e.id = some (e.inst s)) && !saves u e.id

def reads (u : IIR.IirUnit) (s : Bool) : Expr → Bool
  | .lit i j word => present u s (.lit i j word)
  | .arg i b => present u s (.arg i b)
  | .bin i j op l r => present u s (.bin i j op l r) && reads u s l && reads u s r

theorem reads_here {u : IIR.IirUnit} {s : Bool} {e : Expr} (ok : reads u s e = true) :
    u.get? e.id = some (e.inst s) ∧ saves u e.id = false := by
  have h : present u s e = true := by
    cases e with
    | arg | lit => exact ok
    | bin => exact (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).1
  simpa [present] using h

namespace Src
open IIR
variable {s : Bool}
  {x y : Nat} {m : Memory} {u : IirUnit}

def state (m : Memory) (x y : Nat) (stack : List Frame) (ctrl : Control) : IIR.State :=
  let a : Activation := {unitIndex := 0}
  let pair := (a.bind 0 (.bits 64 x)).bind 1 (.bits 64 y)
  { ctrl, mem := m, acts := fun _ => pair, stack }

def Run (u : IirUnit) (m : Memory) (x y : Nat) (stack : List Frame) (start : IIR.State)
    (r : Option Nat) : Prop :=
  ∃ t, (machine (program u)).Path start [] t ∧
    match r with
    | none => (machine (program u)).final t (.trapped .overflow) m
    | some v => t = state m x y stack (.send (.normal (.bits 64 v)))

theorem prepend {a b : IIR.State} {stack : List Frame} {r : Option Nat}
    (p : (machine (program u)).Path a [] b) (h : Run u m x y stack b r) :
    Run u m x y stack a r := by
  obtain ⟨t,q,f⟩ := h
  exact ⟨t,p.join q,f⟩

theorem entry {e : Expr} (ok : reads u s e = true) (k : List Frame) :
    transition (program u) (state m x y k (.eval e.id)) =
      collect (state m x y k (.eval e.id)) e.id (e.inst s) [] (e.inst s).inputs := by
  obtain ⟨get,skip⟩ := reads_here ok
  change enter (program u) _ u _ = _
  have shape : (e.inst s).shape = true := by
    cases e with
    | arg i b => cases b <;> rfl
    | lit => cases s <;> rfl
    | bin => rfl
  unfold saves at skip
  have bind_ok {α : Type} (v : α) (f : α → StepM) :
      ((Except.ok v : Except Fault α) >>= f) = f v := rfl
  simp only [enter, get, IIR.need, bind_ok, shape, skip, Bool.not_true]
  cases e <;> cases s <;> rfl

private def applyResult (t : IIR.State) (r : Option Nat) : StepM := do
  let v ← IIR.need .overflow r
  give t (.bits 64 v)

theorem binary {l : Expr} (hl : reads u s l = true)
    (i j : Nat) (op : Arith) (r : Expr) (k : List Frame) (a b : Nat) :
    let inst := (Expr.bin i j op l r).inst s
    let st := state m x y k (.apply i inst [.bits 64 a,.bits 64 b])
    Run u m x y k st (Scalar.binary op.code 64 s a b) := by
  intro inst st
  have applied : transition (program u) st =
      applyResult st (Scalar.binary op.code 64 s a b) := by
    change evalBinary (program u) st u inst [.bits 64 a,.bits 64 b] = _
    have t : inputType u inst 0 = .ok (ty s) := by
      change IIR.need .invalidIR (u.ty? l.id) = _
      rw [IirUnit.ty?, (reads_here hl).1]
      cases l <;> rfl
    have kind : IIR.need .badType ((program u).pool.kind? (ty s)) = .ok (.integer s 64) :=
      by cases s <;> rfl
    have code : inst.a 0 = op.code := rfl
    have div : (op.code == 67 || op.code == 68) = false := by cases op <;> rfl
    have bind_ok {α : Type} (v : α) (f : α → StepM) :
        ((Except.ok v : Except Fault α) >>= f) = f v := rfl
    simp only [evalBinary,t,bind_ok,kind,code,div,Bool.false_and]
    rfl
  cases h : Scalar.binary op.code 64 s a b with
  | none =>
    refine ⟨state m x y k (.halt (.trapped .overflow)), .single ?_, rfl, rfl⟩
    change next? (program u) st = _
    rw [next?,applied,h]
    rfl
  | some v =>
    refine ⟨state m x y k (.send (.normal (.bits 64 v))), .single ?_, rfl⟩
    change next? (program u) st = _
    rw [next?,applied,h]
    rfl

theorem delivery (sig : signature u s = true) (m : Memory) (x y : Nat) :
    initial (program u) (input m x y) = state m x y [] (.eval u.root) ∧
    ∀ b : Bool, u.locals[b.toNat]? = some (ty s) := by
  unfold signature at sig
  split at sig
  · rename_i a b params
    obtain ⟨a0,b1,_,_,t0,t1,env,_⟩ := of_decide_eq_true sig
    constructor
    · simp [initial,program,input,activate,params,env,a0,b1,guard]
      rfl
    · intro c
      cases c
      · exact t0
      · exact t1
  · contradiction

/-- The suspended stack is arbitrary. A failed child halts evaluation
before the sibling or parent can run. -/
theorem strict (slots : ∀ b : Bool, u.locals[b.toNat]? = some (ty s))
    (e : Expr) (ok : reads u s e = true) (k : List Frame) :
    Run u m x y k (state m x y k (.eval e.id)) (e.eval s x y) := by
  induction e generalizing k with
  | arg i b =>
    let inst := (Expr.arg i b).inst s
    let a := state m x y k (.apply i inst [])
    have first : (machine (program u)).step (state m x y k (.eval i)) [] a := by
      change next? (program u) (state m x y k (.eval (Expr.arg i b).id)) = _
      rw [next?, entry ok k]
      rfl
    refine ⟨state m x y k (.send (.normal (.bits 64 (if b then y else x)))),
      .next (a := []) (b := []) first (.single ?_), rfl⟩
    have get : (state m x y k (.apply i inst [])).read (program u).pool u b.toNat =
        .ok (.bits 64 (if b then y else x)) := by
      simp only [IIR.State.read, slots b]
      cases b <;> rfl
    change next? (program u) a = _
    have applyStep : transition (program u) a =
        give a (.bits 64 (if b then y else x)) := by
      change (do give a (← (state m x y k (.apply i inst [])).read (program u).pool u b.toNat)) = _
      rw [get]
      rfl
    rw [next?,applyStep]
    rfl
  | lit i j word =>
    let inst := (Expr.lit i j word).inst s
    let a := state m x y k (.apply i inst [])
    have first : (machine (program u)).step (state m x y k (.eval i)) [] a := by
      change next? (program u) (state m x y k (.eval (Expr.lit i j word).id)) = _
      rw [next?, entry ok k]
      rfl
    refine ⟨state m x y k (.send (.normal (.bits 64 (word % 2^64)))),
      .next (a := []) (b := []) first (.single ?_), rfl⟩
    cases s <;> rfl
  | bin i j op l r left right =>
    let inst := (Expr.bin i j op l r).inst s
    let kl := Frame.collect i inst [] [r.id] :: k
    have first : (machine (program u)).step (state m x y k (.eval i)) []
        (state m x y kl (.eval l.id)) := by
      change next? (program u) (state m x y k (.eval (Expr.bin i j op l r).id)) = _
      rw [next?, entry ok k]
      rfl
    apply prepend (.single first)
    rw [reads, Bool.and_eq_true, Bool.and_eq_true] at ok
    obtain ⟨a,pa,ha⟩ := left ok.1.2 kl
    apply prepend pa
    rw [Expr.eval]
    cases hl : l.eval s x y with
    | none =>
      rw [hl] at ha
      exact ⟨a,.nil _,ha⟩
    | some v =>
      rw [hl] at ha
      change a = _ at ha
      subst a
      let kr := Frame.collect i inst [.bits 64 v] [] :: k
      obtain ⟨b,pb,hb⟩ := right ok.2 kr
      apply prepend (.next (a := []) (b := []) (by rfl) pb)
      cases hr : r.eval s x y with
      | none =>
        rw [hr] at hb
        exact ⟨b,.nil _,hb⟩
      | some w =>
        rw [hr] at hb
        change b = _ at hb
        subst b
        exact prepend (.single (by rfl)) (binary ok.1.2 i j op r k v w)

theorem returns (e : Expr) (sig : signature u s = true) (root : u.root = e.id)
    (ok : reads u s e = true) (m : Memory) (x y : Nat) :
    (machine (program u)).Returns (input m x y)
      ⟨result (e.eval s x y),m,[]⟩ := by
  obtain ⟨init,slots⟩ := delivery sig m x y
  rw [root] at init
  obtain ⟨t,path,done⟩ := strict (m := m) (x := x) (y := y) slots e ok []
  cases hr : e.eval s x y with
  | none =>
    rw [hr] at done
    exact ⟨t,⟨_,init.symm,path⟩,done⟩
  | some v =>
    rw [hr] at done
    change t = _ at done
    subst t
    let st := state m x y [] (.send (.normal (.bits 64 v)))
    let last := { st.setAct { unitIndex := 0 } with ctrl := .halt (.returned (.bits 64 v)) }
    have h : (machine (program u)).step st [] last := rfl
    exact ⟨last,⟨_,init.symm,path.join (.single h)⟩,rfl,rfl⟩

end Src
end Flurry.Neo.Lower.Tree
