import Flurry.Neo.Mach.Arithmetic

namespace Flurry.Neo.Mach
namespace Packed

def lane (w x i : Nat) : Nat := (x >>> (w*i)) % 2^w

/-- Lane zero is the least significant lane on both Neo host targets. -/
def pack (w : Nat) (f : Nat → Nat) : Nat → Nat
  | 0 => 0
  | n+1 => f 0 % 2^w + 2^w * pack w (fun i => f (i+1)) n

theorem pack_first (w : Nat) (f : Nat → Nat) (n : Nat) :
    lane w (pack w f (n+1)) 0 = f 0 % 2^w := by
  simp [lane, pack, Nat.add_mul_mod_self_left]

theorem pack_congr {w n : Nat} {f g : Nat → Nat} (h : ∀ i, i < n → f i = g i) :
    pack w f n = pack w g n := by
  induction n generalizing f g with
  | zero => rfl
  | succ n ih =>
    rw [pack, pack, h 0 (Nat.zero_lt_succ n)]
    rw [ih (f := fun i => f (i+1)) (g := fun i => g (i+1)) (fun i hi => h (i+1) (by omega))]

def splat (n w x : Nat) : Nat := pack w (fun _ => x) (n/w)

def msbMask (n w x : Nat) : Nat :=
  pack 1 (fun i => (lane w x i) >>> (w-1)) (n/w)

def expandMask (n w x : Nat) : Nat :=
  pack w (fun i => if x.testBit i then 2^w-1 else 0) (n/w)

def blendMask (n w x y mask : Nat) : Nat :=
  pack w (fun i => lane w (if mask.testBit i then y else x) i) (n/w)

def shuffleBytes (n x y : Nat) (intel : Bool) : Nat :=
  pack 8 (fun i =>
    let k := lane 8 y i
    if intel then
      if k.testBit 7 then 0 else lane 8 x ((i/16)*16 + k%16)
    else if k < 16 then lane 8 x k else 0) (n/8)

def interleave (n w x y : Nat) (hi : Bool) : Nat :=
  pack w (fun i =>
    let count := 128/w
    let k := i/count*count + (if hi then count/2 else 0) + (i%count)/2
    lane w (if i%2 == 0 then x else y) k) (n/w)

def perLane (n w x y : Nat) (op : Nat → Nat → Nat) : Nat :=
  pack w (fun i => op (lane w x i) (lane w y i)) (n/w)

def cmpMask (n w x y : Nat) (p : Nat → Nat → Bool) : Nat :=
  pack 1 (fun i => if p (lane w x i) (lane w y i) then 1 else 0) (n/w)

def add (n w x y : Nat) : Nat := perLane n w x y (· + ·)
def sub (n w x y : Nat) : Nat := perLane n w x y (fun a b => a + 2^w - b)
def equal (n w x y : Nat) : Nat := cmpMask n w x y (· == ·)
def greater (n w x y : Nat) : Nat := cmpMask n w x y (fun a b => decide (signed w a > signed w b))
def smin (n w x y : Nat) : Nat :=
  perLane n w x y (fun a b => if signed w a < signed w b then a else b)
def smax (n w x y : Nat) : Nat :=
  perLane n w x y (fun a b => if signed w a > signed w b then a else b)

def shift (n w x y : Nat) (left arithmetic perElem : Bool) : Nat :=
  pack w (fun i =>
    let a := lane w x i
    let k := if perElem then lane w y i else y % 2^64
    if left then
      if k ≥ w then 0 else a <<< k
    else if arithmetic then arithmeticShift w a (min (w-1) k)
    else if k ≥ w then 0 else a >>> k) (n/w)

def widthOK (w : Nat) : Bool := w == 8 || w == 16 || w == 32 || w == 64

/-- Packet subop numbers are SimdSubOp.code in flow_ir/src/ops.fl. -/
def neonBin (a b code w : Nat) : Option Nat := do
  guard (widthOK w)
  match code with
  | 1 => some (expandMask 128 w (equal 128 w a b))
  | 2 => some (expandMask 128 w (greater 128 w a b))
  | 3 => some (expandMask 128 w (cmpMask 128 w a b (fun x y => decide (x < y))))
  | 4 => some ((a &&& b) % 2^128)
  | 5 => some ((a ||| b) % 2^128)
  | 6 => some ((a ^^^ b) % 2^128)
  | 7 => some (invBits 128 a &&& b)
  | 8 => some (add 128 w a b)
  | 9 => some (sub 128 w a b)
  | 10 => some (perLane 128 w a b min)
  | 11 => some (perLane 128 w a b max)
  | 12 => some (shuffleBytes 128 a b false)
  | 31 => some (perLane 128 w a b (· * ·))
  | 40 => some (smin 128 w a b)
  | 41 => some (smax 128 w a b)
  | 46 => some (interleave 128 w a b false)
  | 47 => some (interleave 128 w a b true)
  | _ => none

def neonUn (a code w k : Nat) : Option Nat := do
  guard (widthOK w)
  match code with
  | 14 => some (shift 128 8 a 4 false false false)
  | 17 => some (invBits 128 a)
  | 33 => some (shift 128 w a k true false false)
  | 34 => some (shift 128 w a k false false false)
  | 35 => some (shift 128 w a k false true false)
  | _ => none

def neonReduce (a code w : Nat) : Option Nat := do
  guard (widthOK w)
  let lanes := (List.range (128/w)).map (lane w a)
  match code with
  | 13 => some (msbMask 128 w a)
  | 28 => some (lanes.sum % 2^w)
  | 29 => some (lanes.foldl (· ^^^ ·) 0)
  | 42 => some (lanes.foldl (fun x y => if signed w x < signed w y then x else y) (lane w a 0))
  | 43 => some (lanes.foldl (fun x y => if signed w x > signed w y then x else y) (lane w a 0))
  | 44 => some (lanes.foldl min (2^w-1))
  | 45 => some (lanes.foldl max 0)
  | _ => none

end Packed

open Packed

set_option maxHeartbeats 4000000
set_option maxRecDepth 8192

def evalVector (op : Opcode) (xs : List Nat) : Option Nat :=
  match op, xs with
  | .arm .neon_splat, [a,w] => if widthOK w then some (splat 128 w a) else none
  | .arm .neon_extract, [a,w,k] => if widthOK w && k < 128/w then some (lane w a k) else none
  | .arm .neon_bin, [a,b,code,w] => neonBin a b code w
  | .arm .neon_un, [a,code,w] => neonUn a code w 0
  | .arm .neon_un, [a,code,w,k] => neonUn a code w k
  | .arm .neon_reduce, [a,code,w] => neonReduce a code w
  | .arm .neon_select, [m,a,b] => some (((m &&& a) ||| (invBits 128 m &&& b)) % 2^128)
  | .x86 .vpxor_zero_x, [] | .x86 .vpxor_zero_z, [] => some 0
  | .x86 .vpcmpeqd_ones_y, [] => some (2^256-1)
  | .x86 .vpternlogd_ones_z, [] => some (2^512-1)
  | .x86 .vpternlogd_not_zz, [a] => some (invBits 512 a)
  | .x86 .vmov_imm128_dup_yrr, [a,b] => some (splat 256 128 (a + b * 2^64))
  | .x86 .vmovq_yr, [a] | .x86 .vmovq_ry, [a]
  | .x86 .kmovq_rk, [a] | .x86 .kmovq_kr, [a] => some (a % 2^64)
  | .x86 .vmovd_ry, [a] => some (a % 2^32)
  | .x86 .knotq_kk, [a] => some (invBits 64 a)
  | .x86 .korq_kkk, [a,b] => some ((a ||| b) % 2^64)
  | .x86 .kandq_kkk, [a,b] => some ((a &&& b) % 2^64)
  | .x86 .kxorq_kkk, [a,b] => some ((a ^^^ b) % 2^64)
  | .x86 .kandnq_kkk, [a,b] => some (invBits 64 a &&& b)
  | .x86 .vpmovmskb_ry, [a] => some (msbMask 256 8 a)
  | .x86 .vpmovb2m_kz, [a] => some (msbMask 512 8 a)
  | .x86 .vpmovm2b_zk, [a] => some (expandMask 512 8 a)
  | .x86 .vpmovm2w_zk, [a] => some (expandMask 512 16 a)
  | .x86 .vextract_byte_ryi, [a,k] => if k < 32 then some (lane 8 a k) else none
  | .x86 .vextract_byte_rzi, [a,k] => if k < 64 then some (lane 8 a k) else none
  | .x86 .vpand_yyy, [a,b] => some ((a &&& b) % 2^256)
  | .x86 .vpor_yyy, [a,b] => some ((a ||| b) % 2^256)
  | .x86 .vpxor_yyy, [a,b] => some ((a ^^^ b) % 2^256)
  | .x86 .vpandn_yyy, [a,b] => some (invBits 256 a &&& b)
  | .x86 .vpandq_zzz, [a,b] => some ((a &&& b) % 2^512)
  | .x86 .vporq_zzz, [a,b] => some ((a ||| b) % 2^512)
  | .x86 .vpxorq_zzz, [a,b] => some ((a ^^^ b) % 2^512)
  | .x86 .vpandnq_zzz, [a,b] => some (invBits 512 a &&& b)
  | .x86 .vpshufb_yyy, [a,b] => some (shuffleBytes 256 a b true)
  | .x86 .vpshufb_zzz, [a,b] => some (shuffleBytes 512 a b true)
  | .x86 .vpblendvb_yyyy, [a,b,m] => some (blendMask 256 8 a b (msbMask 256 8 m))
  | .x86 .vpblendmb_zzzk, [a,b,m] => some (blendMask 512 8 a b m)
  | .x86 .vpblendmw_zzzk, [a,b,m] => some (blendMask 512 16 a b m)
  | .x86 .vpblendmd_zzzk, [a,b,m] => some (blendMask 512 32 a b m)
  | .x86 .vpblendmq_zzzk, [a,b,m] => some (blendMask 512 64 a b m)
  | .x86 .vpbroadcastb_yr, [a] => some (splat 256 8 a)
  | .x86 .vpbroadcastw_yr, [a] => some (splat 256 16 a)
  | .x86 .vpbroadcastd_yr, [a] => some (splat 256 32 a)
  | .x86 .vpbroadcastq_yr, [a] => some (splat 256 64 a)
  | .x86 .vpbroadcastb_zr, [a] => some (splat 512 8 a)
  | .x86 .vpbroadcastw_zr, [a] => some (splat 512 16 a)
  | .x86 .vpbroadcastd_zr, [a] => some (splat 512 32 a)
  | .x86 .vpbroadcastq_zr, [a] => some (splat 512 64 a)
  | .x86 .vpaddb_yyy, [a,b] => some (add 256 8 a b)
  | .x86 .vpaddw_yyy, [a,b] => some (add 256 16 a b)
  | .x86 .vpaddd_yyy, [a,b] => some (add 256 32 a b)
  | .x86 .vpaddq_yyy, [a,b] => some (add 256 64 a b)
  | .x86 .vpaddb_zzz, [a,b] => some (add 512 8 a b)
  | .x86 .vpaddw_zzz, [a,b] => some (add 512 16 a b)
  | .x86 .vpaddd_zzz, [a,b] => some (add 512 32 a b)
  | .x86 .vpaddq_zzz, [a,b] => some (add 512 64 a b)
  | .x86 .vpsubb_yyy, [a,b] => some (sub 256 8 a b)
  | .x86 .vpsubw_yyy, [a,b] => some (sub 256 16 a b)
  | .x86 .vpsubd_yyy, [a,b] => some (sub 256 32 a b)
  | .x86 .vpsubq_yyy, [a,b] => some (sub 256 64 a b)
  | .x86 .vpsubb_zzz, [a,b] => some (sub 512 8 a b)
  | .x86 .vpsubw_zzz, [a,b] => some (sub 512 16 a b)
  | .x86 .vpsubd_zzz, [a,b] => some (sub 512 32 a b)
  | .x86 .vpsubq_zzz, [a,b] => some (sub 512 64 a b)
  | .x86 .vpmulld_yyy, [a,b] => some (perLane 256 32 a b (· * ·))
  | .x86 .vpmulld_zzz, [a,b] => some (perLane 512 32 a b (· * ·))
  | .x86 .vpmuludq_yyy, [a,b] => some (perLane 256 64 a b (fun x y => x % 2^32 * (y % 2^32)))
  | .x86 .vpmuludq_zzz, [a,b] => some (perLane 512 64 a b (fun x y => x % 2^32 * (y % 2^32)))
  | .x86 .vpcmpeqb_yyy, [a,b] => some (expandMask 256 8 (equal 256 8 a b))
  | .x86 .vpcmpeqw_yyy, [a,b] => some (expandMask 256 16 (equal 256 16 a b))
  | .x86 .vpcmpeqd_yyy, [a,b] => some (expandMask 256 32 (equal 256 32 a b))
  | .x86 .vpcmpeqq_yyy, [a,b] => some (expandMask 256 64 (equal 256 64 a b))
  | .x86 .vpcmpgtb_yyy, [a,b] => some (expandMask 256 8 (greater 256 8 a b))
  | .x86 .vpcmpgtw_yyy, [a,b] => some (expandMask 256 16 (greater 256 16 a b))
  | .x86 .vpcmpgtd_yyy, [a,b] => some (expandMask 256 32 (greater 256 32 a b))
  | .x86 .vpcmpgtq_yyy, [a,b] => some (expandMask 256 64 (greater 256 64 a b))
  | .x86 .vpcmpeqb_kzz, [a,b] => some (equal 512 8 a b)
  | .x86 .vpcmpeqw_kzz, [a,b] => some (equal 512 16 a b)
  | .x86 .vpcmpeqd_kzz, [a,b] => some (equal 512 32 a b)
  | .x86 .vpcmpeqq_kzz, [a,b] => some (equal 512 64 a b)
  | .x86 .vpcmpgtb_kzz, [a,b] => some (greater 512 8 a b)
  | .x86 .vpcmpgtw_kzz, [a,b] => some (greater 512 16 a b)
  | .x86 .vpcmpgtd_kzz, [a,b] => some (greater 512 32 a b)
  | .x86 .vpcmpgtq_kzz, [a,b] => some (greater 512 64 a b)
  | .x86 .vpminub_yyy, [a,b] => some (perLane 256 8 a b min)
  | .x86 .vpminuw_yyy, [a,b] => some (perLane 256 16 a b min)
  | .x86 .vpminud_yyy, [a,b] => some (perLane 256 32 a b min)
  | .x86 .vpmaxub_yyy, [a,b] => some (perLane 256 8 a b max)
  | .x86 .vpmaxuw_yyy, [a,b] => some (perLane 256 16 a b max)
  | .x86 .vpmaxud_yyy, [a,b] => some (perLane 256 32 a b max)
  | .x86 .vpminub_zzz, [a,b] => some (perLane 512 8 a b min)
  | .x86 .vpminuw_zzz, [a,b] => some (perLane 512 16 a b min)
  | .x86 .vpminud_zzz, [a,b] => some (perLane 512 32 a b min)
  | .x86 .vpmaxub_zzz, [a,b] => some (perLane 512 8 a b max)
  | .x86 .vpmaxuw_zzz, [a,b] => some (perLane 512 16 a b max)
  | .x86 .vpmaxud_zzz, [a,b] => some (perLane 512 32 a b max)
  | .x86 .vpminsb_yyy, [a,b] => some (smin 256 8 a b)
  | .x86 .vpminsw_yyy, [a,b] => some (smin 256 16 a b)
  | .x86 .vpminsd_yyy, [a,b] => some (smin 256 32 a b)
  | .x86 .vpmaxsb_yyy, [a,b] => some (smax 256 8 a b)
  | .x86 .vpmaxsw_yyy, [a,b] => some (smax 256 16 a b)
  | .x86 .vpmaxsd_yyy, [a,b] => some (smax 256 32 a b)
  | .x86 .vpminsb_zzz, [a,b] => some (smin 512 8 a b)
  | .x86 .vpminsw_zzz, [a,b] => some (smin 512 16 a b)
  | .x86 .vpminsd_zzz, [a,b] => some (smin 512 32 a b)
  | .x86 .vpmaxsb_zzz, [a,b] => some (smax 512 8 a b)
  | .x86 .vpmaxsw_zzz, [a,b] => some (smax 512 16 a b)
  | .x86 .vpmaxsd_zzz, [a,b] => some (smax 512 32 a b)
  | .x86 .vpslld_yyi, [a,k] | .x86 .vpslld_yyx, [a,k] => some (shift 256 32 a k true false false)
  | .x86 .vpsrld_yyi, [a,k] | .x86 .vpsrld_yyx, [a,k] => some (shift 256 32 a k false false false)
  | .x86 .vpsrad_yyi, [a,k] | .x86 .vpsrad_yyx, [a,k] => some (shift 256 32 a k false true false)
  | .x86 .vpsllq_yyi, [a,k] | .x86 .vpsllq_yyx, [a,k] => some (shift 256 64 a k true false false)
  | .x86 .vpsrlq_yyi, [a,k] | .x86 .vpsrlq_yyx, [a,k] => some (shift 256 64 a k false false false)
  | .x86 .vpsllvd_yyy, [a,k] => some (shift 256 32 a k true false true)
  | .x86 .vpsrlvd_yyy, [a,k] => some (shift 256 32 a k false false true)
  | .x86 .vpsravd_yyy, [a,k] => some (shift 256 32 a k false true true)
  | .x86 .vpsllvq_yyy, [a,k] => some (shift 256 64 a k true false true)
  | .x86 .vpsrlvq_yyy, [a,k] => some (shift 256 64 a k false false true)
  | .x86 .vpslld_zzi, [a,k] => some (shift 512 32 a k true false false)
  | .x86 .vpsrld_zzi, [a,k] => some (shift 512 32 a k false false false)
  | .x86 .vpsrad_zzi, [a,k] => some (shift 512 32 a k false true false)
  | .x86 .vpsllq_zzi, [a,k] => some (shift 512 64 a k true false false)
  | .x86 .vpsrlq_zzi, [a,k] => some (shift 512 64 a k false false false)
  | .x86 .vpunpcklbw_yyy, [a,b] => some (interleave 256 8 a b false)
  | .x86 .vpunpckhbw_yyy, [a,b] => some (interleave 256 8 a b true)
  | .x86 .vpunpcklwd_yyy, [a,b] => some (interleave 256 16 a b false)
  | .x86 .vpunpckhwd_yyy, [a,b] => some (interleave 256 16 a b true)
  | .x86 .vpunpckldq_yyy, [a,b] => some (interleave 256 32 a b false)
  | .x86 .vpunpckhdq_yyy, [a,b] => some (interleave 256 32 a b true)
  | .x86 .vpunpcklqdq_yyy, [a,b] => some (interleave 256 64 a b false)
  | .x86 .vpunpckhqdq_yyy, [a,b] => some (interleave 256 64 a b true)
  | .x86 .vpshufd_yyi, [a,k] =>
    some (pack 32 (fun i => lane 32 a (i/4*4 + lane 2 k (i%4))) 8)
  | .x86 .vperm2i128_yyyi, [a,b,k] =>
    some (pack 128 (fun i =>
      let sel := lane 4 k i
      if sel.testBit 3 then 0 else lane 128 (if sel.testBit 1 then b else a) (sel%2)) 2)
  | .x86 .vshufi64x2_zzzi, [a,b,k] =>
    some (pack 128 (fun i => lane 128 (if i < 2 then a else b) (lane 2 k i)) 4)
  | _, _ => none

end Flurry.Neo.Mach
