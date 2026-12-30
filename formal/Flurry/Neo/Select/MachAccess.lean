import Flurry.Neo.Select.Access
import Flurry.Neo.Mach.Access

/-! Relating the byte-level footprint argument to Mach.address and Mach.accessStep.
The Mach address decoder uses a signed GPR index. Nonnegative source indices
therefore need a separate 63-bit bound even when the final address fits. -/
namespace Flurry.Neo.Select.Indexed

def descriptor (d : Direction) (size : Size) (form : Form) : Mach.MemOp :=
  match form with
  | .sib _ => ⟨decide (d = .store), size.bytes, .sib, false⟩
  | .arm _ => ⟨decide (d = .store), 0, .armIndex, false⟩

theorem decode_inst (id token : Nat) (d : Direction) (w : Size) (form : Form) (r : Regs) :
    Mach.memOp (inst id token d w form r).op = some (descriptor d w form) := by
  cases form <;> cases d <;> cases w <;> rfl

private theorem effective (p : Ptr) (j k : Nat) (small : j < 2^63)
    (fits : (p.advance (j*k)).addr < modulus) :
    Mach.displaced p (Mach.signed 64 j * (k : Int)) = some (p.advance (j*k)) := by
  have lim : j < 2^64 := by omega
  have sign : Mach.signed 64 j = Int.ofNat j := by
    change (if j % 2^64 < 2^63 then Int.ofNat (j % 2^64)
      else Int.ofNat (j % 2^64) - Int.ofNat (2^64)) = _
    rw [Nat.mod_eq_of_lt lim, ite_eq_left small]
  rw [sign]
  change Mach.displaced p (Int.ofNat (j*k)) = _
  have bound : p.storage + (p.offset + j*k) < Memory.addressLimit := fits
  change (show Option Ptr from do
    guard (0 ≤ ((p.offset + j*k : Nat) : Int) ∧ p.storage + (p.offset + j*k) < Memory.addressLimit)
    pure (p.advance (j*k))) = _
  have nonneg : 0 ≤ ((p.offset + j*k : Nat) : Int) := Int.natCast_nonneg _
  have permitted : guard (0 ≤ ((p.offset + j*k : Nat) : Int) ∧
      p.storage + (p.offset + j*k) < Memory.addressLimit) = some () := by
    unfold guard
    rw [ite_eq_left ⟨nonneg, bound⟩] <;> rfl
  rw [permitted] <;> rfl

private def calcAddress (s : Mach.State) (r : Regs) (k w : Nat) : Option Mach.Access := do
  let p ← s.pointer (rd r.base)
  let j ← s.regs r.index
  let q ← Mach.displaced p (Mach.signed 64 j * (k : Int))
  return ⟨q,w,1⟩

private def calcSib (s : Mach.State) (r : Regs) (k w : Nat) : Option Mach.Access := do
  let p ← s.pointer (rd r.base)
  let j ← s.regs r.index
  let q ← Mach.displaced p (Mach.signed 64 j * (k : Int) + Mach.signed 32 0)
  return ⟨q,w,1⟩

private theorem address_formula (s : Mach.State) (id token : Nat) (d : Direction)
    (w : Size) (form : Form) (r : Regs) :
    Mach.address s (inst id token d w form r) (descriptor d w form) =
      calcAddress s r (form.stride w) w.bytes := by
  cases form with
  | arm scaled => cases d <;> cases scaled <;> cases w <;> rfl
  | sib k =>
    have zero : Mach.signed 32 0 = 0 := rfl
    refine Eq.trans (b := calcSib s r k.bytes w.bytes) ?_ ?_
    · cases d <;> cases k <;> rfl
    · simp only [calcAddress, calcSib, Form.stride, zero, Int.add_zero]

theorem address_exact (s : Mach.State) (id token : Nat) (d : Direction)
    (w : Size) (form : Form) (r : Regs) {p : Ptr} {j : Nat}
    (base : s.pointer (rd r.base) = some p) (idx : s.regs r.index = some j)
    (small : j < 2^63) (fits : (p.advance (j * form.stride w)).addr < modulus) :
    Mach.address s (inst id token d w form r) (descriptor d w form) =
      some ⟨p.advance (j * form.stride w), w.bytes, 1⟩ := by
  rw [address_formula]
  simp [calcAddress, base, idx, effective p j _ small fits]

def runMemory (s : Mach.State) (i : Mach.Inst) : Option Mach.State :=
  (Mach.memOp i.op).bind (Mach.accessStep s i)

theorem run_load (s : Mach.State) (id token : Nat) (w : Size) (form : Form)
    (r : Regs) {p : Ptr} {j : Nat} (base : s.pointer (rd r.base) = some p)
    (idx : s.regs r.index = some j) (small : j < 2^63)
    (fits : (p.advance (j * form.stride w)).addr < modulus) :
    (runMemory s (inst id token .load w form r)).bind (fun t => t.regs r.data) =
      s.mem.read (p.advance (j * form.stride w)) w.bytes 1 := by
  let i := inst id token .load w form r
  let q := p.advance (j * form.stride w)
  have defs : i.defs = [r.data] := by cases form <;> rfl
  have read : (descriptor .load w form).write = false := by cases form <;> rfl
  have addr := address_exact s id token .load w form r base idx small fits
  unfold runMemory
  rw [decode_inst]
  change (Mach.accessStep s i (descriptor .load w form)).bind _ = _
  have run : Mach.accessStep s i (descriptor .load w form) =
      Mach.load s i ⟨q, w.bytes, 1⟩ := by
    unfold Mach.accessStep
    rw [addr]
    simp [read, q]
  rw [run]
  change _ = s.mem.read q w.bytes 1
  cases val : s.mem.read q w.bytes 1 <;>
    simp [Mach.load, val, Mach.State.result, defs, Mach.State.bindReg]

theorem run_store (s : Mach.State) (id token : Nat) (w : Size) (form : Form)
    (r : Regs) {p : Ptr} {j x : Nat} (base : s.pointer (rd r.base) = some p)
    (idx : s.regs r.index = some j) (value : s.regs r.data = some x)
    (plain : s.origins r.data = none) (small : j < 2^63)
    (fits : (p.advance (j * form.stride w)).addr < modulus) :
    (runMemory s (inst id token .store w form r)).map Mach.State.mem =
      s.mem.write (p.advance (j * form.stride w)) w.bytes 1 x := by
  let i := inst id token .store w form r
  let q := p.advance (j * form.stride w)
  have addr := address_exact s id token .store w form r base idx small fits
  unfold runMemory
  rw [decode_inst]
  change (Mach.accessStep s i (descriptor .store w form)).map _ = _
  have run : Mach.accessStep s i (descriptor .store w form) =
      Mach.store s ⟨q, w.bytes, 1⟩ (rd r.data) := by
    unfold Mach.accessStep
    rw [addr]
    cases form <;> rfl
  rw [run]
  change _ = s.mem.write q w.bytes 1 x
  cases update : s.mem.write q w.bytes 1 x <;>
    simp [Mach.store, rd, Mach.Operand.isUse, value, plain, update] <;> rfl

end Flurry.Neo.Select.Indexed
