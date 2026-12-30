import Std

/-!
The leaf emitter in target_aarch64 uses 4-byte little-endian words. Field
values stay mathematical integers until serialization. The opposite direction
takes raw bytes, no opcode side table and no Mach instruction as a hint.
-/

namespace Flurry.Neo.ARM

set_option maxRecDepth 4096

def le32 (w : Nat) : List Nat :=
  [w % 256, w / 256 % 256, w / 65536 % 256, w / 16777216 % 256]

def readWord : List Nat → Option Nat
  | a :: b :: c :: d :: _ =>
    if a < 256 ∧ b < 256 ∧ c < 256 ∧ d < 256 then
      some (a + b * 256 + c * 65536 + d * 16777216)
    else none
  | _ => none

theorem read_le32 (w : Nat) (rest : List Nat) (hw : w < 4294967296) :
    readWord (le32 w ++ rest) = some w := by
  simp only [le32, List.cons_append, List.nil_append, readWord]
  rw [ite_eq_left (by omega)]
  congr 1
  omega

inductive Width where
  | w32 | w64
  deriving Repr, DecidableEq

def Width.bits : Width → Nat
  | .w32 => 32
  | .w64 => 64

def Width.sf : Width → Nat
  | .w32 => 0
  | .w64 => 0x80000000

inductive RegOp where
  | add | sub | adds | subs | andReg | orr | eor | ands | bic | orn
  | sdiv | udiv | lslv | lsrv | asrv | rorv
  deriving Repr, DecidableEq

inductive WideOp where
  | movn | movz | movk
  deriving Repr, DecidableEq

inductive SelectOp where
  | csel | csinc | csinv | csneg
  deriving Repr, DecidableEq

inductive Jump where
  | br | blr | ret
  deriving Repr, DecidableEq

/-- Byte displacements are relative to the address of the branch, including
for BL. Load/store displacements are in bytes, regardless of address mode. -/
inductive Inst where
  | reg (op : RegOp) (w : Width) (d n m : Nat)
  | immediate (sub flags : Bool) (w : Width) (d n imm12 : Nat) (shift12 : Bool)
  | wide (op : WideOp) (w : Width) (d part imm16 : Nat)
  | mulAcc (sub : Bool) (d n m a : Nat)
  | highMul (isSigned : Bool) (d n m : Nat)
  | mulLong (isSigned : Bool) (d n m : Nat)
  | cmpExt (isSigned : Bool) (sizeLog n m : Nat)
  | cmpAsr (n m shift : Nat)
  | select (op : SelectOp) (d n m cc : Nat)
  | bitfield (isSigned : Bool) (d n r s : Nat)
  | access (load : Bool) (sizeLog rt rn : Nat) (disp : Int) (scaled : Bool)
  | acquireExclusive (acq : Bool) (size rt rn : Nat)
  | storeExclusive (rel : Bool) (size status rt rn : Nat)
  | lse (swap acq rel : Bool) (size rs rt rn : Nat)
  | cas (acq rel : Bool) (size rs rt rn : Nat)
  | narrow (d n bits : Nat)
  | ordered (load : Bool) (sizeLog rt rn : Nat)
  | b (link : Bool) (delta : Int)
  | bcond (cc : Nat) (delta : Int)
  | cb (nz : Bool) (w : Width) (rt : Nat) (delta : Int)
  | tb (nz : Bool) (bit rt : Nat) (delta : Int)
  | adr (page : Bool) (rd : Nat) (imm : Int)
  | jump (op : Jump) (rn : Nat)
  | brk (imm16 : Nat)
  | dmb (domain : Nat)
  | yieldHint
  | nop
  deriving Repr, DecidableEq

def RegOp.base : RegOp → Nat
  | .add => 0x0b000000
  | .sub => 0x4b000000
  | .adds => 0x2b000000
  | .subs => 0x6b000000
  | .andReg => 0x0a000000
  | .orr => 0x2a000000
  | .eor => 0x4a000000
  | .ands => 0x6a000000
  | .bic => 0x0a200000
  | .orn => 0x2a200000
  | .sdiv => 0x1ac00c00
  | .udiv => 0x1ac00800
  | .lslv => 0x1ac02000
  | .lsrv => 0x1ac02400
  | .asrv => 0x1ac02800
  | .rorv => 0x1ac02c00

def WideOp.base : WideOp → Nat
  | .movn => 0x12800000
  | .movz => 0x52800000
  | .movk => 0x72800000

def SelectOp.base : SelectOp → Nat
  | .csel => 0x9a800000
  | .csinc => 0x9a800400
  | .csinv => 0xda800000
  | .csneg => 0xda800400

def Jump.base : Jump → Nat
  | .br => 0xd61f0000
  | .blr => 0xd63f0000
  | .ret => 0xd65f0000

def signedField (modulus : Nat) (v : Int) : Nat := (v % (modulus : Int)).toNat

def signExtend (modulus v : Nat) : Int :=
  if v < modulus / 2 then (v : Int) else (v : Int) - (modulus : Int)

def flag (b : Bool) (mask : Nat) : Nat := if b then mask else 0

/-- ADD/SUB shifted-register in its zero-shift form, logical register and
two-source arithmetic use the same noncontiguous register fields. -/
def three (base d n m : Nat) := base + 65536 * m + 32 * n + d

def word : Inst → Nat
  | .reg op w d n m => three (w.sf + op.base) d n m
  | .immediate sub flags w d n imm sh =>
    w.sf + flag sub 0x40000000 + flag flags 0x20000000 + 0x11000000 +
      flag sh 0x400000 + imm * 1024 + n * 32 + d
  | .wide op w d part imm => w.sf + op.base + part * 2097152 + imm * 32 + d
  | .mulAcc sub d n m a => three (0x9b000000 + flag sub 0x8000 + a * 1024) d n m
  | .highMul sg d n m => three (if sg then 0x9b407c00 else 0x9bc07c00) d n m
  | .mulLong sg d n m => three (if sg then 0x9b207c00 else 0x9ba07c00) d n m
  | .cmpExt sg size n m =>
    three (0xeb200000 + flag sg 0x8000 + size * 8192) 31 n m
  | .cmpAsr n m shift => three (0xeb800000 + shift * 1024) 31 n m
  | .select op d n m cc => three (op.base + 4096 * cc) d n m
  | .bitfield sg d n r s =>
    (if sg then 0x93400000 else 0xd3400000) + 65536 * r + s * 1024 + n * 32 + d
  | .access load size rt rn off scaled =>
    size * 0x40000000 + flag load 0x400000 + rn * 32 + rt +
      (if scaled then 0x39000000 + (off.toNat / 2 ^ size) * 1024
       else 0x38000000 + signedField 512 off * 4096)
  | .acquireExclusive acq size rt rn =>
    0x085f7c00 + size * 0x40000000 + flag acq 0x8000 + rn * 32 + rt
  | .storeExclusive rel size status rt rn =>
    0x08007c00 + size * 0x40000000 + flag rel 0x8000 + status * 65536 + rn * 32 + rt
  | .lse swap acq rel size rs rt rn =>
    0x38200000 + size * 0x40000000 + flag acq 0x800000 + flag rel 0x400000 +
      rs * 65536 + flag swap 0x8000 + rn * 32 + rt
  | .cas acq rel size rs rt rn =>
    0x08a07c00 + size * 0x40000000 + flag acq 0x400000 +
      rs * 65536 + flag rel 0x8000 + rn * 32 + rt
  | .narrow d n bits => 0x53000000 + (bits - 1) * 1024 + n * 32 + d
  | .ordered load size rt rn =>
    size * 0x40000000 + flag load 0x400000 + 0x089ffc00 + rn * 32 + rt
  | .b link delta => 0x14000000 + flag link 0x80000000 + signedField 67108864 (delta / 4)
  | .bcond cc delta => 0x54000000 + 32 * signedField 524288 (delta / 4) + cc
  | .cb nz w rt delta =>
    w.sf + 0x34000000 + flag nz 0x1000000 + 32 * signedField 524288 (delta / 4) + rt
  | .tb nz bit rt delta =>
    bit / 32 * 0x80000000 + 0x36000000 + flag nz 0x1000000 +
      bit % 32 * 524288 + 32 * signedField 16384 (delta / 4) + rt
  | .adr page rd imm =>
    let field := signedField 2097152 imm
    flag page 0x80000000 + field % 4 * 0x20000000 + 0x10000000 + field / 4 * 32 + rd
  | .jump op rn => op.base + rn * 32
  | .brk imm => 0xd4200000 + imm * 32
  | .dmb domain => 0xd50330bf + domain * 256
  | .yieldHint => 0xd503203f
  | .nop => 0xd503201f

def regOp? : Nat → Option RegOp
  | 0x0b000000 => some .add
  | 0x4b000000 => some .sub
  | 0x2b000000 => some .adds
  | 0x6b000000 => some .subs
  | 0x0a000000 => some .andReg
  | 0x2a000000 => some .orr
  | 0x4a000000 => some .eor
  | 0x6a000000 => some .ands
  | 0x0a200000 => some .bic
  | 0x2a200000 => some .orn
  | 0x1ac00c00 => some .sdiv
  | 0x1ac00800 => some .udiv
  | 0x1ac02000 => some .lslv
  | 0x1ac02400 => some .lsrv
  | 0x1ac02800 => some .asrv
  | 0x1ac02c00 => some .rorv
  | _ => none

def dataKey (v : Nat) : Nat :=
  v / 2097152 % 1024 * 2097152 + v / 1024 % 64 * 1024

def sfOf (v : Nat) : Width := if v < 0x80000000 then .w32 else .w64

def decodeOther (v : Nat) : Option Inst := do
  let w := sfOf v
  let d := v % 32
  let n := v / 32 % 32
  let m := v / 65536 % 32
  let imm12 := v / 1024 % 4096
  let imm16 := v / 32 % 65536
  let arg := v / 1024 % 32
  let i19 := v / 32 % 524288
  let top := v / 0x1000000
  let s := v / 0x40000000
  let load := v.testBit 22
  let use64 := v.testBit 31
  if v / 0x4000000 % 32 == 5 then
    return .b use64 (4 * signExtend 67108864 (v % 67108864))
  if top == 0x54 && d < 16 then return .bcond d (4 * signExtend 524288 i19)
  if top % 128 / 2 == 26 then return .cb (v.testBit 24) w d (4 * signExtend 524288 i19)
  if top % 128 / 2 == 27 then
    return .tb (v.testBit 24) (v / 524288 % 32 + flag use64 32) d
      (4 * signExtend 16384 (v / 32 % 16384))
  if top % 32 == 16 then
    return .adr use64 d (signExtend 2097152 (i19 * 4 + v / 0x20000000 % 4))
  if v / 0x800000 % 64 == 0x22 then
    return .immediate (v.testBit 30) (v.testBit 29) w d n imm12 load
  if v / 0x800000 % 64 == 0x25 then
    let op ← match v / 0x20000000 % 4 with
      | 0 => some WideOp.movn
      | 2 => some WideOp.movz
      | 3 => some WideOp.movk
      | _ => none
    let part := v / 2097152 % 4
    guard (use64 || part < 2)
    return .wide op w d part imm16
  if v / 0x200000 == 0x4d8 then return .mulAcc (v.testBit 15) d n m arg
  if v &&& 0xffe0fc00 == 0x9b407c00 then return .highMul true d n m
  if v &&& 0xffe0fc00 == 0x9bc07c00 then return .highMul false d n m
  if v &&& 0xffe0fc00 == 0x9b207c00 then return .mulLong true d n m
  if v &&& 0xffe0fc00 == 0x9ba07c00 then return .mulLong false d n m
  if v &&& 0xffe01c1f == 0xeb20001f then return .cmpExt (v.testBit 15) (v / 8192 % 4) n m
  if v &&& 0xffe0001f == 0xeb80001f then return .cmpAsr n m (v / 1024 % 64)
  if v &&& 0xbfe00800 == 0x9a800000 then
    let op := if v.testBit 30 then
                if v.testBit 10 then SelectOp.csneg else .csinv
              else if v.testBit 10 then .csinc else .csel
    return .select op d n m (v / 4096 % 16)
  if v &&& 0xbfc00000 == 0x93400000 then
    return .bitfield (!(v.testBit 30)) d n (v / 65536 % 64) (v / 1024 % 64)
  if v &&& 0x3f800000 == 0x39000000 then
    return .access load s d n (Int.ofNat (imm12 * 2 ^ s)) true
  if v &&& 0x3fa00c00 == 0x38000000 then
    return .access load s d n (signExtend 512 (v / 4096 % 512)) false
  if v &&& 0x3fff7c00 == 0x085f7c00 then return .acquireExclusive (v.testBit 15) s d n
  if v &&& 0x3fe07c00 == 0x08007c00 then return .storeExclusive (v.testBit 15) s m d n
  if v &&& 0x3f207c00 == 0x38200000 then
    return .lse (v.testBit 15) (v.testBit 23) load s m d n
  if v &&& 0x3fa07c00 == 0x08a07c00 then return .cas load (v.testBit 15) s m d n
  if v &&& 0xffff8000 == 0x53000000 then return .narrow d n (arg + 1)
  if v &&& 0x3fbffc00 == 0x089ffc00 then return .ordered load s d n
  if v &&& 0xfffffc1f == 0xd61f0000 then return .jump .br n
  if v &&& 0xfffffc1f == 0xd63f0000 then return .jump .blr n
  if v &&& 0xfffffc1f == 0xd65f0000 then return .jump .ret n
  if v &&& 0xffe0001f == 0xd4200000 then return .brk imm16
  if v &&& 0xfffff0ff == 0xd50330bf then return .dmb (v / 256 % 16)
  if v == 0xd503201f then return .nop
  if v == 0xd503203f then return .yieldHint
  none

def decode (v : Nat) : Option Inst :=
  if v < 4294967296 then
    match regOp? (dataKey v) with
    | some op => some (.reg op (sfOf v) (v % 32) (v / 32 % 32) (v / 65536 % 32))
    | none => decodeOther v
  else none

def fetch (bytes : List Nat) (pc : Nat) : Option Inst :=
  if pc % 4 = 0 then (readWord (bytes.drop pc)).bind decode else none

/-- Translation validation rejects truncating encodings and malformed fields. -/
def encode (i : Inst) : Option (List Nat) :=
  if word i < 4294967296 ∧ decode (word i) = some i then some (le32 (word i)) else none

theorem encoded_bytes {i : Inst} {bs : List Nat} (h : encode i = some bs) :
    bs = le32 (word i) ∧ word i < 4294967296 ∧ decode (word i) = some i := by
  unfold encode at h
  split at h
  · exact ⟨(Option.some.inj h).symm, by assumption⟩
  · contradiction

theorem fetch_encoded {i : Inst} {bs : List Nat} (rest : List Nat)
    (h : encode i = some bs) :
    fetch (bs ++ rest) 0 = some i := by
  obtain ⟨rfl, hw, hd⟩ := encoded_bytes h
  simp [fetch, read_le32 _ rest hw, hd]

def assemble : List Inst → Option (List Nat)
  | [] => some []
  | i :: is => do
    let bs ← encode i
    let tail ← assemble is
    return bs ++ tail

theorem assemble_cons {i : Inst} {is : List Inst} {bytes : List Nat}
    (h : assemble (i :: is) = some bytes) :
    ∃ head tail, encode i = some head ∧ assemble is = some tail ∧ bytes = head ++ tail := by
  cases hi : encode i with
  | none => simp [assemble, hi] at h
  | some head =>
    cases ht : assemble is with
    | none => simp [assemble, hi, ht] at h
    | some tail =>
      refine ⟨head, tail, rfl, rfl, ?_⟩
      simpa [assemble, hi, ht, eq_comm] using h

theorem assemble_length {is : List Inst} {bytes : List Nat}
    (h : assemble is = some bytes) : bytes.length = 4 * is.length := by
  induction is generalizing bytes with
  | nil => simp [assemble] at h; subst bytes; rfl
  | cons i is ih =>
    obtain ⟨head, tail, hi, ht, rfl⟩ := assemble_cons h
    obtain ⟨rfl, _⟩ := encoded_bytes hi
    simp only [List.length_append, ih ht, List.length_cons]
    have len : (le32 (word i)).length = 4 := rfl
    omega

theorem fetch_index {is : List Inst} {bytes : List Nat} (h : assemble is = some bytes)
    (k : Nat) : fetch bytes (4 * k) = is[k]? := by
  induction is generalizing bytes k with
  | nil => simp [assemble] at h; subst bytes; simp [fetch, readWord]
  | cons i is ih =>
    obtain ⟨head, tail, hi, ht, rfl⟩ := assemble_cons h
    cases k with
    | zero => exact fetch_encoded tail hi
    | succ k =>
      obtain ⟨rfl, _⟩ := encoded_bytes hi
      rw [show 4 * (k + 1) = 4 * k + 4 by omega]
      simpa [fetch, le32] using ih ht k

end Flurry.Neo.ARM
