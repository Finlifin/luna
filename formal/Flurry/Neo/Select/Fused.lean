import Flurry.Neo.Select.Proof
import Flurry.Neo.Select.Indexed

namespace Flurry.Neo.Select.Fused

/-- Three forms admitted by AArch64 try_match_mul_regs. For MSUB the
addend must be in the third input slot even though it is the *left* input
of subtraction. -/
inductive Shape where
  | mulAdd | addMul | subMul
  deriving Repr, DecidableEq

def Shape.opcode : Shape → Mach.Opcode
  | .mulAdd | .addMul => .arm .madd_rrr64
  | .subMul => .arm .msub_rrr64

def Shape.top (s : Shape) (product addend : Flow.Val) : Capture :=
  match s with
  | .mulAdd => ⟨.add, product, addend, false⟩
  | .addMul => ⟨.add, addend, product, false⟩
  | .subMul => ⟨.sub, addend, product, false⟩

def combine (s : Shape) (ab c : Nat) : Option Nat :=
  match s with
  | .mulAdd => Flow.evalInt .int_add .wrapping 64 false ab c
  | .addMul => Flow.evalInt .int_add .wrapping 64 false c ab
  | .subMul => Flow.evalInt .int_sub .wrapping 64 false c ab

def pair (s : Shape) (a b c : Nat) : Option Nat :=
  (Flow.evalInt .int_mul .wrapping 64 false a b).bind (fun ab => combine s ab c)

def fused (s : Shape) (id out a b c : Nat) : Mach.Inst :=
  { id, op := s.opcode, operands := [wr out, rd a, rd b, rd c] }

/-- External use-count and built register map have different roles. This
matcher consumes the use count, while the correctness theorem below requires
the three inputs actually to be available. -/
def matchMul (prod consumer : Flow.Node) (uses prodId out : Nat) : Option Mach.Inst := do
  guard (uses = 1)
  let m ← capture prod
  let t ← capture consumer
  guard (m.op = .mul ∧ m.elided = false ∧ t.elided = false)
  let ab := Flow.Val.out prodId
  let make := fun s v => fused s out (loc (.out out)) (loc m.x) (loc m.y) (loc v)
  match t.op with
  | .add =>
    if t.x = ab then some (make .mulAdd t.y)
    else if t.y = ab then some (make .addMul t.x)
    else none
  | .sub => if t.y = ab then some (make .subMul t.x) else none
  | _ => none

theorem match_yes (s : Shape) (a b c : Flow.Val) (prodId out : Nat)
    (fresh : c ≠ .out prodId) :
    matchMul (Capture.node ⟨.mul,a,b,false⟩) (s.top (.out prodId) c).node 1 prodId out =
      some (fused s out (loc (.out out)) (loc a) (loc b) (loc c)) := by
  unfold matchMul
  rw [Capture.roundtrip, Capture.roundtrip]
  cases s <;> simp [Shape.top, fresh] <;> rfl

theorem match_shared (prod consumer : Flow.Node) (uses prodId out : Nat) (h : uses ≠ 1) :
    matchMul prod consumer uses prodId out = none := by
  simp [matchMul, h, guard]

private theorem add_mod_left (a b : Nat) :
    (a % modulus + b) % modulus = (a + b) % modulus := by
  rw [Nat.add_mod a b, Nat.add_mod (a % modulus) b, Nat.mod_mod]

/-- The product need not fit. Both the discarded high multiplication word
and either carry at the accumulation step are accounted for. -/
theorem fused_value (s : Shape) (a b c : Nat) (ha : a < modulus)
    (hb : b < modulus) (hc : c < modulus) :
    Mach.evalPure s.opcode [a,b,c] = pair s a b c := by
  have product : Flow.evalInt .int_mul .wrapping 64 false a b =
      some ((a*b)%modulus) := by
    change some (((a % modulus) * (b % modulus)) % modulus) = _
    rw [Nat.mod_eq_of_lt ha, Nat.mod_eq_of_lt hb]
  unfold pair
  rw [product]
  cases s with
  | mulAdd =>
    change some ((a*b+c)%modulus) =
      some (((a*b)%modulus%modulus + c%modulus)%modulus)
    rw [Nat.mod_mod, Nat.mod_eq_of_lt hc, add_mod_left]
  | addMul =>
    change some ((a*b+c)%modulus) =
      some ((c%modulus + (a*b)%modulus%modulus)%modulus)
    rw [Nat.mod_mod, Nat.mod_eq_of_lt hc, Nat.add_comm c, add_mod_left]
  | subMul =>
    change some ((c + modulus - (a*b)%modulus)%modulus) =
      some ((c%modulus + modulus - (a*b)%modulus%modulus)%modulus)
    rw [Nat.mod_mod, Nat.mod_eq_of_lt hc]

theorem run_fused (s : Shape) (f : Mach.Func) (regs : Mach.RegFile) (id out l r k : Nat)
    {a b c : Nat} (hl : regs l = some a) (hr : regs r = some b) (hk : regs k = some c)
    (ha : a < modulus) (hb : b < modulus) (hc : c < modulus) :
    Mach.runPure f (fused s id out l r k) regs =
      (pair s a b c).map (Mach.writeReg regs out) := by
  have defs : (fused s id out l r k).defs = [out] := rfl
  have inputs : (fused s id out l r k).inputs.mapM (Mach.readInput f regs) =
      some [a,b,c] := by
    change [rd l, rd r, rd k].mapM (Mach.readInput f regs) = _
    have l' : Mach.readInput f regs (rd l) = some a := hl
    have r' : Mach.readInput f regs (rd r) = some b := hr
    have k' : Mach.readInput f regs (rd k) = some c := hk
    simp [l', r', k']
  have val : Mach.evalPure (fused s id out l r k).op [a,b,c] = pair s a b c :=
    fused_value s a b c ha hb hc
  cases result : pair s a b c <;> simp [Mach.runPure, defs, inputs, val, result]

/-- The equivalent fusion with a checked multiplication would lose its
trap even when the wrapping final value is an ordinary zero. -/
theorem multiplication_trap :
    Flow.evalInt .int_mul .checked_trap 64 false (2^63) 2 = none ∧
    Mach.evalPure (.arm .madd_rrr64) [2^63,2,0] = some 0 := ⟨rfl, rfl⟩

/-- x86 try_emit_lea_sib_op. An immediate displacement carries the low
32-bit pattern, including for negative displacements. -/
def lea (id dst base idx : Nat) (scale : Indexed.Size) (disp : Nat) : Mach.Inst :=
  { id, op := .x86 .lea_sib
    operands := [wr dst, rd base, rd idx, imm scale.bytes, imm disp] }

def composeLEA (base index : Nat) (first second : Indexed.Size) (disp : Nat) :
    Option Nat := do
  let tmp ← Mach.evalPure (.x86 .lea_sib) [index,index,first.bytes,0]
  Mach.evalPure (.x86 .lea_sib) [base,tmp,second.bytes,disp]

/-- The index is used twice in the first LEA, followed by an independent
SIB scale. This covers e.g. both 3-byte and 72-byte element strides. -/
theorem composeLEA_exact (base index : Nat) (first second : Indexed.Size) (disp : Nat) :
    composeLEA base index first second disp =
      some ((base + index * ((first.bytes + 1) * second.bytes) + Mach.sx32 disp) % modulus) := by
  change some ((base + ((index + index * first.bytes) % modulus) * second.bytes +
    Mach.sx32 disp) % modulus) = _
  rw [← Nat.mul_assoc index, Nat.mul_succ, Nat.add_comm (index * first.bytes) index]
  generalize index + index * first.bytes = x
  have mul : ((x % modulus) * second.bytes) % modulus =
      (x * second.bytes) % modulus := by
    rw [Nat.mul_mod x second.bytes, Nat.mul_mod (x % modulus) second.bytes,
      Nat.mod_mod]
  have offset : (base + (x % modulus) * second.bytes) % modulus =
      (base + x * second.bytes) % modulus := by
    rw [Nat.add_mod base ((x % modulus) * second.bytes), mul,
      ← Nat.add_mod base (x * second.bytes)]
  rw [← add_mod_left (base + (x % modulus) * second.bytes), offset, add_mod_left]

theorem lea_ptr_elem (p : Ptr) (idx : Nat) (scale : Indexed.Size) (disp : Nat)
    (positive : disp < 2^31) (fits : p.addr + idx * scale.bytes + disp < modulus) :
    Mach.evalPure (.x86 .lea_sib) [p.addr,idx,scale.bytes,disp] =
      some (p.advance (idx * scale.bytes + disp)).addr := by
  change some ((p.addr + idx * scale.bytes + Mach.sx32 disp) % modulus) = _
  rw [Mach.sx32_nonnegative positive, Nat.mod_eq_of_lt fits]
  simp only [Ptr.advance, Ptr.addr, Nat.add_assoc]

end Flurry.Neo.Select.Fused
