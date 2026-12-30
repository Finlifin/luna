import Flurry.Neo.X86.Address
import Flurry.Neo.X86.Fixup

namespace Flurry.Neo.X86

inductive MemOp where
  | load | store | lea
  deriving DecidableEq, Repr

def MemOp.opcode : MemOp → Octet
  | .load => 0x8b
  | .store => 0x89
  | .lea => 0x8d

inductive Insn where
  | rr (i : RR)
  | imm (w : Size) (r : Gpr) (x : Nat)
  | ri (w : Size) (op : Op) (r : Gpr) (imm : Int)
  | mem (w : Size) (op : MemOp) (r : Gpr) (addr : Addr)
  | neg (w : Size) (r : Gpr)
  | complement (w : Size) (r : Gpr)
  | imul (w : Size) (dst src : Gpr)
  | imulImm (w : Size) (dst src : Gpr) (imm : Int)
  | cmov (w : Size) (cc : CC) (dst src : Gpr)
  | branch (b : Branch) (k : Rel) (delta : Int)
  | ret | nop | ud2
  deriving DecidableEq, Repr

def Op.group : Op → Option Nat
  | .add => some 0
  | .bor => some 1
  | .adc => some 2
  | .sbb => some 3
  | .band => some 4
  | .sub => some 5
  | .bxor => some 6
  | .cmp => some 7
  | _ => none

def Op.fromGroup : Nat → Option Op
  | 0 => some .add
  | 1 => some .bor
  | 2 => some .adc
  | 3 => some .sbb
  | 4 => some .band
  | 5 => some .sub
  | 6 => some .bxor
  | 7 => some .cmp
  | _ => none

def unaryBytes (w : Size) (r : Gpr) (ext : Nat) : Bytes :=
  emitRex (regRex w r 0) ++ [0xf7, modRM r (regOf ext)]

def Insn.emit : Insn → Option Bytes
  | .rr i => some i.emit
  | .ret => some [0xc3]
  | .nop => some [0x90]
  | .ud2 => some [0x0f, 0x0b]
  | .neg w r => some (unaryBytes w r 3)
  | .complement w r => some (unaryBytes w r 2)
  | .imul w d s => some (emitRex (regRex w s d) ++ [0x0f, 0xaf, modRM s d])
  | .imulImm w d s immediate => do
    guard (Rel.rel32.fits immediate)
    let (oc, k) : Octet × Rel := if Rel.rel8.fits immediate then (0x6b, .rel8) else (0x69, .rel32)
    return emitRex (regRex w s d) ++ [oc, modRM s d] ++ k.encode immediate
  | .cmov w cc d s =>
    some (emitRex (regRex w s d) ++ [0x0f, oct (0x40 + cc.val), modRM s d])
  | .imm w r x => do
    guard (x < w.modulus)
    return emitRex (regRex w r 0) ++ [oct (0xb8 + r.val % 8)] ++ little w.bytes x
  | .ri w op r immediate => do
    guard (Rel.rel32.fits immediate)
    let ext ← op.group
    let (opcode, k) : Octet × Rel :=
      if Rel.rel8.fits immediate then (0x83, .rel8) else (0x81, .rel32)
    return emitRex (regRex w r 0) ++ [opcode, modRM r (regOf ext)] ++ k.encode immediate
  | .mem w op r a => do
    let enc ← a.emit (r.val % 8)
    return emitRex (rex w (r.val / 8) enc.x enc.b) ++ [op.opcode] ++ enc.body
  | .branch b k d => do
    guard (k.fits d)
    let opcode ← b.opcode k
    return opcode ++ k.encode d

def readExt (rx : Nat) (bs : Bytes) : Option (Insn × Bytes) := do
  let oc :: rest := bs | none
  if oc.val = 0x0b then return (.ud2, rest)
  let m :: tail := rest | none
  guard (192 ≤ m.val)
  let d := regField rx m.val
  let s := rmField rx m.val
  let w := sizeOfRex rx
  if oc.val = 0xaf then return (.imul w d s, tail)
  guard (0x40 ≤ oc.val ∧ oc.val < 0x50)
  return (.cmov w (regOf (oc.val - 0x40)) d s, tail)

def readScalar (bs : Bytes) : Option (Insn × Bytes) := do
  let (rx, bytes) := readRex bs
  let oc :: body := bytes | none
  let w := sizeOfRex rx
  if 0xb8 ≤ oc.val ∧ oc.val < 0xc0 then
    let (x, tail) ← readLE w.bytes body
    return (.imm w (rmField rx oc.val) x, tail)
  match oc.val with
  | 0x0f => readExt rx body
  | 0x8b | 0x89 | 0x8d =>
    let (r, a, tail) ← Addr.decode rx body
    let op : MemOp := if oc.val = 0x8b then .load else if oc.val = 0x89 then .store else .lea
    return (.mem w op r a, tail)
  | 0xf7 =>
    let m :: tail := body | none
    guard (192 ≤ m.val)
    let r := rmField rx m.val
    match m.val / 8 % 8 with
    | 2 => return (.complement w r, tail)
    | 3 => return (.neg w r, tail)
    | _ => none
  | 0x69 | 0x6b =>
    let m :: rest := body | none
    guard (192 ≤ m.val)
    let k := if oc.val = 0x69 then Rel.rel32 else Rel.rel8
    let (d, tail) ← k.read rest
    return (.imulImm w (regField rx m.val) (rmField rx m.val) d, tail)
  | 0x81 | 0x83 =>
    let m :: rest := body | none
    guard (192 ≤ m.val)
    let op ← Op.fromGroup (m.val / 8 % 8)
    let k := if oc.val = 0x81 then Rel.rel32 else Rel.rel8
    let (d, tail) ← k.read rest
    return (.ri w op (rmField rx m.val) d, tail)
  | 0x90 => if rx = 64 then some (.nop, body) else none
  | 0xc3 => return (.ret, body)
  | _ => none

def decode (bs : Bytes) : Option (Insn × Bytes) :=
  match RR.decode bs with
  | some (i, rest) => some (.rr i, rest)
  | none =>
    match Branch.decode bs with
    | some (b, k, body) => do
      let (d, tail) ← k.read body
      return (.branch b k d, tail)
    | none => readScalar bs

@[simp] theorem decode_rr (i : RR) (tail : Bytes) :
    decode (i.emit ++ tail) = some (.rr i, tail) := by
  simp [decode, RR.decode_emit]

def emitAll : List Insn → Option Bytes
  | [] => some []
  | i :: rest => do
    let head ← i.emit
    let tail ← emitAll rest
    return head ++ tail

/-- Validate the *actual* stream, even when the last instruction has
other code behind it. Reencoding by itself would not enforce boundaries. -/
def audit : List Insn → Bytes → Bytes → Bool
  | [], bs, tail => decide (bs = tail)
  | i :: rest, bs, tail =>
    match decode bs with
    | none => false
    | some (j, more) =>
      decide (i = j ∧ more.length < bs.length ∧ bs.length ≤ more.length + 15)
        && audit rest more tail

inductive Decodes : List Insn → Bytes → Bytes → Prop where
  | nil (tail : Bytes) : Decodes [] tail tail
  | cons {i : Insn} {is : List Insn} {bs mid tail : Bytes}
      (head : decode bs = some (i, mid))
      (shorter : mid.length < bs.length)
      (bound : bs.length ≤ mid.length + 15)
      (rest : Decodes is mid tail) : Decodes (i :: is) bs tail

theorem audit_sound {is : List Insn} {bs tail : Bytes} (h : audit is bs tail = true) :
    Decodes is bs tail := by
  induction is generalizing bs with
  | nil =>
    simp [audit] at h
    subst bs
    exact .nil _
  | cons i rest ih =>
    rw [audit] at h
    cases e : decode bs with
    | none => simp [e] at h
    | some pair =>
      obtain ⟨j, more⟩ := pair
      simp only [e, Bool.and_eq_true, decide_eq_true_eq] at h
      obtain ⟨⟨rfl, short, bound⟩, good⟩ := h
      exact .cons e short bound (ih good)

theorem Decodes.byte_limits {is : List Insn} {bs tail : Bytes} (d : Decodes is bs tail) :
    is.length + tail.length ≤ bs.length ∧ bs.length ≤ is.length * 15 + tail.length := by
  induction d with
  | nil => simp
  | cons _ _ _ _ ih => simp only [List.length_cons]; omega

def checkedEmit (is : List Insn) (tail : Bytes) : Option Bytes := do
  let bytes ← emitAll is
  if audit is (bytes ++ tail) tail then some bytes else none

theorem checkedEmit_sound {is : List Insn} {bs tail : Bytes}
    (h : checkedEmit is tail = some bs) : Decodes is (bs ++ tail) tail := by
  cases e : emitAll is with
  | none => simp [checkedEmit, e] at h
  | some out =>
    by_cases a : audit is (out ++ tail) tail = true
    · simp [checkedEmit, e, a] at h
      subst bs
      exact audit_sound a
    · simp [checkedEmit, e, a] at h

end Flurry.Neo.X86
