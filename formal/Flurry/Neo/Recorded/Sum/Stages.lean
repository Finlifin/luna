import Flurry.Neo.Recorded.Sum.Flow
import Flurry.Neo.Recorded.Sum.Native

namespace Flurry.Neo.Recorded.Sum
open Pipeline
set_option maxRecDepth 8192
set_option maxHeartbeats 2500000

def path : Arch → Capture.Path
  | .x86_64 => AMD64.path
  | .aarch64 => ARM64.path

def code : Arch → Hydrate.Bytes
  | .x86_64 => AMD64.code
  | .aarch64 => ARM64.code

def image : Arch → Hydrate.ELFRead.Image
  | .x86_64 => AMD64.image
  | .aarch64 => ARM64.image

def last : Arch → Mach.Raw.MachFunc
  | .x86_64 => AMD64.mach2
  | .aarch64 => ARM64.mach2

def allocatedBody (a : Arch) := (last a).decode.get (by cases a <;> decide)
def ev (a : Arch) := (Recorded.evidence (path a)).get (by cases a <;> decide)

theorem allocated (a : Arch) :
    (path a).matchesRequest (.optimizing (ev a)) = true ∧
    Allocated (options a) (unit (sym a)) (g a true) (ev a) (allocatedBody a) := by
  constructor
  · cases a <;> decide
  · apply finish_facts
    cases a <;> rfl

theorem checked_encoding :
    X86.emitLeaf (allocatedBody .x86_64) = none ∧
    X86.CheckedLeaf.emit (allocatedBody .x86_64) = some (Load.x86Bytes AMD64.code) :=
  ⟨rfl,rfl⟩

theorem emitted (a : Arch) :
    generate (options a) (unit (sym a)) (g a true) (.optimizing (ev a)) = .ok (code a) := by
  have done : finishMach (options a) (unit (sym a)) (g a true) (ev a) =
      .ok (allocatedBody a) := by cases a <;> rfl
  have emit : Load.emit (options a).link.arch (allocatedBody a) = some (code a) := by
    cases a with
    | x86_64 =>
      change ((X86.emitLeaf (allocatedBody .x86_64) <|>
        X86.CheckedLeaf.emit (allocatedBody .x86_64)).map _) = _
      rw [checked_encoding.1,checked_encoding.2]
      rfl
    | aarch64 =>
      let f := allocatedBody .aarch64
      let b := f.blocks[0]'(by decide)
      have plan : ARM.emitBody f b = some
          [.reg .adds .w64 0 0 1,.bcond 3 8,.brk 1,.jump .ret 30] := by rfl
      have size : f.blocks.length = 1 := rfl
      have index : f.blocks[f.entry]? = some b := rfl
      change (ARM.emitLeaf f).map (List.map UInt8.ofNat) = _
      simp [ARM.emitLeaf,size,index,guard,ARM.emitBlock,plan,arm_wire]
      rfl
  have valid : (g a true).valid = true := by cases a <;> rfl
  have name : ((unit (sym a)).symbol == (g a true).symbol) = true := by cases a <;> rfl
  have route : Driver.route (options a) (g a true) = .mach := by cases a <;> rfl
  simp only [generate,valid,name,route,done]
  have bind_ok {α : Type} (v : α) (f : α → Except Failure Hydrate.Bytes) :
      ((Except.ok v : Except Failure α) >>= f) = f v := rfl
  simp only [ite_true,pure, bind_ok,emit]
  rfl

theorem fetched (a : Arch) :
    Hydrate.ELFRead.fetch a (image a) "add_words" = some (code a) := by
  cases a
  · exact AMD64.fetched
  · exact ARM64.fetched

end Flurry.Neo.Recorded.Sum
