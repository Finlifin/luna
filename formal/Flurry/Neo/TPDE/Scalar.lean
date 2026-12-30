import Flurry.Neo.TPDE.Bank
import Flurry.Neo.Flow.Scalar

namespace Flurry.Neo.TPDE

/-- Two-address ALU operations eligible for the x86 sign-extended RHS
    immediate path, also available in the AArch64 three-register path. -/
inductive Alu where
  | add | sub | mul | bitAnd | bitOr | bitXor
  deriving DecidableEq, Repr

def Alu.op : Alu → Flow.IntBinOp
  | .add => .int_add
  | .sub => .int_sub
  | .mul => .int_mul
  | .bitAnd => .bit_and
  | .bitOr => .bit_or
  | .bitXor => .bit_xor

def Alu.decode : Nat → Option Alu
  | 0 => some .add
  | 1 => some .sub
  | 2 => some .mul
  | 3 => some .bitAnd
  | 4 => some .bitOr
  | 5 => some .bitXor
  | _ => none

@[simp] theorem Alu.decode_code (a : Alu) : decode a.op.code = some a := by cases a <;> rfl

def word (v : Nat) := v % 2^64

def Alu.run (a : Alu) (x y : Nat) : Nat :=
  let l := word x
  let r := word y
  match a with
  | .add => word (l + r)
  | .sub => word (l + 2^64 - r)
  | .mul => word (l * r)
  | .bitAnd => word (l &&& r)
  | .bitOr => word (l ||| r)
  | .bitXor => word (l ^^^ r)

theorem Alu.flow_agrees (a : Alu) (signed : Bool) (x y : Nat) :
    Flow.evalInt a.op .wrapping 64 signed x y = some (a.run x y) := by
  cases a <;> rfl

/-- The immediate holds the low 32 bits of the 64-bit operand. -/
def signExtend32 (lo : Nat) : Nat :=
  if lo < 0x80000000 then lo else lo + 0xffffffff00000000

def foldImm (v : Nat) : Option Nat :=
  if v ≤ 0x7fffffff then some v
  else if 0xffffffff80000000 ≤ v ∧ v < 2^64 then some (v - 0xffffffff00000000)
  else none

theorem foldImm_correct {v lo : Nat} (h : foldImm v = some lo) :
    lo < 2^32 ∧ signExtend32 lo = v := by
  unfold foldImm at h
  split at h
  · cases h
    unfold signExtend32
    split <;> omega
  · split at h
    · have hlo := Option.some.inj h
      unfold signExtend32
      split <;> omega
    · contradiction

theorem reject_unsigned_large (v : Nat) (hlo : 0x80000000 ≤ v) (hhi : v ≤ 0xffffffff) :
    foldImm v = none := by
  unfold foldImm
  split
  · omega
  · split
    · omega
    · rfl

/-- Only architecturally relevant data effects of the selected templates.
    The target state below is at body entry, after the frame has been set up.
    Incoming stack words are indexed from the first ABI stack argument. -/
inductive Inst where
  | mov (dst src : Nat)
  | zero32 (dst : Nat)
  | mov32 (dst value : Nat)
  | mov64 (dst value : Nat)
  | load (dst : Nat) (off : Int)
  | store (off : Int) (src : Nat)
  | importWord (off : Int) (index : Nat)
  | rr (op : Alu) (dst src : Nat)
  | ri (op : Alu) (dst lo : Nat)
  | imul (dst src lo : Nat)
  | rrr (op : Alu) (dst lhs rhs : Nat)
  deriving DecidableEq, Repr

inductive Place where
  | reg (r : Nat)
  | frame (off : Int)
  | incoming (index : Nat)
  deriving DecidableEq, Repr

structure Domain (α : Type) where
  lit : Nat → α
  arg : Nat → α
  bin : Alu → α → α → α

def concrete (args : Nat → Nat) : Domain Nat := ⟨word, fun i => word (args i), Alu.run⟩

abbrev File (α : Type) := Place → Option α

def combine {α : Type} (f : α → α → α) : Option α → Option α → Option α
  | some a, some b => some (f a b)
  | _, _ => none

def Inst.exec {α : Type} (d : Domain α) (m : File α) : Inst → File α
  | .mov r s => put m (.reg r) (m (.reg s))
  | .zero32 r => put m (.reg r) (some (d.lit 0))
  | .mov32 r x => put m (.reg r) (some (d.lit (x % 2^32)))
  | .mov64 r x => put m (.reg r) (some (d.lit x))
  | .load r o => put m (.reg r) (m (.frame o))
  | .store o s => put m (.frame o) (m (.reg s))
  | .importWord off i => put m (.frame off) (m (.incoming i))
  | .rr a r s => put m (.reg r) (combine (d.bin a) (m (.reg r)) (m (.reg s)))
  | .ri a r lo => put m (.reg r) (combine (d.bin a) (m (.reg r)) (some (d.lit (signExtend32 lo))))
  | .imul r s lo =>
    put m (.reg r) (combine (d.bin .mul) (m (.reg s)) (some (d.lit (signExtend32 lo))))
  | .rrr a r x y => put m (.reg r) (combine (d.bin a) (m (.reg x)) (m (.reg y)))

def execute {α : Type} (d : Domain α) (m : File α) (code : List Inst) : File α :=
  code.foldl (Inst.exec d) m

theorem execute_append {α : Type} (d : Domain α) (m : File α) (x y : List Inst) :
    execute d m (x ++ y) = execute d (execute d m x) y := by
  simp [execute]

theorem spill_reload {α : Type} (d : Domain α) (m : File α) (o : Int) (r s : Nat) :
    execute d m [.store o r, .load s o] (.reg s) = m (.reg r) := by
  simp [execute, Inst.exec]

theorem spill_survives {α : Type} (d : Domain α) (m : File α) (o p : Int)
    (r s t : Nat) (h : o ≠ p) :
    execute d m [.store o r, .store p s, .load t o] (.reg t) = m (.reg r) := by
  simp [execute, Inst.exec, put, h]

def regForm (arch : Arch) (a : Alu) (dst lhs rhs : Nat) : List Inst :=
  match arch with
  | .x86_64 => [.mov dst lhs, .rr a dst rhs]
  | .aarch64 => [.rrr a dst lhs rhs]

def immForm (a : Alu) (dst src lo : Nat) : List Inst :=
  if a = .mul then [.imul dst src lo] else [.mov dst src, .ri a dst lo]

theorem regForm_correct {α : Type} (d : Domain α) (m : File α) (arch : Arch)
    (a : Alu) (dst lhs rhs : Nat) (h : rhs ≠ dst) :
    execute d m (regForm arch a dst lhs rhs) (.reg dst) =
      combine (d.bin a) (m (.reg lhs)) (m (.reg rhs)) := by
  cases arch <;> simp [regForm, execute, Inst.exec, put, h]

theorem immForm_correct {α : Type} (d : Domain α) (m : File α) (a : Alu)
    (dst src lo value : Nat) (h : foldImm value = some lo) :
    execute d m (immForm a dst src lo) (.reg dst) =
      combine (d.bin a) (m (.reg src)) (some (d.lit value)) := by
  cases a <;> simp [immForm, execute, Inst.exec, (foldImm_correct h).2]

theorem folded_rhs {α : Type} (d : Domain α) (m : File α) (a : Alu)
    (dst src rhs lo value : Nat) (h : foldImm value = some lo) (different : rhs ≠ dst)
    (known : m (.reg rhs) = some (d.lit value)) :
    execute d m (immForm a dst src lo) (.reg dst) =
      execute d m (regForm .x86_64 a dst src rhs) (.reg dst) := by
  rw [immForm_correct d m a dst src lo value h, regForm_correct d m _ _ _ _ _ different, known]

end Flurry.Neo.TPDE
