import Flurry.Neo.Flow.Scalar

/-!
Word rules used by `egraph/src/rule_ir.fl`. Keep target availability,
guard, and bit equality separate. In particular a certificate digest
alone does not justify replacing checked arithmetic by wrapping arithmetic.
-/
namespace Flurry.Neo.FlowOpt.Rules

open Flow

inductive Family where
  | pow2_rem_mask | redundant_mask | blsr | andn | bextr | sbfx | extr | madd
  deriving Repr, DecidableEq

structure Features where
  bmi1 : Bool := false
  neon : Bool := false
  deriving Repr, DecidableEq

def Family.supported (f : Family) (t : Features) : Bool :=
  match f with
  | .pow2_rem_mask | .redundant_mask => true
  | .blsr => t.bmi1
  | .andn | .bextr => t.bmi1 || t.neon
  | .sbfx | .extr | .madd => t.neon

theorem pow2_rem_mask {k w : Nat} (x : Nat) (valid : k < w) :
    evalInt .int_urem .wrapping w false x (2^k) =
      evalInt .bit_and .wrapping w false x (2^k - 1) := by
  have divisor : 2^k < (2:Nat)^w := Nat.pow_lt_pow_of_lt (by decide) valid
  have mask : 2^k - 1 < (2:Nat)^w := Nat.lt_of_le_of_lt (Nat.sub_le _ _) divisor
  have nonzero : (2:Nat)^k ≠ 0 := Nat.ne_of_gt (Nat.pow_pos (by decide))
  have small := Nat.lt_trans (Nat.mod_lt (x % 2^w) (Nat.pos_of_ne_zero nonzero)) divisor
  simp only [evalInt, show w ≠ 0 by omega, ite_false, Nat.mod_eq_of_lt divisor,
    Nat.mod_eq_of_lt mask, nonzero, Nat.and_two_pow_sub_one_eq_mod, Nat.mod_eq_of_lt small]

/-- The guard is over every bit of the actual input. -/
def Covers (mask x : Nat) : Prop :=
  ∀ i, x.testBit i = true → mask.testBit i = true

theorem redundant_mask {w x mask : Nat} (width : w ≠ 0)
    (cover : Covers mask (x % 2^w)) :
    evalInt .bit_and .wrapping w false x mask = some (x % 2^w) := by
  have same : (x % 2^w &&& mask % 2^w) = x % 2^w := by
    apply Nat.eq_of_testBit_eq
    intro i
    rw [Nat.testBit_and]
    cases hx : (x % 2^w).testBit i with
    | false => rfl
    | true =>
      have hi : i < w := by
        rw [Nat.testBit_mod_two_pow] at hx
        exact of_decide_eq_true (Bool.and_eq_true_iff.mp hx).1
      simp [hi, cover i hx]
  simp only [evalInt, width, ite_false, same, Nat.mod_mod]

theorem andn (x y w : Nat) :
    evalInt .bit_and .wrapping w false ((x % 2^w) ^^^ (2^w - 1)) y =
      evalInt .bit_andn .wrapping w false x y := by
  have bound : 2^w - 1 < (2:Nat)^w := by
    have : 0 < (2:Nat)^w := Nat.pow_pos (by decide)
    omega
  have low : x % 2^w < (2:Nat)^w := Nat.mod_lt x (Nat.pow_pos (by decide))
  have right : y % 2^w < (2:Nat)^w := Nat.mod_lt y (Nat.pow_pos (by decide))
  have comp := Nat.xor_lt_two_pow low bound
  have both := Nat.and_lt_two_pow ((x % 2^w) ^^^ (2^w - 1)) right
  simp only [evalInt, Nat.mod_eq_of_lt comp, Nat.mod_eq_of_lt both]

/-- The predecessor is modular. When x is zero its wrapped predecessor
is all ones, while Neo's blsr uses natural subtraction internally. -/
theorem blsr (w x : Nat) :
    evalInt .bit_and .wrapping w false x ((x % 2^w + 2^w - 1) % 2^w) =
      evalInt .bit_blsr .wrapping w false x 0 := by
  by_cases hz : x % 2^w = 0
  · simp [evalInt, hz]
  have small : x % 2^w < (2:Nat)^w := Nat.mod_lt x (Nat.pow_pos (by decide))
  have pred : x % 2^w - 1 < (2:Nat)^w := by omega
  have eq : (x % 2^w + 2^w - 1) % 2^w = x % 2^w - 1 := by
    rw [Nat.mod_eq_sub_mod (a := x % 2^w + 2^w - 1) (b := 2^w) (by omega), show x % 2^w + 2^w - 1 - 2^w = x % 2^w - 1 by omega]
    exact Nat.mod_eq_of_lt pred
  simp only [evalInt, eq, Nat.mod_eq_of_lt pred,
    Nat.mod_eq_of_lt (Nat.and_lt_two_pow (x % 2^w) pred)]

theorem madd (x y z w : Nat) (hw : w ≠ 0) :
    (evalInt .int_mul .wrapping w false x y).bind
      (fun product => evalInt .int_add .wrapping w false product z) =
    some ((x * y + z) % 2^w) := by
  have product : (x % 2^w * (y % 2^w)) % 2^w = (x * y) % 2^w :=
    (Nat.mul_mod x y _).symm
  simp only [evalInt, hw, ite_false, beq_self_eq_true, ite_true,
    Option.bind_some, product, Nat.mod_mod]
  exact congrArg some (Nat.add_mod (x * y) z (2^w)).symm

/-- The packed bit-field control consists of two octets. The carrier
must be wide enough to preserve the length in the high octet. -/
theorem bextr {w start len : Nat} (x : Nat)
    (fits : start + len * 256 < 2^w) (small : start < 256) (short : len < 256)
    (width : w ≠ 0) :
    evalInt .bit_bextr .wrapping w false x (start + len * 256) =
      some (((x % 2^w) >>> start) &&& (2^len - 1)) := by
  have lo : (start + len * 256) % 256 = start := by omega
  have hi : (start + len * 256) / 256 % 256 = len := by omega
  simp only [evalInt, width, ite_false, Nat.mod_eq_of_lt fits,
    lo, hi, Nat.and_two_pow_sub_one_eq_mod]

/-- For projection rules Neo encodes a source bit by its one-based
position, reserving zero for an injected zero. -/
inductive Projection where
  | unsignedField | signedField | rotate
  deriving DecidableEq, Repr

def Projection.guard (kind : Projection) (w start len : Nat) : Prop :=
  match kind with
  | .rotate => 0 < start ∧ start < w
  | .unsignedField | .signedField => 0 < len ∧ start + len ≤ w

def originBefore (kind : Projection) (w start len i : Nat) : Nat :=
  match kind with
  | .unsignedField => if i < len ∧ i + start < w then i + start + 1 else 0
  | .signedField =>
    let left := w - start - len
    let right := w - len
    let shifted := if i + right ≥ w then w - 1 else i + right
    shifted - left + 1
  | .rotate =>
    let right := if i + start < w then i + start + 1 else 0
    let left := if i ≥ w - start then i - (w - start) + 1 else 0
    right + left

def originAfter (kind : Projection) (w start len i : Nat) : Nat :=
  match kind with
  | .unsignedField => if i < len then start + i + 1 else 0
  | .signedField => if i < len then start + i + 1 else start + len
  | .rotate => (start + i) % w + 1

/-- Prove the projection at every lane, without the driver's finite
corner sampling or the maximum certified width of 128 bits. -/
theorem origin_equal (kind : Projection) {w start len i : Nat}
    (valid : kind.guard w start len) (lane : i < w) :
    originBefore kind w start len i = originAfter kind w start len i := by
  cases kind with
  | unsignedField =>
    change 0 < len ∧ start + len ≤ w at valid
    simp only [originBefore, originAfter]
    split <;> split <;> omega
  | signedField =>
    change 0 < len ∧ start + len ≤ w at valid
    simp only [originBefore, originAfter]
    split <;> split <;> omega
  | rotate =>
    change 0 < start ∧ start < w at valid
    simp only [originBefore, originAfter]
    by_cases first : start + i < w
    · rw [Nat.mod_eq_of_lt first]
      split <;> split <;> omega
    · rw [Nat.mod_eq_sub_mod (Nat.le_of_not_gt first),
        Nat.mod_eq_of_lt (show start + i - w < w by omega)]
      split <;> split <;> omega

def sample (x : Nat) : Nat → Bool
  | 0 => false
  | i + 1 => x.testBit i

def project (origin : Nat → Nat) (x w : Nat) : Nat → Bool :=
  fun i => if i < w then sample x (origin i) else false

theorem projection_equal (kind : Projection) {w start len : Nat}
    (valid : kind.guard w start len) (x : Nat) :
    project (originBefore kind w start len) x w =
      project (originAfter kind w start len) x w := by
  funext i
  unfold project
  by_cases h : i < w
  · rw [origin_equal kind valid h]
  · simp only [ite_eq_right h]

/-- The exact three independent inputs used by a local rule extraction.
    Leaves have already been evaluated, so a rewrite cannot silently drop
    the evaluation of a trapping operand. -/
structure Operands where
  x : Nat
  y : Nat := 0
  z : Nat := 0
  start : Nat := 0
  len : Nat := 0
  deriving DecidableEq, Repr

def Family.guard (f : Family) (w : Nat) (a : Operands) : Prop :=
  match f with
  | .pow2_rem_mask => a.start < w
  | .redundant_mask => Covers a.y (a.x % 2^w)
  | .blsr | .andn | .madd => True
  | .bextr | .sbfx => 0 < a.len ∧ a.start + a.len ≤ w
  | .extr => 0 < a.start ∧ a.start < w

inductive Meaning where
  | scalar (result : Option Nat)
  | projected (bits : Nat → Bool)

def meaning (after : Bool) (f : Family) (w : Nat) (a : Operands) : Meaning :=
  let eval (op : IntBinOp) := evalInt op .wrapping w false
  let projection (p : Projection) :=
    let origin := if after then originAfter else originBefore
    Meaning.projected (project (origin p w a.start a.len) a.x w)
  match f with
  | .pow2_rem_mask => .scalar <|
    if after then eval .bit_and a.x (2^a.start - 1) else eval .int_urem a.x (2^a.start)
  | .redundant_mask => .scalar <|
    if after then some (a.x % 2^w) else eval .bit_and a.x a.y
  | .blsr => .scalar <|
    if after then eval .bit_blsr a.x 0
    else eval .bit_and a.x ((a.x % 2^w + 2^w - 1) % 2^w)
  | .andn => .scalar <|
    if after then eval .bit_andn a.x a.y
    else eval .bit_and ((a.x % 2^w) ^^^ (2^w - 1)) a.y
  | .madd => .scalar <|
    if after then some ((a.x * a.y + a.z) % 2^w)
    else (eval .int_mul a.x a.y).bind (fun p => eval .int_add p a.z)
  | .bextr => projection .unsignedField
  | .sbfx => projection .signedField
  | .extr => projection .rotate

theorem guarded_equal (f : Family) {w : Nat} {a : Operands}
    (width : w ≠ 0) (ok : f.guard w a) :
    meaning false f w a = meaning true f w a := by
  cases f with
  | pow2_rem_mask => exact congrArg Meaning.scalar (pow2_rem_mask a.x (w := w) (k := a.start) ok)
  | redundant_mask => exact congrArg Meaning.scalar (redundant_mask (x := a.x) (mask := a.y) width ok)
  | blsr => exact congrArg Meaning.scalar (blsr w a.x)
  | andn => exact congrArg Meaning.scalar (andn a.x a.y w)
  | madd => exact congrArg Meaning.scalar (madd a.x a.y a.z w width)
  | bextr =>
    exact congrArg Meaning.projected
      (projection_equal .unsignedField (w := w) (start := a.start) (len := a.len) ok a.x)
  | sbfx =>
    exact congrArg Meaning.projected
      (projection_equal .signedField (w := w) (start := a.start) (len := a.len) ok a.x)
  | extr =>
    exact congrArg Meaning.projected
      (projection_equal .rotate (w := w) (start := a.start) (len := a.len) ok a.x)

def select (f : Family) (t : Features) (width cap : Nat)
    (mode : OverflowMode) : Bool :=
  f.supported t && decide (0 < width ∧ width ≤ cap ∧ cap ≤ 128) && mode == .wrapping

theorem select_sound {f : Family} {t : Features} {w cap : Nat} {mode : OverflowMode}
    (selected : select f t w cap mode = true) {a : Operands} (guarded : f.guard w a) :
    mode = .wrapping ∧ f.supported t = true ∧
      meaning false f w a = meaning true f w a := by
  simp only [select, Bool.and_eq_true, decide_eq_true_eq, beq_iff_eq] at selected
  exact ⟨selected.2, selected.1.1, guarded_equal f (Nat.ne_of_gt selected.1.2.1) guarded⟩

end Flurry.Neo.FlowOpt.Rules
