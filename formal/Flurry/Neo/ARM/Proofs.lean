import Flurry.Neo.ARM.Emit
import Flurry.Neo.Mach.Pure
import Flurry.Neo.Flow.Scalar

namespace Flurry.Neo.ARM

set_option maxRecDepth 8192

theorem regStep_value (s : State) (op : RegOp) (w : Width) (d n m : Nat) (hd : d ≠ 31) :
    (regStep s op w d n m).regs d =
      regValue op w (s.zr n) (s.zr m) % modulus w := by
  simp only [regStep, State.write, ite_eq_right hd, State.put, ite_true]
  cases w <;> simp only [modulus, Width.bits, u64] <;> omega

theorem regStep_frame (s : State) (op : RegOp) (w : Width) (d n m k : Nat) (hk : k ≠ d) :
    let t := regStep s op w d n m
    t.regs k = s.regs k ∧ t.origin k = s.origin k ∧ t.mem = s.mem ∧
      t.pc = s.pc + 4 ∧ t.done = s.done := by
  by_cases h : d = 31 <;> simp [regStep, State.write, h, State.next, State.put, hk]

inductive Basic where
  | add | sub | andReg | orr | eor
  deriving DecidableEq

def Basic.mach : Basic → Mach.Aarch64MachOp
  | .add => .add_rr64
  | .sub => .sub_rr64
  | .andReg => .and_rr64
  | .orr => .orr_rr64
  | .eor => .eor_rr64

def Basic.alu : Basic → RegOp
  | .add => .add
  | .sub => .sub
  | .andReg => .andReg
  | .orr => .orr
  | .eor => .eor

def Basic.flow : Basic → Flow.IntBinOp
  | .add => .int_add
  | .sub => .int_sub
  | .andReg => .bit_and
  | .orr => .bit_or
  | .eor => .bit_xor

theorem basic_encoding (b : Basic) : regOpOf b.mach = some b.alu := by cases b <;> rfl

private theorem eval_add (x y : Nat) :
    Mach.evalPure (.arm .add_rr64) [x,y] = some ((x + y) % 2^64) := rfl

private theorem eval_sub (x y : Nat) :
    Mach.evalPure (.arm .sub_rr64) [x,y] = some ((x + 2^64 - y % 2^64) % 2^64) := rfl

private theorem eval_andReg (x y : Nat) :
    Mach.evalPure (.arm .and_rr64) [x,y] = some ((x &&& y) % 2^64) := rfl

private theorem eval_orr (x y : Nat) :
    Mach.evalPure (.arm .orr_rr64) [x,y] = some ((x ||| y) % 2^64) := rfl

private theorem eval_eor (x y : Nat) :
    Mach.evalPure (.arm .eor_rr64) [x,y] = some ((x ^^^ y) % 2^64) := rfl

theorem basic_agree (b : Basic) {x y : Nat} (hx : x < 2^64) (hy : y < 2^64) :
    Mach.evalPure (.arm b.mach) [x,y] = some (regValue b.alu .w64 x y % (2^64)) := by
  cases b <;> simp only [Basic.mach, Basic.alu, eval_add, eval_sub, eval_andReg,
    eval_orr, eval_eor, regValue, sumBits, modulus, Width.bits, Nat.mod_eq_of_lt hx,
    Nat.mod_eq_of_lt hy, Nat.mod_mod, Bool.false_eq_true, ite_false, ite_true]

theorem flow_mach (b : Basic) (sg : Bool) {x y : Nat} (hx : x < 2^64) (hy : y < 2^64) :
    Flow.evalInt b.flow .wrapping 64 sg x y = Mach.evalPure (.arm b.mach) [x,y] := by
  rw [basic_agree b hx hy]
  cases b <;> simp [Basic.flow, Basic.alu, Flow.evalInt, regValue, sumBits, modulus,
    Width.bits, Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy]

def basicInst (b : Basic) (ops : List Mach.Operand) : Mach.Inst :=
  { op := .arm b.mach, operands := ops }

/-- The emitter reads the allocation table. There is no all-distinct
premise on d,n,m: operands are read from the incoming state. -/
theorem basic_emit {f : Mach.Func} {ops : List Mach.Operand} {d n m : Nat}
    (b : Basic) (rd : regAt f ops 0 = some d) (rn : regAt f ops 1 = some n)
    (rm : regAt f ops 2 = some m) :
    emitInst f (basicInst b ops) = some [.reg b.alu .w64 d n m] := by
  simp [basicInst, emitInst, basic_encoding, rd, rn, rm]

theorem basic_correct {f : Mach.Func} {ops : List Mach.Operand} {d n m : Nat}
    (b : Basic) (rd : regAt f ops 0 = some d) (rn : regAt f ops 1 = some n)
    (rm : regAt f ops 2 = some m) (hd : d < 31) (hn : n < 31) (hm : m < 31)
    (s : State) (live : s.done = none) (entry : s.pc = 0)
    (hx : s.zr n < 2^64) (hy : s.zr m < 2^64) (tail : List Nat) :
    ∃ bs t, (emitInst f (basicInst b ops)).bind assemble = some bs ∧
      step (bs ++ tail) s = some ([], t) ∧ t.pc = 4 ∧ t.mem = s.mem ∧
      Mach.evalPure (.arm b.mach) [s.zr n, s.zr m] = some (t.regs d) ∧
      (∀ sg, Flow.evalInt b.flow .wrapping 64 sg (s.zr n) (s.zr m) = some (t.regs d)) ∧
      (∀ k, k ≠ d → t.regs k = s.regs k) := by
  have d32 : d < 32 := by omega
  have n32 : n < 32 := by omega
  have m32 : m < 32 := by omega
  let i := Inst.reg b.alu .w64 d n m
  let t := regStep s b.alu .w64 d n m
  have frame := regStep_frame s b.alu .w64 d n m 31 (by omega)
  have val : Mach.evalPure (.arm b.mach) [s.zr n, s.zr m] = some (t.regs d) := by
    unfold t
    rw [regStep_value _ _ _ _ _ _ (by omega)]
    exact basic_agree b hx hy
  refine ⟨le32 (word i), t, ?_, ?_, frame.2.2.2.1.trans (by omega),
    frame.2.2.1, val, fun sg => (flow_mach b sg hx hy).trans val, ?_⟩
  · rw [basic_emit b rd rn rm]
    simp [assemble, encode_reg b.alu .w64 d32 n32 m32, i]
  · have hfetch : fetch (le32 (word i) ++ tail) 0 = some i :=
      fetch_reg b.alu .w64 d32 n32 m32 tail
    simp only [step, live, entry, hfetch] <;> rfl
  · exact fun k h => (regStep_frame s b.alu .w64 d n m k h).1

/-- Track 1 selects these same register instructions with no Mach graph.
A checked packet uses the guarded trap sequence and cannot be silently
downgraded to wrapping. Saturation and proof-elided checks require their
own lowering evidence outside this fragment. -/
def tpdeInt (op : Flow.IntBinOp) (mode : Flow.OverflowMode) (w : Width) (sg : Bool)
    (d n m : Nat) : Option (List Inst) := do
  guard (d < 31 ∧ n < 31 ∧ m < 31)
  match op with
  | .int_add | .int_sub =>
    let sub := op == .int_sub
    match mode with
    | .checked_trap => return checked w sub sg d n m
    | .wrapping => return [.reg (if sub then .sub else .add) w d n m]
    | _ => none
  | .bit_and => return [.reg .andReg w d n m]
  | .bit_or => return [.reg .orr w d n m]
  | .bit_xor => return [.reg .eor w d n m]
  | .bit_andn => return [.reg .bic w d m n]
  | .bit_shl => return [.reg .lslv w d n m]
  | .bit_shr => return [.reg .lsrv w d n m]
  | .bit_sar => return [.reg .asrv w d n m]
  | .bit_rotr => return [.reg .rorv w d n m]
  | .int_mul =>
    guard (w = .w64 ∧ mode = .wrapping)
    return [.mulAcc false d n m 31]
  | .int_mulhi_u | .int_mulhi_s => return [.highMul (op == .int_mulhi_s) d n m]
  | .int_mulhi_u32 | .int_mulhi_s32 =>
    guard (m ≠ 16)
    return mulHi32 (op == .int_mulhi_s32) d n m
  | _ => none

def tpdePacket (node : Flow.Node) (d n m : Nat) : Option (List Nat) := do
  guard (node.op = .int_binary ∧ node.inputs.length = 2)
  let opCode :: modeCode :: _ := node.aux | none
  let op ← Flow.IntBinOp.decode opCode
  let mode ← Flow.OverflowMode.decode modeCode
  let width := Flow.widthOf node.ty
  guard (width = 32 ∨ width = 64)
  let w := if width = 32 then Width.w32 else .w64
  let is ← tpdeInt op mode w (Flow.isSigned node.ty) d n m
  assemble is

theorem tpde_mach {f : Mach.Func} {ops : List Mach.Operand} {d n m : Nat}
    (b : Basic) (sg : Bool) (rd : regAt f ops 0 = some d) (rn : regAt f ops 1 = some n)
    (rm : regAt f ops 2 = some m) (hd : d < 31) (hn : n < 31) (hm : m < 31) :
    tpdeInt b.flow .wrapping .w64 sg d n m = emitInst f (basicInst b ops) := by
  rw [basic_emit b rd rn rm]
  cases b <;> simp [tpdeInt, Basic.flow, Basic.alu, hd, hn, hm, guard]

/-- The hardware no-borrow bit has the opposite polarity to the trap
predicate on subtraction. -/
theorem checked_unsigned_sub (w : Width) (x y : Nat) :
    (sumFlags w true x y).holds (trapCC true false) = true ↔
      x % modulus w < y % modulus w := by
  simp [sumFlags, Flags.holds, trapCC]

theorem checked_unsigned_add (w : Width) (x y : Nat) :
    (sumFlags w false x y).holds (trapCC false false) = true ↔
      modulus w ≤ x % modulus w + y % modulus w := by
  simp [sumFlags, Flags.holds, trapCC]

theorem checked_signed (w : Width) (sub : Bool) (x y : Nat) :
    let z := if sub then signed w x - signed w y else signed w x + signed w y
    let half := Int.ofNat (modulus w / 2)
    (sumFlags w sub x y).holds (trapCC sub true) = true ↔ z < -half ∨ half ≤ z := by
  simp [sumFlags, Flags.holds, trapCC]

/-- A PC-indexed proof for a checked sequence anywhere inside successfully
assembled code. BRK reports the architectural abort, independently of any
mapping from BRK sites to front-end fault names. -/
theorem checked_path {is : List Inst} {bs : List Nat} {s : State} {k : Nat}
    (h : assemble is = some bs) (live : s.done = none) (pc : s.pc = 4 * k)
    (w : Width) (sub sg : Bool) (d n m : Nat)
    (ha : is[k]? = some (.reg (if sub then .subs else .adds) w d n m))
    (hb : is[k+1]? = some (.bcond (invert (trapCC sub sg)) 8))
    (hc : is[k+2]? = some (.brk 1)) :
    let t := regStep s (if sub then .subs else .adds) w d n m
    step bs s = some ([], t) ∧
    if (sumFlags w sub (s.zr n) (s.zr m)).holds (trapCC sub sg) then
      step bs t = some ([], t.next) ∧ step bs t.next = some ([], t.next.fault .abort)
    else step bs t = some ([], t.branch 8) := by
  let t := regStep s (if sub then .subs else .adds) w d n m
  have ht := regStep_frame s (if sub then .subs else .adds) w d n m (d+1) (by omega)
  have htLive : t.done = none := ht.2.2.2.2.trans live
  have htPc : t.pc = s.pc + 4 := ht.2.2.2.1
  have flags : t.flags = sumFlags w sub (s.zr n) (s.zr m) := by cases sub <;> rfl
  have hcc : trapCC sub sg < 14 := by cases sub <;> cases sg <;> decide
  have first : step bs s = some ([], t) := step_assembled h live pc ha
  have second := step_assembled h htLive (show t.pc = 4 * (k + 1) by omega) hb
  have third := step_assembled h (show t.next.done = none from htLive)
    (show t.next.pc = 4 * (k + 2) by change t.pc + 4 = _; omega) hc
  refine ⟨first, ?_⟩
  change step bs t = some ([], if t.flags.holds (invert (trapCC sub sg))
    then t.branch 8 else t.next) at second
  rw [holds_invert t.flags _ hcc, flags] at second
  cases he : (sumFlags w sub (s.zr n) (s.zr m)).holds (trapCC sub sg) with
  | true =>
    rw [he] at second
    exact ⟨second, third⟩
  | false =>
    rw [he] at second
    exact second

end Flurry.Neo.ARM
