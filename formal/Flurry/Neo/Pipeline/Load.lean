import Flurry.Neo.Pipeline.Driver
import Flurry.Neo.Pipeline.Simulation
import Flurry.Neo.X86
import Flurry.Neo.ARM
import Flurry.Neo.Hydrate

/-! Entry-relative machines for closed, position-independent leaves. -/
namespace Flurry.Neo.Load
open Hydrate

def matchesText (im : Image) (bs : Bytes) : Bool :=
  (List.range bs.length).all fun i => im.fetch (im.entry+i) == bs[i]?

theorem fetch_exact {cfg : Config} {ps : Products} {im : Image} {bs : Bytes}
    (linked : link cfg ps = .ok im) (h : matchesText im bs = true)
    (i : Nat) (hi : i < bs.length) :
    im.fetch (im.entry+i) = some bs[i] ∧ im.canWrite (im.entry+i) = false := by
  have he := List.all_eq_true.mp h i (List.mem_range.mpr hi)
  have fetch : im.fetch (im.entry+i) = some bs[i] :=
    (eq_of_beq he).trans (List.getElem?_eq_getElem hi)
  exact ⟨fetch, Image.write_xor_execute (link_valid linked) fetch⟩

def load (cfg : Config) (ps : Products) (n : Nat) : Option Bytes := do
  let .ok im := link cfg ps | none
  guard (im.arch == cfg.arch)
  guard (0 < n ∧ im.entry + n ≤ 2^64)
  guard (im.arch = .x86_64 ∨ (im.entry % 4 = 0 ∧ n % 4 = 0))
  (List.range n).mapM fun i => im.fetch (im.entry+i)

def x86Bytes (bs : Bytes) : X86.Bytes := bs.map (fun b => b.toBitVec.toFin)
def armBytes (bs : Bytes) : List Nat := bs.map UInt8.toNat

def State : Arch → Type
  | .x86_64 => X86.State
  | .aarch64 => ARM.State

def native : (arch : Arch) → ABI.Conv → Bytes → Machine (State arch)
  | .x86_64, cc, bs => X86.machineFor cc (x86Bytes bs)
  | .aarch64, _, bs => ARM.machine (armBytes bs) 0

def emit (arch : Arch) (f : Mach.Func) : Option Bytes :=
  match arch with
  | .x86_64 => (X86.emitLeaf f).map fun bs => bs.map fun b => UInt8.ofNat b.val
  | .aarch64 => (ARM.emitLeaf f).map fun bs => bs.map UInt8.ofNat

def linkLeaf (cfg : Config) (f : Mach.Func) : Option Bytes := do
  let bytes ← emit cfg.arch f
  let name := if cfg.format == .machO && cfg.entry == "_main" then "main" else cfg.entry
  load cfg [Product.text name bytes] bytes.length

set_option maxRecDepth 8192 in
theorem arm_add_image :
    (linkLeaf {arch := .aarch64} ARM.addLeaf).map armBytes = some ARM.addBytes := by
  decide

set_option maxRecDepth 8192 in
theorem x86_add_image :
    (linkLeaf {} X86.Examples.addLeaf).map x86Bytes = some X86.Examples.image := by
  decide

theorem x86_linked_result (x y : Nat) (m : Memory) (rs : X86.Regs) :
    ((linkLeaf {} X86.Examples.addLeaf).bind fun bs =>
      X86.Examples.result (x86Bytes bs)
        {args := [.bits 64 (x % 2^64), .bits 64 (y % 2^64)], mem := m} rs) =
    Mach.evalPure (.x86 .add_rr64) [x,y] := by
  have e := X86.Examples.addLeaf_result x y m rs
  rw [X86.Examples.addLeaf_emits] at e
  cases h : linkLeaf {} X86.Examples.addLeaf with
  | none => have := x86_add_image; rw [h] at this; contradiction
  | some bs =>
    have same : x86Bytes bs = X86.Examples.image := by simpa [h] using x86_add_image
    simpa only [Option.bind_some, same] using e

theorem arm_linked_result (x y : Nat) (hx : x < 2^64) (hy : y < 2^64) (mem : Memory) :
    ∃ bs, linkLeaf {arch := .aarch64} ARM.addLeaf = some bs ∧
      (ARM.machine (armBytes bs) 0).Returns {args := [.bits 64 x, .bits 64 y], mem}
        {exit := .returned (.bits 64 ((x + y) % 2^64)), mem} := by
  obtain ⟨code, emitted, result⟩ := ARM.addLeaf_returns x y hx hy mem
  have eq : code = ARM.addBytes := Option.some.inj (emitted.symm.trans ARM.addLeaf_bytes)
  cases h : linkLeaf {arch := .aarch64} ARM.addLeaf with
  | none => have := arm_add_image; rw [h] at this; contradiction
  | some bs =>
    have same : armBytes bs = ARM.addBytes := by simpa [h] using arm_add_image
    exact ⟨bs, rfl, by rw [same, ← eq]; exact result⟩

end Flurry.Neo.Load
