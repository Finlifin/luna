import Flurry.Neo.Lower.PreserveFlow
import Flurry.Neo.Pipeline.Preservation

/-!
A translation validator for arbitrary strict trees of checked signed or
unsigned 64-bit addition, subtraction and multiplication with two argument
slots. It works on the actual IIR and Flow tables, without access to the
runtime inputs. Successful validation supplies the lowering diagram of
Pipeline.Obligations, including overflows at arbitrary interior nodes.
-/
namespace Flurry.Neo.Lower.Tree
open Machine

def decode : Nat → Option Arith
  | 64 => some .add
  | 65 => some .sub
  | 66 => some .mul
  | _ => none

/-- Start at a given instruction and allocate a fresh output ID for each
operation in evaluation order. Shared IIR subtrees are expanded per use.
The first fresh ID follows the builder's unit sentinel. -/
def discover (u : IIR.IirUnit) : Nat → Nat → Nat → Option (Expr × Nat)
  | 0, _, _ => none
  | fuel+1, i, cursor => do
    let row ← u.get? i
    match row.op, row.inputs with
    | .lit_i64, [] | .lit_u64, [] => return (.lit i cursor row.data, cursor+1)
    | .local, [] =>
      guard (row.data < 2)
      return (.arg i (row.data == 1), cursor)
    | .int_binary, [a,b] =>
      let op ← decode (row.a 0)
      let (l,next) ← discover u fuel a cursor
      let (r,slot) ← discover u fuel b next
      return (.bin i slot op l r, slot+1)
    | _, _ => none

def check (u : IIR.IirUnit) (g : Flow.Graph) (s : Bool) (e : Expr) (last : Nat) :=
  signature u s && decide (u.root = e.id) && reads u s e &&
  Dst.shell g s e last && writes g s e

def validate (u : IIR.IirUnit) (g : Flow.Graph) (depth : Nat) : Bool :=
  match discover u depth u.root 1 with
  | none => false
  | some (e,last) => check u g (Flow.isSigned u.retTy.core) e last

def Inputs (i : Input) := ∃ m x y, i = input m x y

def Stage (u : IIR.IirUnit) (g : Flow.Graph) (P : Input → Prop) :=
  Diagram ((IIR.machine (program u)).onInputs P) (Pipeline.atFlow P g)

variable {s : Bool} {u : IIR.IirUnit} {g : Flow.Graph} {e : Expr} {depth last : Nat}
  {P : Input → Prop}

theorem executions (valid : g.valid = true) (ok : check u g s e last = true)
    (m : Memory) (x y : Nat) :
    let out : Outcome := ⟨result (e.eval s x y),m,[]⟩
    (IIR.machine (program u)).Returns (input m x y) out ∧
    (Flow.machine g).Returns (input m x y) out := by
  simp only [check, Bool.and_eq_true, decide_eq_true_eq] at ok
  obtain ⟨⟨⟨⟨sig,root⟩,src⟩,shell⟩,dst⟩ := ok
  exact ⟨Src.returns e sig root src m x y,Dst.returns valid shell dst m x y⟩

private theorem deterministic (g : Flow.Graph) : (Flow.machine g).Determinate where
  step l r := Flow.deterministic l r
  exit l r := Prod.mk.inj (Option.some.inj (l.symm.trans r))
  terminal fin step := by
    have h := (Flow.halted_no_step fin).symm.trans step
    contradiction

theorem sound (valid : g.valid = true) (ok : validate u g depth = true)
    (scope : ∀ i, P i → Inputs i) : Nonempty (Stage u g P) := by
  unfold validate at ok
  split at ok
  · contradiction
  · rename_i e last found
    refine ⟨Diagram.ofSilent ((deterministic g).restrict P) ?_ ?_⟩
    · rintro i ⟨_,hi,_⟩
      exact ⟨Flow.start g i,hi,valid,rfl⟩
    · rintro i t ⟨hi,_,init⟩
      obtain ⟨m,x,y,rfl⟩ := scope i hi
      obtain ⟨src,v,⟨z,entry,path⟩,fin⟩ := executions valid ok m x y
      have eq : z = t := entry.2.symm.trans init
      subst z
      exact ⟨_,m,(restricted_return P _ _).mpr ⟨hi,src⟩,v,(restricted_path P).mpr path,fin⟩

theorem lowering (compiled : lower depth u = .ok g)
    (ok : validate u g depth = true) (scope : ∀ i, P i → Inputs i) :
    Nonempty (Stage u g P) :=
  sound (lower_valid compiled) ok scope

/-- Replay uses the same unit, graph and depth as the validator. Only the
middle and backend still need their own semantic proofs here. -/
theorem obligations {r : Pipeline.Request} {b : Flow.Graph} {bs : Hydrate.Bytes}
    (accepted : Pipeline.Accepted r u g b bs) (single : r.program = program u)
    (ok : validate u g r.depth = true) (scope : ∀ i, P i → Inputs i)
    (middle : Diagram (Pipeline.atFlow P g) (Pipeline.atFlow P b))
    (backend : Pipeline.BackendProof P r.options u b bs r.path) :
    Nonempty (Pipeline.Obligations P r u g b bs) := by
  obtain ⟨d⟩ := sound accepted.first ok scope
  refine ⟨⟨?_,middle,backend⟩⟩
  rw [single]
  exact d


namespace Example

def arg (s : Bool) (n : Nat) : IIR.Inst :=
  {op := .local, ty := ty s, data := n}

def op (s : Bool) (a : Arith) (x y : Nat) : IIR.Inst :=
  {op := .int_binary, ty := ty s, inputs := [x,y], aux := [a.code,0]}

/-- (x + y) * (x - y) with both input declarations reused. -/
def unit (s : Bool) : IIR.IirUnit :=
  { body := [arg s 0, arg s 1, op s .add 0 1, op s .sub 0 1, op s .mul 2 3]
    spans := [.source 0 1,.source 2 1,.source 0 3,.source 5 3,.source 0 8]
    locals := [ty s,ty s], params := [{slot := some 0, ty := ty s}, {slot := some 1, ty := ty s}]
    root := 4, retTy := ty s }

def plan := Expr.bin 4 3 .mul
    (.bin 2 1 .add (.arg 0 false) (.arg 1 true))
    (.bin 3 2 .sub (.arg 0 false) (.arg 1 true))

def built (s : Bool) : Flow.Graph :=
  match lower 3 (unit s) with
  | .ok graph => graph
  | .error _ => {}

set_option maxRecDepth 8192
set_option maxHeartbeats 800000

theorem accepted (s : Bool) :
    IIR.checkProgram (program (unit s)) = true ∧ lower 3 (unit s) = .ok (built s) ∧
      validate (unit s) (built s) 3 = true ∧ check (unit s) (built s) s plan 4 = true := by
  cases s <;> exact ⟨rfl,rfl,rfl,rfl⟩

theorem refines (s : Bool) :
    ((IIR.machine (program (unit s))).onInputs Inputs).Refines (Pipeline.atFlow Inputs (built s)) := by
  obtain ⟨_,compiled,checked,_⟩ := accepted s
  obtain ⟨d⟩ := lowering compiled checked (P := Inputs) (fun _ h => h)
  exact d.sound

theorem heap_and_exit (s : Bool) (m : Memory) (x y : Nat) :
    let out : Outcome := ⟨result (plan.eval s x y),m,[]⟩
    (IIR.machine (program (unit s))).Returns (input m x y) out ∧
    (Flow.machine (built s)).Returns (input m x y) out :=
  executions (lower_valid (accepted s).2.1) (accepted s).2.2.2 m x y

example : plan.eval false 5 3 = some 16 := rfl
example : plan.eval true (2^64-5) 3 = some 16 := rfl
example : plan.eval false (2^64-1) 1 = none := rfl
example : plan.eval false 0 1 = none := rfl
example : plan.eval false (2^32) 0 = none := rfl

example : validate (unit false) (built false) 2 = false := rfl
example : validate (unit false) (built true) 3 = false := rfl

/-- Swap only the right operand's opcode in the emitted graph, keeping
the source and all IDs unchanged. The resulting graph remains well formed. -/
def changed : Flow.Graph :=
  let g := built false
  let replacement := Expr.node false 3 .add (.arg 0 false) (.arg 1 true)
  {g with nodes := g.nodes.set 2 replacement}

example : changed.valid = true ∧ validate (unit false) changed 3 = false := ⟨rfl,rfl⟩

def affine (s : Bool) : IIR.IirUnit :=
  {unit s with body := [arg s 0, arg s 1,
    {op := if s then .lit_i64 else .lit_u64, data := 7, ty := ty s},
    op s .mul 2 0, op s .add 3 1]}

theorem affine_refines (s : Bool) :
    ∃ g, IIR.checkProgram (program (affine s)) = true ∧ lower 3 (affine s) = .ok g ∧
      ((IIR.machine (program (affine s))).onInputs Inputs).Refines (Pipeline.atFlow Inputs g) := by
  let g := match lower 3 (affine s) with
    | .ok graph => graph
    | .error _ => ({} : Flow.Graph)
  have ok : lower 3 (affine s) = .ok g := by cases s <;> rfl
  have cert : validate (affine s) g 3 = true := by cases s <;> rfl
  obtain ⟨d⟩ := lowering ok cert (P := Inputs) (fun _ h => h)
  exact ⟨g,by cases s <;> rfl,ok,d.sound⟩

end Example
end Flurry.Neo.Lower.Tree
