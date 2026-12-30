import Flurry.Neo.X86.TPDE
import Flurry.Neo.X86.Listing

namespace Flurry.Neo.X86.Examples

def useReg (n : Nat) : Mach.Operand := { role := .fixed_use, aux := n, payload := n }
def defReg (n : Nat) : Mach.Operand := { role := .fixed_def, aux := n, payload := n }

def addLeaf : Mach.Func := {
  blocks := [{
    insts := [
      { id := 0, op := .x86 .add_rr64, operands := [defReg 7, useReg 7, useReg 6] },
      { id := 1, op := .x86 .mov_rr64, operands := [defReg 0, useReg 7] },
      { id := 2, op := .x86 .ret, operands := [useReg 0], flags := { isTerminator := true } }]
  }] }

def image : Bytes := [0x48, 0x01, 0xf7, 0x48, 0x89, 0xf8, 0xc3]

def addListing : Image :=
  [⟨0, 3, .rr ⟨.w64, .add, 7, 6⟩⟩, ⟨3, 3, .rr ⟨.w64, .mov, 0, 7⟩⟩, ⟨6, 1, .ret⟩]

theorem addLeaf_certified : assembleLeaf addLeaf = some (addListing, image) := by rfl

theorem addLeaf_refines : (instructions addListing .x86Fast).Refines (machine image) :=
  (assembleLeaf_refines addLeaf_certified .x86Fast).2.2

example : checkListing addLeaf [0x48, 0x29, 0xf7, 0x48, 0x89, 0xf8, 0xc3] = none := by rfl

theorem addLeaf_emits : emitLeaf addLeaf = some image := by rfl

def result (code : Bytes) (input : Input) (rs : Regs) : Option Nat := do
  let start ← entry .x86Fast input rs
  let a ← step code start
  let b ← step code a
  let c ← step code b
  let some (.returned (.bits 64 n)) := c.exit | none
  return n

/-- The closed leaf runs from actual argument delivery, reads its
instruction stream and returns RAX, including carry out of bit 63. -/
theorem addLeaf_result (x y : Nat) (m : Memory) (rs : Regs) :
    ((emitLeaf addLeaf).bind fun code =>
      result code { args := [.bits 64 (x % 2^64), .bits 64 (y % 2^64)], mem := m } rs) =
    Mach.evalPure (.x86 .add_rr64) [x, y] := by
  rw [addLeaf_emits]
  have hx : x % 2^64 < 2^64 := Nat.mod_lt _ (by decide)
  have hy : y % 2^64 < 2^64 := Nat.mod_lt _ (by decide)
  have ax : argWord (.bits 64 (x % 2^64)) = some (x % 2^64, none) := by simp [argWord, hx]
  have ay : argWord (.bits 64 (y % 2^64)) = some (y % 2^64, none) := by simp [argWord, hy]
  change result image _ rs = _
  simp only [result, entry, ABI.Conv.regs, deliver, ax, ay]
  change some (((((x % 2^64) % 2^64) + ((y % 2^64) % 2^64)) % 2^64) % 2^64 % 2^64) =
    some ((x + y) % 2^64)
  simp only [Nat.mod_mod, ← Nat.add_mod]

example : emitTPDE [.mov 0 7, .rr .add 0 6] =
    some [0x48, 0x89, 0xf8, 0x48, 0x01, 0xf0] := by rfl

example : emitTPDE [.ri .sub 11 0xffffff80] = some [0x49, 0x83, 0xeb, 0x80] := by rfl

example : emitTPDE [.imul 1 9 128] = some [0x49, 0x69, 0xc9, 0x80, 0, 0, 0] := by rfl

example : emitTPDE [.mov 16 0] = none := by rfl

example : RR.decode [0x4d, 0x01, 0xc8, 0x90] = some (⟨.w64, .add, 8, 9⟩, [0x90]) := by rfl

example : RR.decode [0x48, 0x01] = none := by rfl

example : decode [0x48, 0x89, 0x44, 0x24, 0x80, 0xc3] =
    some (.mem .w64 .store 0 (.based 4 none (-128)), [0xc3]) := by rfl

example : decode [0x48, 0x8b, 0x05, 0xff, 0xff, 0xff, 0xff] =
    some (.mem .w64 .load 0 (.rip (-1)), []) := by rfl

example : decode [0x0f, 0x85, 0xfc, 0xff, 0xff, 0xff] =
    some (.branch (.conditional 5) .rel32 (-4), []) := by rfl

example : decode [0x0f, 0x85, 0xfc, 0xff, 0xff] = none := by rfl

example : patch ⟨0, 1, 2, .rel8, some .jump⟩ 130 [0xeb, 0] = .error .outOfRange := by rfl
example : patch ⟨0, 1, 2, .rel8, some .jump⟩ 129 [0xeb, 0] = .ok [0xeb, 0x7f] := by rfl
example : patch ⟨0, 1, 5, .rel32, some .jump⟩ 0 [0xe9, 0, 0, 0] = .error .outOfBounds := by rfl

def backEdge : Buffer :=
  ⟨[0x90, 0xe9, 0, 0, 0, 0], [some 0], [⟨0, 2, 6, .rel32, some .jump⟩], []⟩

example : ((backEdge.relax [{ start := 1, stop := 6, branch := some .jump }]).map
    Buffer.finish) = some (.ok ([0x90, 0xeb, 0xfd], [])) := by rfl

example : Buffer.finish { backEdge with labels := [some 0, none] } = .error .unboundLabel := by rfl

example : (binaryPlan .w64 .sub 8 9 8).length = 2 := by rfl
example : checkedEmit (binaryPlan .w64 .sub 8 9 8) [] =
    some [0x4d, 0x29, 0xc8, 0x49, 0xf7, 0xd8] := by rfl

end Flurry.Neo.X86.Examples
