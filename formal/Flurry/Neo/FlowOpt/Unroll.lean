import Flurry.Neo.Core

/-!
Counted theta unrolling in `flow_ir/src/unroll.fl`. The IV is the rank in the
chosen comparison order (add 2^(w-1) for a signed IV). A rank difference fits
the unsigned domain for any ordered pair. The scalar epilogue is post-tested,
including on the path that bypasses the grouped loop. The proof accounts for
fuel in units of the original body, independent of the degree of unrolling.
-/
namespace Flurry.Neo.FlowOpt.Counted

structure Config where
  factor : Nat := 4
  maxBody : Nat := 48
  maxExpanded : Nat := 160
  costPerCopy : Nat := 64
  currentFrame : Nat := 0
  maxFrame : Option Nat := none
  deriving Repr, DecidableEq

/-- Unbounded naturals guard against overflow of a saturated cost estimate. -/
def Config.accepts (c : Config) (live step : Nat) : Bool :=
  decide (2 ≤ c.factor ∧ c.factor ≤ 8 ∧ 0 < step ∧
    c.factor * step ≤ 0x7fffffff ∧ live ≤ c.maxBody ∧
    live * c.factor ≤ c.maxExpanded) &&
  match c.maxFrame with
  | none => true
  | some cap => decide (c.currentFrame + c.costPerCopy * (c.factor - 1) ≤ cap)

theorem Config.frame_bound {c : Config} {live step cap : Nat}
    (h : c.accepts live step = true) (hc : c.maxFrame = some cap) :
    c.currentFrame + c.costPerCopy * (c.factor - 1) ≤ cap := by
  simp only [Config.accepts, hc, Bool.and_eq_true, decide_eq_true_eq] at h
  exact h.2

def canMain (iv limit stride : Nat) : Bool :=
  decide (iv < limit ∧ stride ≤ limit - iv)

theorem canMain_iff {iv limit stride : Nat} (pos : 0 < stride) :
    canMain iv limit stride = true ↔ iv + stride ≤ limit := by
  simp only [canMain, decide_eq_true_eq]
  omega

/-- The subtraction on the backedge is justified by the entry guard. -/
theorem backedge {start iv limit stride : Nat}
    (entered : canMain start limit stride = true) (pos : 0 < stride) :
    iv ≤ limit - stride ↔ canMain iv limit stride = true := by
  rw [canMain_iff pos] at entered ⊢
  omega

theorem lane_in_bounds {iv step limit factor lane : Nat}
    (h : canMain iv limit (factor * step) = true)
    (positive : 0 < step) (index : lane < factor) :
    iv + lane * step < limit ∧ iv + (lane + 1) * step ≤ limit := by
  have a := Nat.mul_le_mul_right step (show lane + 1 ≤ factor from index)
  rw [Nat.succ_mul] at a
  simp only [canMain, decide_eq_true_eq] at h
  rw [Nat.succ_mul]
  omega

variable {S : Type}

/-- S may include the whole memory, result tuple and accumulated trace. -/
abbrev Body (S : Type) := Nat → S → Except Fault S

def copies (f : Body S) (step : Nat) : Nat → Nat → S → Except Fault S
  | 0, _, s => .ok s
  | n + 1, i, s =>
    match f i s with
    | .error e => .error e
    | .ok s' => copies f step n (i + step) s'

/-- none means the evaluator exhausted its budget, distinct from a trap. -/
def scalar (f : Body S) (step limit : Nat) :
    Nat → Nat → S → Option (Except Fault S)
  | 0, _, _ => none
  | n + 1, i, s =>
    match f i s with
    | .error e => some (.error e)
    | .ok s' =>
      if i + step < limit then scalar f step limit n (i + step) s'
      else some (.ok s')

def after (f : Body S) (step limit rest next : Nat)
    (r : Except Fault S) : Option (Except Fault S) :=
  match r with
  | .error e => some (.error e)
  | .ok s =>
    if next < limit then scalar f step limit rest next s
    else some (.ok s)

/-- Cut a full bundle from a post-tested loop, including traps in a lane. -/
theorem cut (f : Body S) {step limit : Nat} (pos : 0 < step)
    (rest count i : Nat) (s : S) (nonempty : 0 < count)
    (fits : i + count * step ≤ limit) :
    scalar f step limit (count + rest) i s =
      after f step limit rest (i + count * step) (copies f step count i s) := by
  induction count generalizing i s with
  | zero => omega
  | succ n ih =>
    rw [Nat.succ_mul] at fits ⊢
    rw [Nat.succ_add, scalar, copies]
    cases f i s with
    | error e => rfl
    | ok s' =>
      cases n with
      | zero =>
        simp only [Nat.zero_mul, Nat.zero_add, copies, after]
      | succ k =>
        have extra := Nat.mul_le_mul_right step (show 1 ≤ k + 1 from Nat.succ_pos k)
        rw [Nat.one_mul] at extra
        have before : i + step < limit := by omega
        simp only [ite_eq_left before]
        rw [ih (i + step) s' (Nat.succ_pos k) (by omega)]
        rw [show i + step + (k + 1) * step = i + ((k + 1) * step + step) by omega]

/-- At exhaustion of the grouped budget the remaining scalar fuel is
retained. Bypassing the main loop always executes the original theta. -/
def grouped (f : Body S) (step limit factor tailFuel : Nat) :
    Nat → Nat → S → Option (Except Fault S)
  | 0, i, s => scalar f step limit tailFuel i s
  | groups + 1, i, s =>
    if canMain i limit (factor * step) then
      match copies f step factor i s with
      | .error e => some (.error e)
      | .ok s' =>
        let next := i + factor * step
        if next < limit then grouped f step limit factor tailFuel groups next s'
        else some (.ok s')
    else scalar f step limit ((groups + 1) * factor + tailFuel) i s

theorem grouped_eq_scalar (f : Body S) {step factor : Nat}
    (pos : 0 < step) (nonempty : 0 < factor)
    (limit tailFuel groups i : Nat) (s : S) :
    grouped f step limit factor tailFuel groups i s =
      scalar f step limit (groups * factor + tailFuel) i s := by
  induction groups generalizing i s with
  | zero => simp only [grouped, Nat.zero_mul, Nat.zero_add]
  | succ n ih =>
    rw [grouped]
    by_cases can : canMain i limit (factor * step) = true
    · rw [ite_eq_left can]
      have fits := (canMain_iff (Nat.mul_pos nonempty pos)).mp can
      rw [show (n + 1) * factor + tailFuel = factor + (n * factor + tailFuel) by
        rw [Nat.succ_mul]; omega]
      rw [cut f pos _ _ _ _ nonempty fits]
      cases copies f step factor i s with
      | error => rfl
      | ok => simp only [after, ih]
    · rw [ite_eq_right can]

theorem bypass_runs_body (f : Body S) {i limit : Nat} (h : limit ≤ i)
    (step factor tailFuel groups : Nat) (s : S) (hf : 0 < factor) :
    grouped f step limit factor tailFuel (groups + 1) i s = some (f i s) := by
  have bypass : canMain i limit (factor * step) ≠ true := by
    intro yes
    exact Nat.not_lt_of_ge h (of_decide_eq_true yes).1
  rw [grouped, ite_eq_right bypass, Nat.succ_mul]
  have positive : 0 < groups * factor + factor + tailFuel := by omega
  generalize groups * factor + factor + tailFuel = n at positive ⊢
  cases n with
  | zero => omega
  | succ k =>
    rw [scalar]
    cases f i s with
    | error => rfl
    | ok => simp only [ite_eq_right (show ¬i + step < limit by omega)]

/-- A pre-test outside the theta remains outside the transformation. -/
def pretested (limit i : Nat) (s : S)
    (loop : Nat → S → Option (Except Fault S)) : Option (Except Fault S) :=
  if i < limit then loop i s else some (.ok s)

theorem rotated_grouped (f : Body S) {step factor : Nat}
    (pos : 0 < step) (nonempty : 0 < factor)
    (limit tailFuel groups i : Nat) (s : S) :
    pretested limit i s (grouped f step limit factor tailFuel groups) =
      pretested limit i s (scalar f step limit (groups * factor + tailFuel)) := by
  simp only [pretested, grouped_eq_scalar f pos nonempty]

end Flurry.Neo.FlowOpt.Counted
