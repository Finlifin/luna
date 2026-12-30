import Flurry.Neo.X86.Mach
import Flurry.Neo.X86.Image

namespace Flurry.Neo.X86

/-- The listing is obtained from the assembly plan and encoder widths,
before decoding. No row is populated from the bytes under validation. -/
def listing : Nat → List Insn → Option Image
  | _, [] => some []
  | pc, i :: is => do
    let bs ← i.emit
    let more ← listing (pc + bs.length) is
    return ⟨pc, bs.length, i⟩ :: more

def leafListing (f : Mach.Func) : Option Image := do
  listing 0 (← leafPlan f)

/-- The external byte stream can also be supplied by an untrusted
emitter, provided its assembly listing has been established separately. -/
def checkListing (f : Mach.Func) (bs : Bytes) : Option Image := do
  let rows ← leafListing f
  if certify rows bs then some rows else none

theorem checkListing_refines {f : Mach.Func} {bs : Bytes} {rows : Image}
    (checked : checkListing f bs = some rows) (cc : ABI.Conv) :
    leafListing f = some rows ∧ (instructions rows cc).Refines (machineFor cc bs) := by
  cases h : leafListing f with
  | none => simp [checkListing, h] at checked
  | some img =>
    by_cases ok : certify img bs = true
    · simp [checkListing, h, ok] at checked
      subst rows
      exact ⟨rfl, image_refines cc ok⟩
    · simp [checkListing, h, ok] at checked

def assembleLeaf (f : Mach.Func) : Option (Image × Bytes) := do
  let code ← emitLeaf f
  let rows ← checkListing f code
  return (rows, code)

theorem assembleLeaf_refines {f : Mach.Func} {bs : Bytes} {rows : Image}
    (assembled : assembleLeaf f = some (rows, bs)) (cc : ABI.Conv) :
    emitLeaf f = some bs ∧ leafListing f = some rows ∧
      (instructions rows cc).Refines (machineFor cc bs) := by
  cases e : emitLeaf f with
  | none => simp [assembleLeaf, e] at assembled
  | some code =>
    cases p : checkListing f code with
    | none => simp [assembleLeaf, e, p] at assembled
    | some img =>
      simp [assembleLeaf, e, p] at assembled
      obtain ⟨rfl, rfl⟩ := assembled
      exact ⟨rfl, checkListing_refines p cc⟩

end Flurry.Neo.X86
