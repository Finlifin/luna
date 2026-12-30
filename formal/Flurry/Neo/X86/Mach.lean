import Flurry.Neo.X86.Machine
import Flurry.Neo.Mach.Pure

/-! Track 2. Physical assignment and scalar templates from emit_mach_inst.fl.
These templates consume post-edit GPR operands. They reject extra hidden
operands, unallocated temporaries and vector overloads. `ret` requires a
frameless body with no callee saves or vzeroupper obligation. -/
namespace Flurry.Neo.X86

def gpr (n : Nat) : Option Gpr := if h : n < 16 then some ⟨n, h⟩ else none

def resolveGpr (f : Mach.Func) (o : Mach.Operand) : Option Gpr := do
  guard (o.cls = .gpr32 ∨ o.cls = .gpr64)
  guard (o.isUse || o.isDef)
  if let some p := o.fixed? then return ← gpr p
  let some (.reg p) ← f.assigned[o.payload]? | none
  gpr p

theorem resolveGpr_fixed (f : Mach.Func) (x : Gpr) :
    resolveGpr f { role := .fixed_use, aux := x.val } = some x := by
  simp [guard, resolveGpr, Mach.Operand.fixed?, Mach.Operand.isUse, gpr, x.isLt]

theorem resolveGpr_spilled (f : Mach.Func) (v slot : Nat)
    (h : f.assigned[v]? = some (some (.stack slot))) :
    resolveGpr f { role := .use_vreg, payload := v } = none := by
  simp [resolveGpr, Mach.Operand.fixed?, Mach.Operand.isUse, h]

def resolveDisp (f : Mach.Func) (depth : Int) (o : Mach.Operand) (d : Int) : Option Addr := do
  if o.role = .mem_slot then
    let slot ← f.slots[o.payload]?
    guard (Rel.rel32.fits (slot.offset + d))
    return frameAddr (slot.offset + d) depth
  return .based (← resolveGpr f o) none d

inductive Binary where
  | add | sub | mul | band | bor | bxor
  deriving Repr, DecidableEq

def Binary.op : Binary → Option Op
  | .add => some .add
  | .sub => some .sub
  | .mul => none
  | .band => some .band
  | .bor => some .bor
  | .bxor => some .bxor

def Binary.inst (a : Binary) (w : Size) (d r : Gpr) : Insn :=
  match a.op with
  | none => .imul w d r
  | some opcode => .rr ⟨w, opcode, d, r⟩

def copyIf (w : Size) (d s : Gpr) : List Insn :=
  if d = s then [] else [.rr ⟨w, .mov, d, s⟩]

/-- For a right-aliased subtraction the subtrahend must survive until
the subtraction. NEG after reversed SUB restores the value. Flags are
not generally equivalent to direct SUB. -/
def binaryPlan (w : Size) (a : Binary) (d l r : Gpr) : List Insn :=
  if a = .add ∧ d ≠ l ∧ d ≠ r ∧ r ≠ 4 then
    [.mem w .lea d (.based l (some ⟨r, 0⟩) 0)]
  else if a = .add ∧ d ≠ l ∧ d ≠ r ∧ l ≠ 4 then
    [.mem w .lea d (.based r (some ⟨l, 0⟩) 0)]
  else if d ≠ l ∧ d = r then
    if a = .sub then [.rr ⟨w, .sub, d, l⟩, .neg w d]
    else [a.inst w d l]
  else copyIf w d l ++ [a.inst w d r]

def immediatePlan (w : Size) (a : Binary) (d l : Gpr) (x : Int) : List Insn :=
  if d ≠ l ∧ a = .add then [.mem w .lea d (.based l none x)]
  else if d ≠ l ∧ a = .sub ∧ x ≠ -2147483648 then [.mem w .lea d (.based l none (-x))]
  else match a.op with
    | none => [.imulImm w d l x]
    | some code => copyIf w d l ++ [.ri w code d x]

def rrKind : Mach.X86MachOp → Option (Size × Binary)
  | .add_rr64 => some (.w64, .add)
  | .sub_rr64 => some (.w64, .sub)
  | .imul_rr64 => some (.w64, .mul)
  | .and_rr64 => some (.w64, .band)
  | .or_rr64 => some (.w64, .bor)
  | .xor_rr64 => some (.w64, .bxor)
  | .add_rr32 => some (.w32, .add)
  | .sub_rr32 => some (.w32, .sub)
  | .imul_rr32 => some (.w32, .mul)
  | .and_rr32 => some (.w32, .band)
  | .or_rr32 => some (.w32, .bor)
  | .xor_rr32 => some (.w32, .bxor)
  | _ => none

def riKind : Mach.X86MachOp → Option (Size × Binary)
  | .add_ri32 => some (.w64, .add)
  | .sub_ri32 => some (.w64, .sub)
  | .imul_rri32 => some (.w64, .mul)
  | .and_ri32 => some (.w64, .band)
  | .or_ri32 => some (.w64, .bor)
  | .xor_ri32 => some (.w64, .bxor)
  | .add_ri32_w32 => some (.w32, .add)
  | .sub_ri32_w32 => some (.w32, .sub)
  | .imul_rri32_w32 => some (.w32, .mul)
  | .and_ri32_w32 => some (.w32, .band)
  | .or_ri32_w32 => some (.w32, .bor)
  | .xor_ri32_w32 => some (.w32, .bxor)
  | _ => none

def raw32 (o : Mach.Operand) : Option Nat :=
  if o.role = .imm32 ∧ o.payload < 2^32 then some o.payload else none

def memKind : Mach.X86MachOp → Option (Size × MemOp)
  | .mov_rm64 => some (.w64, .load)
  | .mov_rm32 => some (.w32, .load)
  | .mov_mr64 => some (.w64, .store)
  | .mov_mr32 => some (.w32, .store)
  | .osdc_drop_anchor | .lea_disp => some (.w64, .lea)
  | .lea_disp32 => some (.w32, .lea)
  | _ => none

def machPlan (f : Mach.Func) (i : Mach.Inst) (preserveFlags : Bool)
    (depth : Int := 0) : Option (List Insn) := do
  guard (f.arch = .x86_64)
  let .x86 op := i.op | none
  if let some (w, a) := rrKind op then
    let [d, l, r] := i.operands | none
    return binaryPlan w a (← resolveGpr f d) (← resolveGpr f l) (← resolveGpr f r)
  if let some (w, a) := riKind op then
    let [d, l, r] := i.operands | none
    return immediatePlan w a (← resolveGpr f d) (← resolveGpr f l) (Rel.rel32.sign (← raw32 r))
  if let some (w, m) := memKind op then
    let a :: b :: rest := i.operands | none
    let delta ← match rest with
      | [] => some 0
      | [o] => (raw32 o).map Rel.rel32.sign
      | _ => none
    let (reg, base) := if m = .store then (b, a) else (a, b)
    return [.mem w m (← resolveGpr f reg) (← resolveDisp f depth base delta)]
  match op, i.operands with
  | .mov_rr64, [d, s] =>
    return copyIf .w64 (← resolveGpr f d) (← resolveGpr f s)
  | .mov_rr32, [d, s] =>
    return [.rr ⟨.w32, .mov, ← resolveGpr f d, ← resolveGpr f s⟩]
  | .mov_ri32, [d, imm] =>
    let r ← resolveGpr f d
    let x ← raw32 imm
    if x = 0 ∧ !preserveFlags then return [.rr ⟨.w32, .bxor, r, r⟩]
    return [.imm .w32 r x]
  | .mov_ri64, [d, imm] =>
    guard (imm.role = .imm64_idx)
    return [.imm .w64 (← resolveGpr f d) (← f.imm64Pool[imm.payload]?)]
  | .cmp_rr64, [l, r] | .cmp_rr32, [l, r] | .test_rr64, [l, r] | .test_rr32, [l, r] =>
    let w : Size := if op = .cmp_rr64 ∨ op = .test_rr64 then .w64 else .w32
    let oc : Op := if op = .cmp_rr64 ∨ op = .cmp_rr32 then .cmp else .test
    return [.rr ⟨w, oc, ← resolveGpr f l, ← resolveGpr f r⟩]
  | .neg_r64, [d, l] | .not_r64, [d, l] =>
    let dst ← resolveGpr f d
    let part := if op = .neg_r64 then Insn.neg .w64 dst else .complement .w64 dst
    return copyIf .w64 dst (← resolveGpr f l) ++ [part]
  | .nop, _ => return []
  | .ret, [r] =>
    guard (r.role = .fixed_use ∧ r.aux = 0 ∧ r.cls = .gpr64)
    return [.ret]
  | .ret, [] => return [.ret]
  | .ud2, [] => return [.ud2]
  | _ , _ => none

def emitMach (f : Mach.Func) (i : Mach.Inst) (preserveFlags : Bool) (tail : Bytes) :
    Option Bytes := do
  let is ← machPlan f i preserveFlags
  checkedEmit is tail

theorem emitMach_sound {f : Mach.Func} {i : Mach.Inst} {preserve : Bool} {bs tail : Bytes}
    (h : emitMach f i preserve tail = some bs) :
    ∃ plan, machPlan f i preserve = some plan ∧ Decodes plan (bs ++ tail) tail := by
  cases p : machPlan f i preserve with
  | none => simp [emitMach, p] at h
  | some is =>
    refine ⟨is, rfl, checkedEmit_sound ?_⟩
    simpa [emitMach, p] using h

theorem subtraction_alias (w : Size) (d l : Gpr) (h : d ≠ l) :
    binaryPlan w .sub d l d = [.rr ⟨w, .sub, d, l⟩, .neg w d] := by
  simp [binaryPlan, h]

theorem subtraction_alias_correct (w : Size) (d l : Gpr) (s : State) :
    ((s.eval (.rr ⟨w, .sub, d, l⟩)).bind (fun t => t.eval (.neg w d))).map
      (fun t => t.bank.regs) =
    some (put s.bank.regs d (opValue w .sub (w.clip (s.bank.regs l))
      (w.clip (s.bank.regs d)) 0)) := by
  simp [State.eval, RR.exec, alu, State.aluResult, State.write, opValue]
  apply congrArg (put s.bank.regs d)
  cases w <;> simp [Size.clip, Size.modulus] <;> omega

/-- No operand alias restriction on the two-address ADD, including
doubling one register. This relates the Mach interpretation to execution
of decoded wire bytes with arbitrary code behind them. -/
theorem add64_wire (s : State) (d r : Gpr) (tail : Bytes) :
    (dispatch s ((RR.mk .w64 .add d r).emit ++ tail)).map
      (fun p => p.1.bank.regs d) =
    Mach.evalPure (.x86 .add_rr64) [s.bank.regs d, s.bank.regs r] := by
  rw [dispatch_rr]
  simp [State.eval, RR.exec, alu, opValue, State.aluResult]
  change some (((s.bank.regs d % 2^64) + (s.bank.regs r % 2^64)) % 2^64) =
    some ((s.bank.regs d + s.bank.regs r) % 2^64)
  rw [← Nat.add_mod]

theorem mov32_wire (s : State) (d r : Gpr) (tail : Bytes) :
    (dispatch s ((RR.mk .w32 .mov d r).emit ++ tail)).map
      (fun p => p.1.bank.regs d) = Mach.evalPure (.x86 .mov_rr32) [s.bank.regs r] := by
  rw [dispatch_rr]
  simp [State.eval, RR.exec, alu, opValue, State.aluResult] <;> rfl


def leafReg (r : Gpr) : Bool :=
  !ABI.sysvRegs.gpPreserved.testBit r.val && r != 4

def legalLeaf : Insn → Bool
  | .rr i => decide (i.op = .test ∨ i.op = .cmp) || leafReg i.dst
  | .mem _ .store _ _ | .ret | .nop | .ud2 => true
  | .mem _ _ d _ | .imm _ d _ | .ri _ _ d _ | .neg _ d | .complement _ d
  | .imul _ d _ | .imulImm _ d _ _ | .cmov _ _ d _ => leafReg d
  | .branch _ _ _ => false

/-- Reverse transfer of implicit EFLAGS liveness. It drives the
zero-materialization choice for MOV r32,0. -/
def leafBody (f : Mach.Func) : List Mach.Inst → Option (Bool × List Insn)
  | [] => some (false, [])
  | i :: rest => do
    let (live, tail) ← leafBody f rest
    let head ← machPlan f i live
    guard (head.all legalLeaf)
    return (i.flags.usesFlags || (live && !i.flags.defsFlags), head ++ tail)

def leafPlan (f : Mach.Func) : Option (List Insn) := do
  guard (f.entry = 0 ∧ f.arch = .x86_64)
  guard (f.callConv = .flurry_fast ∨ f.callConv = .sysv64 ∨ f.callConv = .c_abi)
  guard (f.slots.isEmpty && f.edits.isEmpty && f.copies.isEmpty)
  let [b] := f.blocks | none
  guard b.succs.isEmpty
  let (needFlags, is) ← leafBody f b.insts
  guard (!needFlags)
  let last :: rest := is.reverse | none
  guard (last = .ret ∨ last = .ud2)
  guard (rest.all fun i => decide (i ≠ .ret ∧ i ≠ .ud2))
  return is

def emitLeaf (f : Mach.Func) : Option Bytes := do
  checkedEmit (← leafPlan f) []

theorem emitLeaf_sound {f : Mach.Func} {code : Bytes} (h : emitLeaf f = some code) :
    ∃ is, leafPlan f = some is ∧ Decodes is code [] ∧
      is.length ≤ code.length ∧ code.length ≤ is.length * 15 := by
  cases p : leafPlan f with
  | none => simp [emitLeaf, p] at h
  | some is =>
    have ok : checkedEmit is [] = some code := by simpa [emitLeaf, p] using h
    have d : Decodes is code [] := by simpa using checkedEmit_sound ok
    exact ⟨is, rfl, d, by simpa using d.byte_limits⟩

end Flurry.Neo.X86
