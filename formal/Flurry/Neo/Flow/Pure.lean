import Flurry.Neo.Flow.Scalar
import Flurry.Neo.Flow.Simd

namespace Flurry.Neo.Flow

def Env.read (e : Env) (vs : List Val) : Option (List Value) := vs.mapM e

def interval (w x lo hi : Nat) : Except Fault Value :=
  if lo ≤ hi ∧ hi ≤ w then .ok (.bits (hi-lo) ((x >>> lo) % 2^(hi-lo)))
  else .error .bounds

def splice (w x lo n y : Nat) : Except Fault Value :=
  if lo+n ≤ w then
    let lower := x % 2^lo
    let field := (y % 2^n) <<< lo
    let upper := (x % 2^w >>> (lo+n)) <<< (lo+n)
    .ok (.bits w (lower + field + upper))
  else .error .bounds

def displace (base : Ptr) (disp : Nat) : Except Fault Ptr :=
  let k := Int.ofNat base.offset + asSigned 32 disp
  if k < 0 ∨ base.storage + k.toNat ≥ 2^64 then .error .bounds
  else .ok { base with offset := k.toNat }

/-- Auxiliary field descriptors use offset in bits 0–7 and width in bits 8–15. -/
def packFields : List Nat → List Value → Except Fault Nat
  | [], [] => .ok 0
  | d :: ds, .bits _ x :: xs => do
    let off := d%256
    let w := (d/256)%256
    if off+w > 64 then throw .bounds
    let rest ← packFields ds xs
    return rest ||| ((x % 2^w) <<< off)
  | _, _ => .error .invalidIR

def evalAggregate (aux : List Nat) (args : List Value) : Except Fault Value :=
  match aux with
  | 0x504B4147 :: count :: ds => do
    if count ≠ args.length then throw .invalidIR
    return .bits 64 (← packFields ds args)
  | _ => .ok (.aggregate args)

def evalBinary (ty : Nat) (aux : List Nat) (args : List Value) : Except Fault Value := do
  let opCode :: modeCode :: extra := aux | throw .invalidIR
  let some op := IntBinOp.decode opCode | throw .invalidIR
  let some mode := OverflowMode.decode modeCode | throw .invalidIR
  let w := widthOf ty
  match args with
  | [.bits _ cond, yes, no] =>
    if op = .cmov_select then return if cond = 0 then no else yes
    throw .invalidIR
  | [.bits _ a] =>
    let width := extra.head?.getD w
    unless [IntBinOp.bit_blsr, .bit_blsi, .bit_popcnt, .bit_lzcnt, .bit_tzcnt,
            .simd_prefix_xor].contains op && width ≤ 512 do throw .invalidIR
    let some v := evalInt op mode width (isSigned ty) a 0 | throw .invalidIR
    return .bits w v
  | [.bits _ a, .bits _ b] =>
    let some v := evalInt op mode w (isSigned ty) a b | do
      if [IntBinOp.int_udiv, .int_urem, .int_sdiv, .int_srem].contains op &&
          b % 2^w == 0 then throw .divisionByZero
      if mode == .elided_proven || op == .cmov_select || op == .simd_byte_lut then
        throw .invalidIR
      throw .overflow
    return .bits w v
  | _ => throw .badType

def evalComparison (aux : List Nat) (a b : Value) : Except Fault Value := do
  let code :: rest := aux | throw .invalidIR
  let some op := CmpKind.decode code | throw .invalidIR
  match a, b with
  | .bits wa x, .bits wb y =>
    let r ← match rest with
      | [] => pure (evalCmp op (max wa wb) x y)
      | [w] => FP.compareBits op w x y
      | _ => throw .invalidIR
    return .bits 1 (if r then 1 else 0)
  | .ptr p, .ptr q =>
    unless op == .eq || op == .ne do throw .badType
    return .bits 1 (if evalCmp op 64 p.addr q.addr then 1 else 0)
  | _, _ => throw .badType

/-- Immediate packets, computational nodes and logical aggregates. Memory-form
    projections, region selection, communication and exits have machine rules. -/
def evalPure (n : Node) (args : List Value) : Except Fault Value :=
  match n.op, args with
  | .const_unit, [] => .ok .unit
  | .const_int, [] | .const_float, [] => .ok (.bits (widthOf n.ty) n.data)
  | .const_sym, [] | .fn_addr, [] | .const_str, [] | .const_term, [] => .ok (.symbol n.data)
  | .int_binary, _ => evalBinary n.ty n.aux args
  | .int_unary, [.bits _ x] => do
    let w := widthOf n.ty
    let some y := evalUnary (n.aux.head?.getD 0) w x | throw .invalidIR
    return .bits w y
  | .scalar_cmp, [x,y] => evalComparison n.aux x y
  | .bool_logic, [.bits _ x] => .ok (.bits 1 (if x = 0 then 1 else 0))
  | .bool_logic, [.bits _ x, .bits _ y] =>
    match n.aux with
    | [1] => .ok (.bits 1 (if x ≠ 0 ∧ y ≠ 0 then 1 else 0))
    | [2] => .ok (.bits 1 (if x ≠ 0 ∨ y ≠ 0 then 1 else 0))
    | _ => .error .invalidIR
  | .scalar_conv, [.bits _ x] => FP.convert n.aux (widthOf n.ty) x
  | .float_unary, [.bits _ x] => FP.unary n.aux x
  | .float_binary, [.bits _ x, .bits _ y] => FP.binary n.aux x y
  | .simd_op, _ => evalSimd n.aux args
  | .bit_eq, [.bits wa x, .bits wb y] =>
    .ok (.bits 1 (if wa = wb ∧ x % 2^wa = y % 2^wb then 1 else 0))
  | .bit_index, [.bits w x, .bits _ k] => interval w x k (k+1)
  | .bit_index, [.bits w x] =>
    match n.aux with
    | [k] => interval w x k (k+1)
    | _ => .error .invalidIR
  | .bit_slice, [.bits w x] | .bit_window, [.bits w x] =>
    match n.aux with
    | [lo,hi] => interval w x lo hi
    | _ => .error .invalidIR
  | .bit_window, [.bits w x, .bits _ lo, .bits _ hi] => interval w x lo hi
  | .bit_update, [.bits w x, .bits _ y] =>
    match n.aux with
    | [lo,len] => splice w x lo len y
    | _ => .error .invalidIR
  | .bit_concat, [.bits wa x, .bits wb y] =>
    let low := n.aux.head?.getD wb
    if low ≤ wb then .ok (.bits (wa+low) ((x % 2^wa) * 2^low + y % 2^low))
    else .error .bounds
  | .tuple_make, _ | .array_make, _ | .record_make, _
  | .variant_make, _ | .union_make, _ => evalAggregate n.aux args
  | .field_get, [.aggregate fields] => do
    let some i := n.aux.head? | throw .invalidIR
    let some v := fields[i]? | throw .bounds
    return v
  | .field_get, [.bits w x] =>
    match n.aux with
    | [_,off,len,0] => interval w x (8*off) (8*(off+len))
    | _ => .error .invalidIR
  | .enum_tag_get, [.aggregate (tag :: _)] => .ok tag
  | .ptr_field, [.ptr p] => do
    let some disp := n.aux.head? | throw .invalidIR
    return .ptr (← displace p disp)
  | .ptr_elem, [.ptr p, .bits _ k] => do
    let stride :: rest := n.aux | throw .invalidIR
    return .ptr (← displace (p.advance (k*stride)) (rest.head?.getD 0))
  | .opt_none, [] => .ok (.aggregate [.bits 1 0])
  | .opt_some, [x] => .ok (.aggregate [.bits 1 1, x])
  | .err_wrap, _ => do
    let some tag := n.aux.head? | throw .invalidIR
    if args.length > 1 then throw .invalidIR
    return .aggregate [.bits 64 tag, args.head?.getD .unit]
  | .dyn_cast, _ => .ok (.aggregate args)
  | .runtime_trap, _ => .error .abort
  | _, _ => .error .unsupported

def pureStep (i : Nat) (n : Node) (e : Env) : Except Fault Env := do
  let some args := e.read n.inputs | throw .invalidIR
  let x ← evalPure n args
  return e.bind (.out i) x

theorem pureStep_bind (i : Nat) (n : Node) (e : Env) {xs : List Value} {x : Value}
    (hr : e.read n.inputs = some xs) (hx : evalPure n xs = .ok x) :
    pureStep i n e = .ok (e.bind (.out i) x) := by
  unfold pureStep
  rw [hr]
  simp [hx]
  rfl

theorem pureStep_retains_arg {i : Nat} {n : Node} {e e' : Env}
    (h : pureStep i n e = .ok e') (a : Nat) : e' (.arg a) = e (.arg a) := by
  cases hr : e.read n.inputs with
  | none => simp [pureStep, hr] at h
  | some xs =>
    cases hx : evalPure n xs with
    | error f => simp [pureStep, hr, hx] at h; cases h
    | ok v =>
      rw [pureStep_bind i n e hr hx] at h
      cases h
      exact Env.bind_other _ _ _ _ (by simp)

end Flurry.Neo.Flow
