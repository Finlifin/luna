import Flurry.Slot
import Lean.Data.Json

/-! Conditional verification vs proof of a specific encoded program.
    Both versions check the same two classes. V4 additionally requires
    a traversal of each entry through the frozen program. -/
namespace Flurry.Slot

structure History where
  success : Bool
  writes : List Nat
  deriving DecidableEq, Repr, Lean.ToJson, Lean.FromJson

structure Conditions where
  yes : History
  no : History
  deriving DecidableEq, Repr, Lean.ToJson, Lean.FromJson

inductive Rule where
  | finish | store | takeYes | takeNo
  deriving DecidableEq, Repr, Lean.ToJson, Lean.FromJson

structure Certificate where
  vc : Conditions
  yes : List Rule
  no : List Rule
  deriving DecidableEq, Repr, Lean.ToJson, Lean.FromJson

def allowed (v : Nat) : Conditions := ⟨⟨true, [v]⟩, ⟨false, []⟩⟩

def checkV3 (v : Nat) (vc : Conditions) : Bool :=
  decide (vc.yes = (allowed v).yes) && decide (vc.no = (allowed v).no)

-- The program is supplied by the consumer. The proof cannot replace
-- a successor or supply its own byte, exit or branch guard.
def walk (b : Bool) : Code → History × List Rule
  | .finish ok => (⟨ok, []⟩, [.finish])
  | .store byte tail =>
    let (h, rules) := walk b tail
    (⟨h.success, byte :: h.writes⟩, .store :: rules)
  | .fork yes no =>
    let (h, rules) := if b then walk b yes else walk b no
    (h, (if b then .takeYes else .takeNo) :: rules)

def checkV4 (c : Code) (v : Nat) (cert : Certificate) : Bool :=
  checkV3 v cert.vc &&
  decide (walk true c = (cert.vc.yes, cert.yes)) &&
  decide (walk false c = (cert.vc.no, cert.no))

def sequence (r : Ref) (ok : Bool) : List Nat → Cmd Result
  | [] => .ret (deliver ok)
  | v :: vs => .bind (.step (.write r v)) fun _ => sequence r ok vs

theorem walk_sound (b : Bool) (r : Ref) (c : Code) :
    denote b r c = sequence r (walk b c).1.success (walk b c).1.writes := by
  induction c with
  | finish => rfl
  | store v tail ih => simp [denote, walk, sequence, ih]
  | fork y n iy ino => cases b <;> simp [denote, walk, iy, ino]

-- V3 requires both equalities externally. Its checker only receives vc.
theorem v3_conditional (c : Code) (v : Nat) (vc : Conditions)
    (yes : (walk true c).1 = vc.yes) (no : (walk false c).1 = vc.no)
    (valid : checkV3 v vc = true) : Correct c v := by
  simp only [checkV3, Bool.and_eq_true, decide_eq_true_eq] at valid
  intro b i old
  rw [walk_sound]
  cases b
  · rw [no, valid.2]
    rfl
  · rw [yes, valid.1]
    simp [allowed, sequence, expected, deliver, run, advance, Prim.eval, change,
      Obs.prepend, show single i (.full old) i = .full old by simp [single, put], put_single]

theorem v4_sound (c : Code) (v : Nat) (cert : Certificate)
    (accepted : checkV4 c v cert = true) : Correct c v := by
  simp only [checkV4, Bool.and_eq_true, decide_eq_true_eq] at accepted
  exact v3_conditional c v cert.vc (congrArg Prod.fst accepted.1.2)
    (congrArg Prod.fst accepted.2) accepted.1.1

def evidence : Certificate :=
  ⟨allowed 7, [.takeYes, .store, .finish], [.takeNo, .finish]⟩

theorem checked_example : Correct exampleCode 7 :=
  v4_sound exampleCode 7 evidence (by decide +kernel)

-- Illegal extra write before an error. The VC mutation omits the store
-- from the false history. The encoding mutation omits it from Code.
def faulty : Code := .fork (.store 7 (.finish true)) (.store 7 (.finish false))

theorem faulty_incorrect : ¬ Correct faulty 7 := by
  intro h
  have bad := h false 0 ⟨0, 0, 7⟩
  have traces := congrArg (List.map Obs.trace) bad
  simp [faulty, denote, expected, run, advance, Prim.eval, change, single, put,
    Obs.prepend] at traces

theorem intact_rejects : checkV3 7 ⟨(allowed 7).yes, ⟨false, [7]⟩⟩ = false ∧
    checkV4 faulty 7 { evidence with vc := ⟨(allowed 7).yes, ⟨false, [7]⟩⟩, no := [.takeNo, .store, .finish] } = false := by decide +kernel

theorem omitted_condition : checkV3 7 evidence.vc = true ∧
    checkV4 faulty 7 evidence = false := by decide +kernel

theorem omitted_encoding : faulty ≠ exampleCode ∧ checkV3 7 evidence.vc = true ∧
    checkV4 exampleCode 7 evidence = true := by decide +kernel

theorem omitted_rule : checkV4 exampleCode 7 { evidence with no := [.takeNo] } = false := by
  decide +kernel

-- Match the postorder slot-v1 encoding used in the driver.
def emit : Code → Nat → String × Nat
  | .finish ok, next => (if ok then " (ok)" else " (error)", next)
  | .store v tail, next =>
    let (body, t) := emit tail next
    (body ++ s!" (store {v} {t})", t + 1)
  | .fork y n, next =>
    let (left, i) := emit y next
    let (right, j) := emit n (i + 1)
    (left ++ right ++ s!" (fork {i} {j})", j + 1)

def dump (c : Code) : String := "(slot-v1" ++ (emit c 0).1 ++ ")\n"

def fixture : String := include_str "../slot-v1.sexp"

example : dump exampleCode = fixture := by decide +kernel
example : dump faulty ≠ fixture := by decide +kernel

end Flurry.Slot
