import Flurry.Neo.Mach.Access

namespace Flurry.Neo.Mach

def cmpResult (op : Opcode) (a b : Nat) : Option Flags :=
  let cmp := fun w => compareFlags op.arch w a b false
  let test := fun w => compareFlags op.arch w a b true
  match op with
  | .x86 .cmp_rr64 | .arm .cmp_rr64 | .arm .cmp_ri12 => some (cmp 64)
  | .x86 .cmp_ri32 => some (compareFlags .x86_64 64 a (sx32 b) false)
  | .x86 .cmp_rr32 | .x86 .cmp_ri32_w32 | .arm .cmp_rr32 => some (cmp 32)
  | .x86 .cmp_rr16 | .x86 .cmp_ri16 => some (cmp 16)
  | .x86 .cmp_rr8 | .x86 .cmp_ri8 => some (cmp 8)
  | .x86 .test_rr64 | .arm .tst_rr64 => some (test 64)
  | .x86 .test_rr32 => some (test 32)
  | _ => none

def State.condition (s : State) (op : Opcode) (cc : Nat) : Option Bool :=
  s.flags.bind (fun flags => flags.condition op.arch cc)

def branchTaken (s : State) (op : Opcode) (xs : List Nat) : Option Bool :=
  match op, xs with
  | .x86 .jmp, [] | .arm .b, [] => some true
  | .x86 .jcc_z, [] => s.condition op 4
  | .x86 .jcc_nz, [] => s.condition op 5
  | .x86 .jcc_cc, [k] | .arm .b_cond, [k] => s.condition op k
  | .arm .cbz, [a] => some (a % 2^64 == 0)
  | .arm .cbnz, [a] => some (a % 2^64 != 0)
  | .arm .tbz, [a,k] => some (!(a.testBit (k%64)))
  | .arm .tbnz, [a,k] => some (a.testBit (k%64))
  | _, _ => none

def selectResult (s : State) (i : Inst) (xs : List Nat) : Option State := do
  let selectValue := fun (cc yes no yi ni : Nat) (keep : Bool) => do
    let takeYes ← s.condition i.op cc
    let source ← i.uses[if takeYes then yi else ni]?
    s.result i (if takeYes then yes else no)
      (if takeYes || keep then s.origins source else none)
  match i.op, xs with
  | .x86 .setcc_r8, [k] | .arm .cset_cc, [k] =>
    s.result i (if ← s.condition i.op k then 1 else 0)
  | .x86 .cmovcc_rr64, [a,b,k] => selectValue k b a 1 0 true
  | .arm .csel_cc, [a,b,k] => selectValue k a b 0 1 true
  | .arm .csinc_cc, [a,b,k] => selectValue k a ((b+1)%2^64) 0 1 false
  | .arm .csinv_cc, [a,b,k] => selectValue k a (invBits 64 b) 0 1 false
  | .arm .csneg_cc, [a,b,k] => selectValue k a ((2^64 - b%2^64)%2^64) 0 1 false
  | _, _ => none

def collectValues (s : State) (i : Inst) : Option (List Value) :=
  (i.operands.filter Operand.isUse).mapM (fun o => s.value? o.payload (8 * o.cls.byteSize))

def collapseValues : List Value → Value
  | [] => .unit
  | [x] => x
  | xs => .aggregate xs

/-- Register parameters arrive in anchor order. This interface consumes
    *physical pieces* after ABI classification, including any hidden ones. -/
def consumeArg (s : State) (i : Inst) : Option State := do
  let a ← s.args[s.argIndex]?
  let dst ← s.result i (← bitsOf a) (originOf a)
  return { dst with argIndex := s.argIndex + 1 }

def frameAddress (s : State) (i : Inst) : Option State := do
  let base ← s.pointer (← i.operands[1]?)
  let disp := (i.operands[2]?.map Operand.payload).getD 0
  let p ← displaced base (signed 32 disp)
  s.result i p.addr (some p)

def controlStep (f : Func) (s : State) (i : Inst) (xs : List Nat) : Option State := do
  if let some takeBranch := branchTaken s i.op xs then
    let [target] := i.targets | none
    if takeBranch then jump f s target else some s.advance
  else
    if let [a,b] := xs then
      if let some flags := cmpResult i.op a b then
        return { s.advance with flags := some flags }
    match i.op with
    | .x86 .nop | .arm .nop =>
      if i.defs.isEmpty then some s.advance else consumeArg s i
    | .x86 .load_stack_arg | .arm .ldr_stack_param | .arm .ldr_stack_param_off
    | .arm .param_def => consumeArg s i
    | .x86 .osdc_drop_anchor | .x86 .lea_disp | .arm .addr_slot => frameAddress s i
    | .x86 .ret | .arm .ret =>
      let values ← collectValues s i
      return s.finish (.returned (collapseValues values))
    | .x86 .ud2 | .arm .brk => return s.finish (.trapped .unreachable)
    | .x86 .vzeroupper | .arm .yield_hint | .x86 .pause_hint
    | .arm .prefetch_m | .x86 .prefetch_m => return s.advance
    | _ => selectResult s i xs

/-- The host oracle is an explicit argument for programs which call out.
    Unresolved direct symbols and indirect addresses have distinct keys. -/
inductive Callee where
  | direct (sym : Nat)
  | indirect (addr : Nat)
  deriving Repr, DecidableEq

structure Invocation where
  callee : Callee
  args : List Value
  tail : Bool
  mem : Memory

abbrev Host := Invocation → Option Outcome

def invocation (s : State) (i : Inst) : Option Invocation := do
  let vs ← collectValues s i
  match i.op with
  | .x86 .call_sym | .arm .bl_sym | .x86 .jmp_sym | .arm .b_sym =>
    let sym ← i.operands.find? (fun o => o.role == .sym_ref)
    let tail := i.op == .x86 .jmp_sym || i.op == .arm .b_sym
    return ⟨.direct sym.payload, vs, tail, s.mem⟩
  | .x86 .call_r | .arm .blr | .x86 .jmp_r | .arm .br_tail =>
    let addr :: args := vs | none
    let tail := i.op == .x86 .jmp_r || i.op == .arm .br_tail
    return ⟨.indirect (← bitsOf addr), args, tail, s.mem⟩
  | _ => none

def invoke (host : Host) (s : State) (i : Inst) (call : Invocation) : Option (Trace × State) := do
  let out ← host call
  let next := { s.advance with mem := out.mem, flags := none }
  if call.tail then return (out.trace, next.finish out.exit)
  match out.exit with
  | .returned v =>
    let vals := match v with
      | .aggregate vs => vs
      | .unit => []
      | _ => [v]
    return (out.trace, ← next.bindArgs i.defs vals)
  | .trapped fault => return (out.trace, next.finish (.trapped fault))
  | .error _ _ _ => none -- A returning host call must first encode the error ABI.

end Flurry.Neo.Mach
