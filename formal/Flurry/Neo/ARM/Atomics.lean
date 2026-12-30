import Flurry.Neo.ARM.Semantics

namespace Flurry.Neo.ARM

namespace Atomic

/-- At the machine boundary order 4 (seq_cst) and order 3 (acq_rel)
select the same pair of instruction letters. The language's SC order
still requires the consistency check on the whole history. -/
structure Config where
  lse : Bool
  size : Nat
  acq : Bool
  rel : Bool
  deriving DecidableEq, Repr

def config (lse : Bool) (bytes order : Nat) : Option Config := do
  guard (order ≤ 4)
  let size ← match bytes with
    | 1 => some 0
    | 2 => some 1
    | 4 => some 2
    | 8 => some 3
    | _ => none
  return ⟨lse, size, decide (order = 1 ∨ order ≥ 3), decide (order ≥ 2)⟩

def Config.width (c : Config) := if c.size = 3 then Width.w64 else .w32

def legal (r : Nat) : Bool := r < 31 && r != 16 && r != 17

def narrow (c : Config) (d : Nat) : List Inst :=
  if c.size < 2 then [.narrow d d (8 * 2 ^ c.size)] else []

/-- The temporary for the old value can be the destination only if the
pointer and operand are still readable after a failed exclusive store. -/
def fetchArith (c : Config) (sub : Bool) (d p v : Nat) : List Inst :=
  let op := if sub then RegOp.sub else .add
  let undo := if sub then RegOp.add else .sub
  if c.lse then
    if sub then [.reg .sub c.width 16 31 v, .lse false c.acq c.rel c.size 16 d p]
    else [.lse false c.acq c.rel c.size v d p]
  else
    let aliasing := d == p || d == v
    let tmp := if aliasing then 16 else d
    [.acquireExclusive c.acq c.size tmp p, .reg op c.width 16 tmp v,
     .storeExclusive c.rel c.size 17 16 p, .cb true .w32 17 (-12)] ++
      (if aliasing then .reg undo c.width d 16 v :: narrow c d else [])

def swap (c : Config) (d p v : Nat) : List Inst :=
  if c.lse then [.lse true c.acq c.rel c.size v d p] else
    let tmp := if d == p || d == v then 16 else d
    [.acquireExclusive c.acq c.size tmp p, .storeExclusive c.rel c.size 17 v p,
     .cb true .w32 17 (-8)] ++
      (if tmp = d then [] else [.reg .orr .w64 d 31 tmp])

/-- Flow compare-exchange loads the expected value indirectly and returns
a Boolean. On the failed compare the caller observes the old value in the
expected cell. Registers 16 and 17 are reserved across the whole loop. -/
def cmpxchg (c : Config) (d p expPtr desired : Nat) : List Inst :=
  let head := Inst.access true c.size 16 expPtr 0 true
  let writeBack := Inst.access false c.size 17 expPtr 0 true
  let compare := Inst.reg .subs c.width 31 17 16
  if c.lse then
    [head, .reg .orr .w64 17 31 16, .cas c.acq c.rel c.size 17 desired p,
     writeBack, compare, .select .csinc d 31 31 1]
  else
    [head, .acquireExclusive c.acq c.size 17 p, compare,
     .bcond 1 20, .storeExclusive c.rel c.size 17 desired p,
     .cb true .w32 17 (-16), .wide .movz .w64 d 0 1, .b false 12,
     writeBack, .wide .movz .w64 d 0 0]

def emitRmw (lse : Bool) (op bytes order d p v : Nat) : Option (List Inst) := do
  guard (legal d && legal p && legal v)
  let c ← config lse bytes order
  match op with
  | 2 => return swap c d p v
  | 5 => return fetchArith c false d p v
  | 6 => return fetchArith c true d p v
  | _ => none

def emitCAS (lse : Bool) (bytes order d p e v : Nat) : Option (List Inst) := do
  guard (legal d && legal p && legal e && legal v)
  return cmpxchg (← config lse bytes order) d p e v

theorem recovery (w : Width) (sub : Bool) (old v : Nat) (h : old < modulus w) :
    sumBits w (!sub) (sumBits w sub old v) v = old := by
  cases w <;> cases sub <;> simp [sumBits, modulus, Width.bits] at * <;> omega

/-- In the alias path x16 contains the new full register-width sum. Undoing
the operation before narrowing recovers the zero-extended exclusive load,
even for byte/halfword stores whose high bits were discarded. -/
theorem recovery_narrow (c : Config) (sub : Bool) (old v : Nat)
    (size : c.size ≤ 3) (h : old < 256 ^ (2 ^ c.size)) :
    let newVal := sumBits c.width sub old v
    sumBits c.width (!sub) newVal v % (256 ^ (2 ^ c.size)) = old := by
  have fits : old < modulus c.width := by
    have casesSize : c.size = 0 ∨ c.size = 1 ∨ c.size = 2 ∨ c.size = 3 := by omega
    rcases casesSize with e | e | e | e <;>
      simp [Config.width, e, modulus, Width.bits] at h ⊢ <;> omega
  exact (congrArg (fun n => n % (256 ^ (2 ^ c.size))) (recovery c.width sub old v fits)).trans
    (Nat.mod_eq_of_lt h)

theorem reserved_distinct {r : Nat} (hr : legal r = true) : r ≠ 16 ∧ r ≠ 17 := by
  simp [legal] at hr
  omega

theorem protected_operand (d p v : Nat) (hp : legal p = true) (hv : legal v = true) :
    let tmp := if d == p || d == v then 16 else d
    tmp ≠ p ∧ tmp ≠ v := by
  have hp' := reserved_distinct hp
  have hv' := reserved_distinct hv
  by_cases a : d = p
  · simp [a, Ne.symm hp'.1, Ne.symm hv'.1]
  by_cases b : d = v
  · simp [b, Ne.symm hp'.1, Ne.symm hv'.1]
  · simp [a,b]

theorem failed_exclusive (s : State) (rel : Bool) (size status rt rn : Nat)
    (lost : s.reservation = none) (hr : status ≠ rn) (ht : status ≠ rt)
    {p : Ptr} (target : s.atOffset rn 0 = some p) :
    storeExclusive s rel size status rt rn =
      some ([], ({ s.next with reservation := none } : State).write .w32 status 1) := by
  simp [storeExclusive, target, hr, ht, lost, guard]

theorem failure_status (s : State) (status : Nat) (h : status ≠ 31) :
    let t := s.next.write .w32 status 1
    t.mem = s.mem ∧ t.zr status = 1 ∧ t.pc = s.pc + 4 := by
  simp [State.write, State.next, State.put, State.zr, h, modulus, Width.bits, u64]

theorem retry_pc (pc : Nat) (h : pc < u64) (s : State)
    (pos : s.pc = pc + 12) (f : s.zr 17 = 1) :
    (execute s (.cb true .w32 17 (-12))).2.pc = pc := by
  have test : decide (s.zr 17 % modulus .w32 ≠ 0) = true := by rw [f]; decide
  simp only [execute, test]
  change signedField u64 ((s.pc : Int) + -12) = pc
  unfold signedField u64
  unfold u64 at h
  omega


example : encode (.acquireExclusive true 3 0 1) = some [0x20,0xfc,0x5f,0xc8] := by decide +kernel
example : encode (.storeExclusive true 3 17 16 2) = some [0x50,0xfc,0x11,0xc8] := by decide +kernel
example : encode (.lse false true true 3 2 0 1) = some [0x20,0x00,0xe2,0xf8] := by decide +kernel
example : encode (.cas true true 3 17 3 1) = some [0x23,0xfc,0xf1,0xc8] := by decide +kernel
example : emitRmw false 5 8 4 0 0 1 =
    some [.acquireExclusive true 3 16 0, .reg .add .w64 16 16 1,
          .storeExclusive true 3 17 16 0, .cb true .w32 17 (-12),
          .reg .sub .w64 0 16 1] := by decide
example : emitRmw false 5 8 4 0 1 17 = none := by decide

end Atomic
end Flurry.Neo.ARM
