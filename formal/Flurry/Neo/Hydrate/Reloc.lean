import Flurry.Neo.Hydrate.Bytes

/-!
hydrate/src/{elf64_emit,macho64_emit,link_plan_reloc}.fl.
All relocation expressions use two's complement 64-bit arithmetic, including
the subtraction at a PC-relative use. The PC convention follows the input
relocation, not the output format. Mach-O accepts untagged ELF operands.
-/
namespace Flurry.Neo.Hydrate

structure Site where
  offset : Nat
  sym : Nat
  addend : Int
  place : Nat
  got : Nat := 0
  gotBase : Nat := 0
  stub : Nat := 0
  relax : Bool := true
  deriving Repr

def signed64 (x : Int) : Int :=
  (x + 9223372036854775808) % 18446744073709551616 - 9223372036854775808

def unsigned64 (x : Int) := (x % 18446744073709551616).toNat

def Site.absolute (s : Site) : Int := signed64 (s.sym + s.addend)

def Site.branch (s : Site) : Nat := if s.stub = 0 then s.sym else s.stub

def Site.delta (s : Site) (target : Nat) (bias : Nat := 0) : Int :=
  signed64 ((target : Int) + s.addend - (s.place : Int) - (bias : Int))

def Site.absEdit (s : Site) : Edit := ⟨s.offset, le (unsigned64 s.absolute) 8⟩

def fits32 (v : Int) : Bool := -2147483648 ≤ v && v ≤ 2147483647

def enc32 (v : Int) : Bytes := le (v % 4294967296).toNat 4

def signedEdit (off : Nat) (v : Int) : Except LinkError Edit :=
  if fits32 v then .ok ⟨off,enc32 v⟩ else .error .overflow

def Site.gotEdit (s : Site) (bias : Nat) : Except LinkError Edit :=
  if s.got = 0 then .error .missingGot else signedEdit s.offset (s.delta s.got bias)

def relaxX86 (s : Site) (bs : Bytes) (mach : Bool) : Option Edit := do
  if !s.relax || s.sym == 0 || s.offset < 2 then failure
  let op ← bs[s.offset-2]?
  let arg ← bs[s.offset-1]?
  let d := s.delta s.sym (if mach then 4 else 0)
  if op == 0x8b && fits32 d then return ⟨s.offset-2, [0x8d,arg] ++ enc32 d⟩
  if mach || op != 0xff || s.addend != -4 then failure
  if arg == 0x15 && fits32 d then return ⟨s.offset-2, [0x67,0xe8] ++ enc32 d⟩
  let shorter := signed64 (d+1)
  if arg == 0x25 && fits32 shorter then
    return ⟨s.offset-2, [0xe9] ++ enc32 shorter ++ [0x90]⟩
  none

def x86Edit (kind : Nat) (s : Site) (bs : Bytes) : Except LinkError Edit :=
  match kind with
  | 0 => .ok ⟨0,[]⟩
  | 1 | 0x8000 => .ok s.absEdit
  | 2 => signedEdit s.offset (s.delta s.sym)
  | 3 =>
    if s.got = 0 ∨ s.gotBase = 0 then .error .missingGot
    else signedEdit s.offset (signed64 ((s.got : Int) - (s.gotBase : Int) + s.addend))
  | 4 => signedEdit s.offset (s.delta s.branch)
  | 9 => s.gotEdit 0
  | 10 =>
    if unsigned64 s.absolute < 4294967296 then .ok ⟨s.offset, enc32 s.absolute⟩
    else .error .overflow
  | 11 | 23 => signedEdit s.offset s.absolute
  | 41 | 42 | 0x8003 =>
    let mach := kind == 0x8003
    match relaxX86 s bs mach with
    | some e => .ok e
    | none => s.gotEdit (if mach then 4 else 0)
  | 0x8001 => signedEdit s.offset (s.delta s.sym 4)
  | 0x8002 => signedEdit s.offset (s.delta s.branch 4)
  | 0x8004 => s.gotEdit 4
  | 0x8006 => signedEdit s.offset (s.delta s.sym 5)
  | 0x8007 => signedEdit s.offset (s.delta s.sym 6)
  | 0x8008 => signedEdit s.offset (s.delta s.sym 8)
  | k => .error (.unsupported k)

def patchAdr (insn : Nat) (imm : Int) : Except LinkError Nat :=
  if -1048576 ≤ imm ∧ imm ≤ 1048575 then
    let u := (imm % 2097152).toNat
    .ok ((insn &&& 0x9f00001f) ||| ((u % 4) <<< 29) ||| ((u / 4) <<< 5))
  else .error .overflow

def patchPage (insn target pc : Nat) : Except LinkError Nat :=
  let delta := signed64 ((target / 4096 : Nat) * (4096 : Int) -
                         (pc / 4096 : Nat) * (4096 : Int))
  patchAdr insn (delta / 4096)

def patchLo (insn target scale : Nat) : Except LinkError Nat :=
  let lo := target % 4096
  if scale ≠ 0 ∧ lo % scale = 0 then
    .ok ((insn &&& 0xffc003ff) ||| ((lo / scale) <<< 10))
  else .error .overflow

def machScale (insn : Nat) : Option Nat :=
  if insn &&& 0x1f800000 = 0x11000000 then some 1
  else if insn &&& 0x3b000000 = 0x39000000 then
    let size := insn >>> 30
    if size = 0 ∧ insn &&& 0x04800000 = 0x04800000 then some 16
    else some (2^size)
  else none

def patchBranch (insn : Nat) (d : Int) (modulus scale mask : Nat) :
    Except LinkError Nat :=
  let m : Int := modulus
  let q := d / 4
  if d % 4 = 0 ∧ -(m / 2) ≤ q ∧ q < m / 2 then
    .ok ((insn &&& mask) ||| ((q % m).toNat * scale))
  else .error .overflow

/-- Express the two disjoint fields arithmetically, so the decoder can
recover the jump target without an assumption on the opcode. -/
def patch26 (insn : Nat) (d : Int) : Except LinkError Nat :=
  if d % 4 = 0 ∧ -134217728 ≤ d ∧ d ≤ 134217724 then
    .ok (insn / 67108864 * 67108864 + (d / 4 % 67108864).toNat)
  else .error .overflow

def armWord (kind : Nat) (s : Site) (insn : Nat) : Except LinkError Nat :=
  let addr := unsigned64 s.absolute
  match kind with
  | 274 => patchAdr insn (s.delta s.sym)
  | 275 | 0x8003 => patchPage insn addr s.place
  | 277 | 278 => patchLo insn addr 1
  | 279 => patchBranch insn (s.delta s.sym) 16384 32 0xfff8001f
  | 280 => patchBranch insn (s.delta s.sym) 524288 32 0xff00001f
  | 282 | 283 | 0x8002 => patch26 insn (s.delta s.branch)
  | 284 => patchLo insn addr 2
  | 285 => patchLo insn addr 4
  | 286 => patchLo insn addr 8
  | 299 => patchLo insn addr 16
  | 311 | 0x8005 =>
    if s.got = 0 then .error .missingGot else patchPage insn s.got s.place
  | 312 | 0x8006 =>
    if s.got = 0 then .error .missingGot else patchLo insn s.got 8
  | 0x8004 =>
    match machScale insn with
    | none => .error (.unsupported kind)
    | some scale => patchLo insn addr scale
  | k => .error (.unsupported k)

def armEdit (kind : Nat) (s : Site) (bs : Bytes) : Except LinkError Edit :=
  match kind with
  | 0 => .ok ⟨0,[]⟩
  | 257 | 0x8000 => .ok s.absEdit
  | 261 => signedEdit s.offset (s.delta s.sym)
  | 0x8007 =>
    if s.got = 0 then .error .missingGot
    else signedEdit s.offset (signed64 ((s.got : Int) - (s.place : Int)))
  | _ => do
    if s.offset + 4 > bs.length then throw .overflow
    let insn := unLE ((bs.drop s.offset).take 4)
    let word ← armWord kind s insn
    return ⟨s.offset, le word 4⟩

def veneer (pc target : Nat) : Except LinkError Bytes := do
  let adrp ← patchPage 0x90000010 target pc
  let add ← patchLo 0x91000210 target 1
  return le adrp 4 ++ le add 4 ++ le 0xd61f0200 4 ++ le 0xd503201f 4

def applyRelocation (cfg : Config) (kind : Nat) (s : Site) (bs : Bytes) :
    Except LinkError Bytes := do
  if kind >= 0x8000 && cfg.format != .machO then throw (.unsupported kind)
  let e ← match cfg.arch with
    | .x86_64 => x86Edit kind s bs
    | .aarch64 => armEdit kind s bs
  e.apply bs

/-- ARM branch instruction decoder, PC at the instruction itself. -/
def decode26 (word : Nat) : Int :=
  let u : Int := word % 67108864
  if u < 33554432 then 4*u else 4*(u-67108864)

theorem patch26_sound {insn word : Nat} {d : Int} (h : patch26 insn d = .ok word) :
    word / 67108864 = insn / 67108864 ∧ decode26 word = d := by
  unfold patch26 at h
  split at h
  · rename_i fit
    cases h
    unfold decode26
    dsimp only
    split <;> omega
  · contradiction

theorem branch26_destination {s : Site} {insn word : Nat}
    (h : armWord 283 s insn = .ok word) :
    unsigned64 ((s.place : Int) + decode26 word) =
      unsigned64 ((s.branch : Int) + s.addend) := by
  have hd := (patch26_sound (insn := insn) (d := s.delta s.branch) h).2
  rw [hd]
  unfold Site.delta unsigned64 signed64
  omega

def decode32 (bs : Bytes) : Int :=
  let u : Int := unLE bs
  if u < 2147483648 then u else u-4294967296

theorem read_enc32 (v : Int) (h : fits32 v = true) :
    decode32 (enc32 v) = v := by
  have bound : (v % 4294967296).toNat < 256^4 := by
    change _ < 4294967296
    omega
  simp only [fits32, Bool.and_eq_true, decide_eq_true_eq] at h
  unfold decode32 enc32
  rw [read_le _ _ bound]
  dsimp only
  split <;> omega

theorem signedEdit_sound {off : Nat} {v : Int} {e : Edit}
    (h : signedEdit off v = .ok e) : e.offset = off ∧ decode32 e.data = v := by
  unfold signedEdit at h
  split at h
  · rename_i fit
    cases h
    exact ⟨rfl,read_enc32 v fit⟩
  · contradiction

/-- For ELF call relocations Neo records the x86 PC bias as addend -4.
Mach-O BRANCH encodes the same bias through P+4, with addend zero. -/
theorem same_call (s : Site) (a : s.addend = 0) (bs : Bytes) :
    x86Edit 4 {s with addend := -4} bs = x86Edit 0x8002 s bs := by
  change signedEdit s.offset (Site.delta {s with addend := -4} s.branch 0) =
    signedEdit s.offset (s.delta s.branch 4)
  congr 1
  unfold Site.delta
  simp only [a]
  congr 1
  omega

theorem pc32_destination (s : Site) (a : s.addend = -4) (bs : Bytes) {e : Edit}
    (h : x86Edit 2 s bs = .ok e) :
    unsigned64 ((s.place : Int) + 4 + decode32 e.data) = s.sym % 18446744073709551616 := by
  have hd := (signedEdit_sound (off := s.offset) (v := s.delta s.sym) h).2
  rw [hd]
  unfold Site.delta unsigned64 signed64
  rw [a]
  omega

theorem adr_page_recompose (addr pc : Nat) :
    (pc / 4096 : Nat) * (4096 : Int) +
      (((addr / 4096 : Nat) : Int) - ((pc / 4096 : Nat) : Int)) * 4096 +
      (addr % 4096 : Nat) = (addr : Int) := by
  omega

end Flurry.Neo.Hydrate
