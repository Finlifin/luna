import Flurry.Rules

/-! A closed host fragment. Error constructors are observed only up to
    error vs success. The entry supplies one writable live cell. -/
namespace Flurry.Slot

inductive Code where
  | finish (success : Bool)
  | store (byte : Nat) (tail : Code)
  | fork (yes no : Code)
  deriving DecidableEq, Repr

abbrev Result := Fallible Unit Unit

def deliver (ok : Bool) : Result :=
  if ok then .value () else .error ()

def denote (b : Bool) (r : Ref) : Code → Cmd Result
  | .finish ok => .ret (deliver ok)
  | .store v t => .bind (.step (.write r v)) fun _ => denote b r t
  | .fork y n => if b then denote b r y else denote b r n

def expected (b : Bool) (i : Nat) (old : Cell) (byte : Nat) : Obs Result :=
  if b then
    ⟨.ok (.value ()), single i (.full (old.write byte)), [.write ⟨i, old.generation⟩]⟩
  else
    ⟨.ok (.error ()), single i (.full old), []⟩

def Correct (c : Code) (v : Nat) : Prop :=
  ∀ b i (old : Cell), run (denote b ⟨i, old.generation⟩ c) (single i (.full old)) =
    [expected b i old v]

-- This value is checked against the exact postorder dump in the
-- compiler integration test. Neither check proves lowering correct.
def exampleCode : Code := .fork (.store 7 (.finish true)) (.finish false)

theorem reference : Correct exampleCode 7 := by
  intro b i old
  cases b <;> simp [exampleCode, denote, expected, deliver, run, advance, Prim.eval, change,
    Obs.prepend, show single i (.full old) i = .full old by simp [single, put], put_single]

end Flurry.Slot
