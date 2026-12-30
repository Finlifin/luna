import Flurry.Neo.X86.Bytes

/-! Legacy r/m,r (register mode only), following encode.fl and encode_alu.fl.
The second operand occupies ModRM.reg. IMUL uses the opposite direction
and a two-byte opcode, handled separately by the scalar decoder. -/
namespace Flurry.Neo.X86

inductive Op where
  | mov | add | sub | band | bor | bxor | cmp | test | adc | sbb
  deriving DecidableEq, Repr

def Op.code : Op → Octet
  | .mov => 0x89
  | .add => 0x01
  | .sub => 0x29
  | .band => 0x21
  | .bor => 0x09
  | .bxor => 0x31
  | .cmp => 0x39
  | .test => 0x85
  | .adc => 0x11
  | .sbb => 0x19

def Op.parse (b : Octet) : Option Op :=
  match b.val with
  | 0x89 => some .mov
  | 0x01 => some .add
  | 0x29 => some .sub
  | 0x21 => some .band
  | 0x09 => some .bor
  | 0x31 => some .bxor
  | 0x39 => some .cmp
  | 0x85 => some .test
  | 0x11 => some .adc
  | 0x19 => some .sbb
  | _ => none

theorem Op.nonRex (op : Op) : op.code.val < 64 ∨ 80 ≤ op.code.val := by
  cases op <;> decide

@[simp] theorem Op.parse_code (op : Op) : parse op.code = some op := by
  cases op <;> rfl

structure RR where
  size : Size
  op : Op
  dst : Gpr
  src : Gpr
  deriving DecidableEq, Repr

def RR.emit (i : RR) : Bytes :=
  emitRex (regRex i.size i.dst i.src) ++ [i.op.code, modRM i.dst i.src]

def RR.decodeBody (r : Nat) : Bytes → Option (RR × Bytes)
  | oc :: b :: tail =>
    if 192 ≤ b.val then
      (Op.parse oc).map fun op =>
        (⟨sizeOfRex r, op, rmField r b.val, regField r b.val⟩, tail)
    else none
  | _ => none

def RR.decode (bs : Bytes) : Option (RR × Bytes) :=
  let (r, rest) := readRex bs
  decodeBody r rest

theorem RR.decode_emit (i : RR) (rest : Bytes) :
    decode (emit i ++ rest) = some (i, rest) := by
  obtain ⟨lo, hi⟩ := regRex_range i.size i.dst i.src
  obtain ⟨hs, hd, hr⟩ := regRex_fields i.size i.dst i.src
  unfold decode emit
  rw [List.append_assoc]
  simp only [List.cons_append, List.nil_append]
  rw [readRex_emit lo hi _ i.op.nonRex]
  simp [decodeBody, modRM_reg, hs, hd, hr]

theorem RR.no_ambiguous_prefix (i j : RR) (a b : Bytes)
    (h : i.emit ++ a = j.emit ++ b) : i = j ∧ a = b := by
  have p := congrArg decode h
  simpa only [decode_emit, Option.some.injEq, Prod.mk.injEq] using p

/-- Undef flags remain unknown, rather than becoming usable false bits.
IMUL for instance leaves only OF and CF defined. -/
structure Flags where
  cf : Option Bool := none
  ofl : Option Bool := none
  sf : Option Bool := none
  zf : Option Bool := none
  pf : Option Bool := none
  deriving DecidableEq, Repr

def Flags.evalPair (f : Flags) (i : Nat) : Option Bool :=
  match i with
  | 0 => f.ofl
  | 1 => f.cf
  | 2 => f.zf
  | 3 => do return (← f.cf) || (← f.zf)
  | 4 => f.sf
  | 5 => f.pf
  | 6 => do return (← f.sf) != (← f.ofl)
  | 7 => do return (← f.zf) || ((← f.sf) != (← f.ofl))
  | _ => none

def Flags.test (f : Flags) (cc : CC) : Option Bool :=
  let cond := f.evalPair (cc.val / 2)
  if cc.val % 2 = 0 then cond else cond.map Bool.not

def invertCond (cc : CC) : CC :=
  ⟨if cc.val % 2 = 0 then cc.val + 1 else cc.val - 1, by split <;> omega⟩

theorem Flags.invert (f : Flags) (cc : CC) :
    f.test (invertCond cc) = (f.test cc).map Bool.not := by
  have h₁ : (invertCond cc).val / 2 = cc.val / 2 := by
    unfold invertCond
    dsimp
    split <;> omega
  have h₂ : (invertCond cc).val % 2 = 0 ↔ cc.val % 2 ≠ 0 := by
    unfold invertCond
    dsimp
    split <;> omega
  simp only [test, h₁, h₂]
  by_cases h : cc.val % 2 = 0
  · simp [h]
  · cases f.evalPair (cc.val / 2) <;> simp [h]

def parity (x : Nat) : Bool :=
  (List.range 8).foldl (fun acc i => acc != x.testBit i) true

def signBit (w : Size) (x : Nat) : Bool := decide (w.modulus / 2 ≤ x)

def signed (w : Size) (x : Nat) : Int :=
  if signBit w x then (x : Int) - w.modulus else x

def resultFlags (w : Size) (out : Nat) (carry overflow : Bool) : Flags :=
  ⟨some carry, some overflow, some (signBit w out), some (out == 0), some (parity out)⟩

/-- Arguments are clipped on entry. The carry argument is ignored except
for ADC and SBB. NEG is SUB with the old destination on the right. -/
def opValue (w : Size) (op : Op) (a b c : Nat) : Nat :=
  w.clip <| match op with
  | .mov => b
  | .add => a + b
  | .adc => a + b + c
  | .sub | .cmp => a + w.modulus - b
  | .sbb => a + w.modulus - (b + c)
  | .band | .test => a &&& b
  | .bor => a ||| b
  | .bxor => a ^^^ b

def opFlags (w : Size) (op : Op) (a b c out : Nat) (old : Flags) : Flags :=
  let sa := signBit w a
  let sb := signBit w b
  let so := signBit w out
  match op with
  | .mov => old
  | .add | .adc =>
    resultFlags w out (decide (w.modulus ≤ a + b + (if op = .adc then c else 0)))
      ((sa == sb) && (sa != so))
  | .sub | .cmp | .sbb =>
    resultFlags w out (decide (a < b + (if op = .sbb then c else 0)))
      ((sa != sb) && (sa != so))
  | _ => resultFlags w out false false

abbrev Regs := Gpr → Nat

def put (rs : Regs) (d : Gpr) (x : Nat) : Regs := fun r => if r = d then x else rs r

@[simp] theorem put_self (rs : Regs) (d : Gpr) (x : Nat) : put rs d x d = x := by
  simp [put]

@[simp] theorem put_other (rs : Regs) {d r : Gpr} (x : Nat) (h : r ≠ d) :
    put rs d x r = rs r := by simp [put, h]

@[simp] theorem put_twice (rs : Regs) (d : Gpr) (x y : Nat) :
    put (put rs d x) d y = put rs d y := by
  funext r
  by_cases h : r = d <;> simp [put, h]

structure Bank where
  regs : Regs
  flags : Flags := {}

def alu (s : Bank) (w : Size) (op : Op) (dst : Gpr) (rhs : Nat) : Option Bank := do
  let a := w.clip (s.regs dst)
  let b := w.clip rhs
  let c ← if op = .adc ∨ op = .sbb then s.flags.cf.map Bool.toNat else some 0
  let out := opValue w op a b c
  let rs := if op = .cmp ∨ op = .test then s.regs else put s.regs dst out
  return ⟨rs, opFlags w op a b c out s.flags⟩

def RR.exec (i : RR) (s : Bank) : Option Bank := alu s i.size i.op i.dst (s.regs i.src)

def stepRR (bs : Bytes) (s : Bank) : Option (Bank × Bytes) := do
  let (i, rest) ← RR.decode bs
  let s' ← i.exec s
  return (s', rest)

theorem stepRR_emit (i : RR) (tail : Bytes) (s : Bank) :
    stepRR (i.emit ++ tail) s = (i.exec s).map (fun t => (t, tail)) := by
  unfold stepRR
  rw [RR.decode_emit]
  cases h : i.exec s <;> simp [h]

theorem move_rr (s : Bank) (w : Size) (d r : Gpr) (tail : Bytes) :
    stepRR ((RR.mk w .mov d r).emit ++ tail) s =
    some (⟨put s.regs d (w.clip (s.regs r)), s.flags⟩, tail) := by
  rw [stepRR_emit]
  simp [RR.exec, alu, opValue, opFlags]

theorem compare_unchanged (s : Bank) (w : Size) (d r : Gpr) (tail : Bytes) :
    (stepRR ((RR.mk w .cmp d r).emit ++ tail) s).map (fun p => p.1.regs) =
      some s.regs := by
  rw [stepRR_emit]
  simp [RR.exec, alu]

/-- Unlike a redundant MOV r64,r64, MOV r32,r32 is a real definition. -/
theorem self_move32 (s : Bank) (r : Gpr) (tail : Bytes) :
    (stepRR ((RR.mk .w32 .mov r r).emit ++ tail) s).map (fun p => p.1.regs r) =
    some (s.regs r % 4294967296) := by
  rw [move_rr]
  simp [Size.clip, Size.modulus]

theorem self_move64 (s : Bank) (r : Gpr) (tail : Bytes)
    (h : s.regs r < Size.w64.modulus) :
    stepRR ((RR.mk .w64 .mov r r).emit ++ tail) s = some (s, tail) := by
  have hs : put s.regs r (s.regs r) = s.regs := by
    funext q
    by_cases hq : q = r <;> simp [put, hq]
  rw [move_rr]
  simp [Size.clip, Nat.mod_eq_of_lt h, hs]

end Flurry.Neo.X86
