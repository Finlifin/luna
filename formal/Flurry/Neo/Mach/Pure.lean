import Flurry.Neo.Mach.Vector

namespace Flurry.Neo.Mach

set_option maxRecDepth 8192
set_option maxHeartbeats 4000000

/-- Inputs are in the selector's operand order, excluding definitions, fixed
    clobbers and symbolic targets. The imm64 pool has already been looked up.
    Successful arithmetic yields a zero-based unsigned bit pattern. -/
def evalPure (op : Opcode) (xs : List Nat) : Option Nat :=
  match op, xs with
  | .x86 .mov_rr64, [a] | .x86 .mov_ri64, [a]
  | .arm .mov_rr64, [a] | .arm .mov_imm64, [a] => some (a % 2^64)
  | .x86 .mov_ri32, [a] | .x86 .mov_rr32, [a] | .arm .mov_rr32, [a] => some (a % 2^32)
  | .x86 .movsxd_rr, [a] | .arm .sxtw_r64, [a] => some (sx32 a)
  | .arm .copy_to_fixed, [a] | .arm .copy_from_fixed, [a] => some a
  | .arm .fmov_gpr_to_s, [a] | .arm .fmov_s_to_gpr, [a] => some (a % 2^32)
  | .arm .fmov_gpr_to_d, [a] | .arm .fmov_d_to_gpr, [a] => some (a % 2^64)
  | .arm .fmov_vv128, [a] => some (a % 2^128)
  | .x86 .movzx_r64_r8, [a] => some (a % 2^8)
  | .x86 .movzx_r64_r16, [a] => some (a % 2^16)
  | .x86 .lea_disp, [a,d] | .x86 .add_ri32, [a,d] => some ((a + sx32 d) % 2^64)
  | .x86 .lea_disp32, [a,d] | .x86 .add_ri32_w32, [a,d] => some ((a+d) % 2^32)
  | .x86 .lea_sib, [a,b,k,d] => some ((a + b*k + sx32 d) % 2^64)
  | .x86 .lea_sib32, [a,b,k,d] => some ((a + b*k + d) % 2^32)
  | .x86 .add_rr64, [a,b] | .arm .add_rr64, [a,b] => some ((a+b) % 2^64)
  | .x86 .sub_rr64, [a,b] | .arm .sub_rr64, [a,b] =>
    some ((a + 2^64 - b % 2^64) % 2^64)
  | .arm .add_ri12, [a,b] => some ((a + sx32 b) % 2^64)
  | .arm .sub_ri12, [a,b] | .x86 .sub_ri32, [a,b] => some ((a + 2^64 - sx32 b) % 2^64)
  | .x86 .imul_rr64, [a,b] | .arm .mul_rr64, [a,b] => some ((a*b) % 2^64)
  | .x86 .imul_rri32, [a,b] => some ((a*sx32 b) % 2^64)
  | .arm .madd_rrr64, [a,b,c] => some ((a*b+c) % 2^64)
  | .arm .msub_rrr64, [a,b,c] => some ((c + 2^64 - (a*b) % 2^64) % 2^64)
  | .x86 .and_rr64, [a,b] | .arm .and_rr64, [a,b] => some ((a &&& b) % 2^64)
  | .x86 .or_rr64, [a,b] | .arm .orr_rr64, [a,b] => some ((a ||| b) % 2^64)
  | .x86 .xor_rr64, [a,b] | .arm .eor_rr64, [a,b] => some ((a ^^^ b) % 2^64)
  | .x86 .and_ri32, [a,b] => some (a &&& sx32 b)
  | .x86 .or_ri32, [a,b] => some ((a ||| sx32 b) % 2^64)
  | .x86 .xor_ri32, [a,b] => some ((a ^^^ sx32 b) % 2^64)
  | .x86 .add_rr32, [a,b] => some ((a+b) % 2^32)
  | .x86 .sub_rr32, [a,b] | .x86 .sub_ri32_w32, [a,b] => some ((a + 2^32 - b % 2^32) % 2^32)
  | .x86 .imul_rr32, [a,b] | .x86 .imul_rri32_w32, [a,b] => some ((a*b) % 2^32)
  | .x86 .and_rr32, [a,b] | .x86 .and_ri32_w32, [a,b] => some ((a &&& b) % 2^32)
  | .x86 .or_rr32, [a,b] | .x86 .or_ri32_w32, [a,b] => some ((a ||| b) % 2^32)
  | .x86 .xor_rr32, [a,b] | .x86 .xor_ri32_w32, [a,b] => some ((a ^^^ b) % 2^32)
  | .x86 .shl_ri8_w32, [a,b] => some ((a <<< (b % 32)) % 2^32)
  | .x86 .shr_ri8_w32, [a,b] => some ((a % 2^32) >>> (b % 32))
  | .x86 .mulhi_u64, [a,b] | .arm .umulh_rr64, [a,b] => some (highMul 64 a b false)
  | .x86 .mulhi_s64, [a,b] | .arm .smulh_rr64, [a,b] => some (highMul 64 a b true)
  | .arm .umulh_rr32, [a,b] => some (highMul 32 a b false)
  | .arm .smulh_rr32, [a,b] => some (highMul 32 a b true)
  | .x86 .neg_r64, [a] | .arm .neg_r64, [a] => some ((2^64 - a % 2^64) % 2^64)
  | .x86 .not_r64, [a] | .arm .mvn_r64, [a] => some (invBits 64 a)
  | .x86 .andn_rrr64, [a,b] | .arm .bic_rr64, [a,b] => some (invBits 64 a &&& b)
  | .x86 .blsr_rr64, [a] | .arm .blsr_r64, [a] => some ((a &&& (a-1)) % 2^64)
  | .x86 .blsi_rr64, [a] => some ((a &&& (2^64 - a % 2^64)) % 2^64)
  | .x86 .shl_ri8, [a,b] | .x86 .shlx_rrr64, [a,b] | .x86 .shl_cl64, [a,b]
  | .arm .lsl_rr64, [a,b] | .arm .lsl_ri, [a,b] => some ((a <<< (b % 64)) % 2^64)
  | .x86 .shr_ri8, [a,b] | .x86 .shrx_rrr64, [a,b] | .x86 .shr_cl64, [a,b]
  | .arm .lsr_rr64, [a,b] | .arm .lsr_ri, [a,b] => some ((a % 2^64) >>> (b % 64))
  | .x86 .sar_ri8, [a,b] | .x86 .sarx_rrr64, [a,b] | .x86 .sar_cl64, [a,b]
  | .arm .asr_rr64, [a,b] | .arm .asr_ri, [a,b] => some (arithmeticShift 64 a b)
  | .x86 .rol_ri8, [a,b] | .x86 .rol_cl64, [a,b] | .arm .rol_rr64, [a,b] =>
    some (ror 64 a (64 - b % 64))
  | .x86 .ror_ri8, [a,b] | .x86 .ror_cl64, [a,b] | .arm .ror_rr64, [a,b]
  | .arm .ror_ri, [a,b] => some (ror 64 a b)
  | .x86 .bswap_r32, [a] => some (reverseChunks a 8 4)
  | .x86 .bswap_r64, [a] | .arm .rev_r64, [a] => some (reverseChunks a 8 8)
  | .arm .rbit_r64, [a] => some (reverseChunks a 1 64)
  | .x86 .pext_rrr64, [a,m] => some (scatterBits false a m)
  | .x86 .pdep_rrr64, [a,m] => some (scatterBits true a m)
  | .x86 .bextr_rrr64, [a,m] | .x86 .bit_bextr_fallback, [a,m]
  | .arm .bit_bextr_rr64, [a,m] => some (bextr a m)
  | .x86 .lzcnt_rr32, [a] => some (clz 32 a)
  | .x86 .tzcnt_rr32, [a] => some (ctz 32 a)
  | .x86 .popcnt_rr32, [a] => some (popCount 32 a)
  | .x86 .lzcnt_rr64, [a] | .arm .clz_r64, [a] => some (clz 64 a)
  | .x86 .tzcnt_rr64, [a] | .arm .ctz_r64, [a] => some (ctz 64 a)
  | .x86 .popcnt_rr64, [a] | .arm .popcnt_r64, [a] => some (popCount 64 a)
  | .arm .ptr_elem, [a,b,k] => some ((a + b*k) % 2^64)
  | .arm .add_r_shift, [a,b,kind,k] | .arm .sub_r_shift, [a,b,kind,k] => do
    let x ← match kind with
      | 0 => some ((b <<< (k%64)) % 2^64)
      | 1 => some ((b % 2^64) >>> (k%64))
      | 2 => some (arithmeticShift 64 b k)
      | _ => none
    if op == .arm .add_r_shift then some ((a+x) % 2^64) else some ((a+2^64-x) % 2^64)
  | .arm .ubfx_ri, [a,k,w] =>
    if 0 < w ∧ k+w ≤ 64 then some ((a >>> k) % 2^w) else none
  | .arm .bit_concat, [a,b,w] =>
    let k := min 63 w
    some (((a <<< k) + b % 2^k) % 2^64)
  | .arm .bit_update, [a,b,k,w] => some (replaceField a b k w)
  | .arm .bit_window_dyn, [a,lo,hi] =>
    let len := (hi + 2^64 - lo % 2^64) % 2^64
    some (((a % 2^64) >>> (lo % 64)) % 2^(min len 64))
  | _, _ =>
    match exceptionalALU op xs with
    | some (.ok v) => some (registerResult op xs v)
    | some (.error _) => none
    | none => evalVector op xs

def runPure (f : Func) (i : Inst) (r : RegFile) : Option RegFile := do
  let [d] := i.defs | none
  let xs ← i.inputs.mapM (readInput f r)
  let v ← evalPure i.op xs
  return writeReg r d v

theorem runPure_effect {f : Func} {i : Inst} {r r' : RegFile}
    (ok : runPure f i r = some r') :
    ∃ d xs v, i.defs = [d] ∧ i.inputs.mapM (readInput f r) = some xs ∧
      evalPure i.op xs = some v ∧ r' = writeReg r d v := by
  cases h : i.defs with
  | nil => simp [runPure, h] at ok
  | cons d ds =>
    cases ds with
    | cons a as' => simp [runPure, h] at ok
    | nil =>
      cases hx : i.inputs.mapM (readInput f r) with
      | none => simp [runPure, h, hx] at ok
      | some xs =>
        cases hv : evalPure i.op xs with
        | none => simp [runPure, h, hx, hv] at ok
        | some v =>
          have hw : writeReg r d v = r' := by simpa [runPure, h, hx, hv] using ok
          exact ⟨d, xs, v, rfl, rfl, hv, hw.symm⟩

theorem runPure_frame {f : Func} {i : Inst} {r r' : RegFile} {k : Nat}
    (ok : runPure f i r = some r') (fresh : k ∉ i.defs) : r' k = r k := by
  obtain ⟨d, _, v, hs, _, _, rfl⟩ := runPure_effect ok
  simp [hs] at fresh
  exact writeReg_other fresh

end Flurry.Neo.Mach
