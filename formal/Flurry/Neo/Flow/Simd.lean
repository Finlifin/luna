import Flurry.Neo.Flow.Float

namespace Flurry.Neo.Flow

def lane (w bits i : Nat) : Nat := bits / 2^(w*i) % 2^w

def packLanes (w : Nat) (xs : List Nat) : Nat :=
  xs.foldr (fun x hi => x % 2^w + 2^w * hi) 0

def maskCmp : SimdSubOp → Option CmpKind
  | .cmpeq_mask => some .eq
  | .cmpne_mask => some .ne
  | .cmplt_u_mask => some .ult
  | .cmple_u_mask => some .ule
  | .cmpgt_u_mask => some .ugt
  | .cmpge_u_mask => some .uge
  | .cmplt_s_mask => some .slt
  | .cmple_s_mask => some .sle
  | .cmpgt_s_mask => some .sgt
  | .cmpge_s_mask => some .sge
  | _ => none

def reduceOp : SimdSubOp → Option SimdSubOp
  | .reduce_add => some .add
  | .reduce_xor => some .bit_xor
  | .reduce_min_s => some .min_s
  | .reduce_max_s => some .max_s
  | .reduce_min_u => some .min_u
  | .reduce_max_u => some .max_u
  | _ => none

def laneOp (op : SimdSubOp) (w a b : Nat) : Except Fault Nat :=
  let mask := lowMask w
  match op with
  | .cmpeq => .ok (if a = b then mask else 0)
  | .cmpgt_s => .ok (if asSigned w a > asSigned w b then mask else 0)
  | .cmplt_u => .ok (if a < b then mask else 0)
  | .bit_and => .ok (a &&& b)
  | .bit_or => .ok (a ||| b)
  | .bit_xor => .ok (a ^^^ b)
  | .bit_andnot => .ok ((a ^^^ mask) &&& b)
  | .add => .ok ((a+b)%2^w)
  | .sub => .ok ((a+2^w-b)%2^w)
  | .mul => .ok ((a*b)%2^w)
  | .min_u => .ok (min a b)
  | .max_u => .ok (max a b)
  | .min_s => .ok (if asSigned w a ≤ asSigned w b then a else b)
  | .max_s => .ok (if asSigned w a ≥ asSigned w b then a else b)
  | .shl_imm | .shl_vec | .shl_scalar => .ok (if b ≥ w then 0 else (a <<< b)%2^w)
  | .shr_u_imm | .shr_u_vec | .shr_u_scalar => .ok (if b ≥ w then 0 else a >>> b)
  | .sar_s_imm | .sar_s_vec | .sar_s_scalar => .ok (arithShift w a (min w b))
  | .rotr_imm => .ok (rotateRight w a b)
  | .float_add => do return FP.arithmetic .add (← FP.format w) a b
  | .float_sub => do return FP.arithmetic .sub (← FP.format w) a b
  | .float_mul => do return FP.arithmetic .mul (← FP.format w) a b
  | .float_div => do return FP.arithmetic .div (← FP.format w) a b
  | _ => .error .invalidIR

def evalSimd (aux : List Nat) (args : List Value) : Except Fault Value := do
  let code :: w :: count :: imm :: _ := aux | throw .invalidIR
  let some op := SimdSubOp.decode code | throw .invalidIR
  unless [8,16,32,64].contains w && count > 0 && count*w ≤ 512 do throw .invalidIR
  let ids := List.range count
  let emit := fun f : Nat → Nat => Value.bits (count*w) (packLanes w (ids.map f))
  match args with
  | [.bits _ x] =>
    let a := lane w x
    if let some bin := reduceOp op then
      let v ← ids.tail.foldlM (fun acc i => laneOp bin w acc (a i)) (a 0)
      return .bits w v
    match op with
    | .splat => return emit (fun _ => x)
    | .msb_mask => return .bits 64 (packLanes 1 (ids.map fun i => a i >>> (w-1)))
    | .bit_not => return emit (fun i => a i ^^^ lowMask w)
    | .srl_nibble => return emit (fun i => a i >>> 4)
    | .extract_lane =>
      if imm ≥ count then throw .bounds
      return .bits w (a imm)
    | .shl_imm | .shr_u_imm | .sar_s_imm | .rotr_imm =>
      return .bits (count*w) (packLanes w (← ids.mapM fun i => laneOp op w (a i) imm))
    | _ => throw .invalidIR
  | [.bits _ x, .bits _ y] =>
    let a := lane w x
    let b := lane w y
    if let some cc := maskCmp op then
      return .bits 64 (packLanes 1 (ids.map fun i => if evalCmp cc w (a i) (b i) then 1 else 0))
    match op with
    | .extract_lane =>
      if y ≥ count then throw .bounds
      return .bits w (a y)
    | .shuf_lut =>
      unless w == 8 && count % 16 == 0 do throw .invalidIR
      return emit fun i => if b i ≥ 128 then 0 else a ((i/16)*16+b i%16)
    | .interleave_lo | .interleave_hi =>
      unless count % 2 == 0 do throw .invalidIR
      let start := if op == .interleave_lo then 0 else count/2
      return emit fun i => if i%2 = 0 then a (start+i/2) else b (start+i/2)
    | .mul_u32_to_u64 =>
      unless w == 32 && count % 2 == 0 do throw .invalidIR
      return .bits (w*count) (packLanes 64 ((List.range (count/2)).map fun i => a (2*i) * b (2*i)))
    | _ =>
      let scalar := [SimdSubOp.shl_scalar, .shr_u_scalar, .sar_s_scalar].contains op
      let vs ← ids.mapM fun i => laneOp op w (a i) (if scalar then y else b i)
      return .bits (w*count) (packLanes w vs)
  | [.bits _ mask, .bits _ yes, .bits _ no] =>
    match op with
    | .select_bitmask => return emit fun i => lane w (if mask.testBit i then yes else no) i
    | .select =>
      return emit fun i =>
        let m := lane w mask i
        (m &&& lane w yes i) ||| ((m ^^^ lowMask w) &&& lane w no i)
    | _ => throw .invalidIR
  | _ => throw .badType

theorem pack_cons (w x : Nat) (xs : List Nat) :
    packLanes w (x :: xs) = x % 2^w + 2^w * packLanes w xs := rfl

theorem pack_low (w x : Nat) (xs : List Nat) :
    lane w (packLanes w (x::xs)) 0 = x % 2^w := by
  rw [pack_cons]
  simp [lane, Nat.add_mul_mod_self_left]

end Flurry.Neo.Flow
