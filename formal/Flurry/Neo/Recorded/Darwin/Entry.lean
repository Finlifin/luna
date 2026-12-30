import Flurry.Neo.Recorded.Darwin.Proof
import Flurry.Neo.Recorded.SumDarwin.ARM64

/-! A check specific to the static Darwin startup wrapper. Its external
entry, the local source main and the BL target are independent observations.
Check the old duplicate-name images separately in Darwin.Legacy. -/
namespace Flurry.Neo.Recorded.Darwin

open Hydrate.MachORead
open Hydrate.ELFRead (Image word fileSize)
set_option maxRecDepth 8192
set_option maxHeartbeats 4000000

def entryOffset (f : Image) : Option Nat := do
  let stop := 32 + word f 20 4
  guard (stop ≤ fileSize f)
  let cmds ← commands f stop (word f 16 4) 32
  let [main] := cmds.filter (fun c => c.kind == 0x80000028) | none
  guard (main.size = 24)
  return word f (main.pos + 8) 8

def uniqueAddress (f : Image) (name : String) (external : Bool) : Option Nat := do
  let (t,[va]) ← locate f name external | none
  let _ ← readAt f t va 4
  return va

def wrapper (f : Image) : Option Nat := do
  let off ← entryOffset f
  let (t,[va]) ← locate f "_main" | none
  guard (t.base + off = va)
  let _ ← readAt f t va 20
  return va

def call (f : Image) : Option ARM.Inst := do
  let body ← fetch f "_main" 20
  ARM.fetch (Load.armBytes body) 8

/-- Require unique local and external definitions and distinguish their
addresses. The branch is decoded using the same model as leaf execution. -/
structure Linked (f : Image) (w u : Nat) : Prop where
  offset : entryOffset f = some 656
  entry : wrapper f = some w
  localMain : uniqueAddress f "main" false = some u
  externalMain : uniqueAddress f "main" true = none
  distinct : w ≠ u
  instruction : call f = some (.b true ((u : Int) - (w+8 : Nat)))

def startup : Hydrate.Bytes :=
  [0xfd,0x7b,0xbf,0xa9,0xfd,0x03,0x00,0x91,0x0a,0,0,0x94,0xfd,0x7b,0xc1,0xa8,0xc0,3,0x5f,0xd6]

theorem startup_call {f : Image} (read : fetch f "_main" 20 = some startup) :
    call f = some (.b true 40) := by
  unfold call
  rw [read]
  simp only [Option.bind_eq_bind, Option.bind_some]
  have w : ARM.readWord ((Load.armBytes startup).drop 8) = some 0x9400000a := by decide
  rw [ARM.fetch,ite_eq_left (by decide),w]
  change ARM.decode 0x9400000a = _
  decide

theorem linked (b : Build) : Linked (image b) 0x100000290 0x1000002c0 := by
  cases b <;> exact ⟨by decide,by decide,by decide,by decide,by decide,startup_call (by decide)⟩

theorem linked_sum : Linked SumDarwin.ARM64.image 0x100000290 0x1000002c0 := by
  exact ⟨by decide,by decide,by decide,by decide,by decide,startup_call (by decide)⟩

theorem reject_legacy (b : Build) : wrapper (legacy b) = none := by
  obtain ⟨⟨t,vs⟩,found,eq⟩ := Option.map_eq_some_iff.mp (duplicate_main b)
  change vs = _ at eq
  subst vs
  unfold wrapper
  cases h : entryOffset (legacy b) <;> simp [found]

/-- An arbitrary register file on entry to BL. AArch64 links to the
instruction after BL and jumps relative to the address of BL itself. -/
theorem branch {f : Image} {w u : Nat} (ok : Linked f w u)
    (limit : u < 2^64) (s : ARM.State) (wherePC : s.pc = w + 8) :
    ∃ inst, call f = some inst ∧ (ARM.execute s inst).2.pc = u ∧
      (ARM.execute s inst).2.regs 30 = (w+12) % 2^64 ∧
      (ARM.execute s inst).2.mem = s.mem ∧ (ARM.execute s inst).1 = [] := by
  refine ⟨_,ok.instruction,?_,?_,rfl,rfl⟩
  · change ARM.signedField ARM.u64 (↑s.pc + (↑u - ↑(w+8))) = u
    rw [wherePC,show ((↑(w+8 : Nat) : Int) + (↑u - ↑(w+8 : Nat))) = ↑u by omega]
    unfold ARM.signedField ARM.u64
    rw [Int.emod_eq_of_lt (by omega) (by omega)]
    simp
  · change (s.pc+4) % ARM.u64 = _
    rw [wherePC]
    rfl

end Flurry.Neo.Recorded.Darwin
