import Flurry.Neo.Hydrate.Image

namespace Flurry.Neo.Hydrate

def touched (arch : Arch) (r : Reloc) : Nat × Nat :=
  if r.kind = 0 then (0,0) else
  let relax := arch == .x86_64 && [41,42,0x8003].contains r.kind
  let start := if relax && r.offset >= 2 then r.offset - 2 else r.offset
  let wide := r.kind == 0x8000 ||
    (arch == .x86_64 && r.kind == 1) || (arch == .aarch64 && r.kind == 257)
  (start, r.offset + if wide then 8 else 4)

def collides (arch : Arch) (a : Patch) (r : Reloc) : Bool :=
  let (lo,hi) := touched arch r
  a.offset < hi && lo < a.offset + a.length

theorem no_patch_over_relocation {arch : Arch} {a : Patch} {r : Reloc}
    (h : collides arch a r = false) :
    (touched arch r).2 ≤ a.offset ∨ a.offset + a.length ≤ (touched arch r).1 := by
  unfold collides at h
  cases hr : touched arch r with
  | mk lo hi =>
    rw [hr] at h
    by_cases h₁ : a.offset < hi
    · have hn : ¬ lo < a.offset + a.length := by
        intro h₂
        simp [h₁,h₂] at h
      exact Or.inr (Nat.le_of_not_gt hn)
    · exact Or.inl (Nat.le_of_not_gt h₁)

def Plan.site (plan : Plan) (x : Placed) (r : Reloc) : Except LinkError Site := do
  let some b := resolve plan.g.ps plan.g.syms x.item.id.cgu r.target
    | throw .corruptProduct
  let some sym := address plan.placed plan.p b | throw .badPlacement
  let got := match r.target with
    | .localSec _ => 0
    | .imported _ => plan.gotSlot b
  return { offset := r.offset, place := x.addr + r.offset, sym, addend := r.addend,
           got, gotBase := if plan.got.isEmpty then 0 else plan.gotStart }

def Plan.relocate (plan : Plan) (x : Placed) : Except LinkError Bytes := do
  let cfg := plan.g.cfg
  let sec := x.item.sec
  let mut bs := sec.bytes
  for r in sec.relocs do
    let site ← plan.site x r
    bs ← applyRelocation cfg r.kind site bs
  let mut edits : List Edit := []
  for (owner, a) in plan.g.patches do
    if owner == x.item.id then
      if sec.relocs.any (collides cfg.arch a) then throw .badPatch
      let data ← nops cfg.arch a.length
      edits := edits ++ [⟨a.offset,data⟩]
  let out ← patchAll bs edits
  if out.length != sec.bytes.length then throw .badPatch
  return out

def Plan.emit (plan : Plan) : Except LinkError Image := do
  let cfg := plan.g.cfg
  let hdr := match cfg.format with
    | .elf => elfHeaders cfg plan.entry plan.regions
    | .machO => machHeaders cfg plan.entry plan.regions
  let mut chunks : List Chunk := [⟨0,hdr⟩]
  let mut lastCode : Option Nat := none
  for x in plan.placed do
    let kind := x.item.sec.kind
    if kind == .bssZero then continue
    if kind == .textHot || kind == .textNormal then
      if let some stop := lastCode then
        if x.addr > stop then
          let gap ← nops cfg.arch (x.addr-stop)
          chunks := ⟨stop-cfg.base,gap⟩ :: chunks
      lastCode := some x.stop
    let payload ← plan.relocate x
    chunks := ⟨x.addr-cfg.base,payload⟩ :: chunks
  for (b, i) in plan.got.zipIdx do
    let some sym := address plan.placed plan.p b | throw .badPlacement
    chunks := ⟨plan.gotStart + i*8 - cfg.base,le sym 8⟩ :: chunks
  return { entry := plan.entry, chunks, regions := plan.regions,
           format := cfg.format, arch := cfg.arch }

/-- The fully resolved static host closure. Imported dynamic symbols,
automatic branch-island allocation and external linker fallback are outside
this function. Missing targets and unrepresentable relocations fail. -/
def build (cfg : Config) (products : Products) : Except LinkError Image := do
  let g ← collect cfg products
  let plan ← layout g
  plan.emit

def link (cfg : Config) (products : List Product) : Except LinkError Image :=
  match build cfg products with
  | .error e => .error e
  | .ok candidate => sealImage candidate

theorem link_valid {cfg : Config} {ps : Products} {im : Image}
    (h : link cfg ps = .ok im) : im.valid = true := by
  unfold link at h
  cases hc : build cfg ps with
  | error => rw [hc] at h; contradiction
  | ok candidate =>
    rw [hc] at h
    exact valid_of_seal (im := candidate) h

theorem loaded_entry {cfg : Config} {ps : Products} {im : Image}
    (h : link cfg ps = .ok im) :
    (∃ b, im.fetch im.entry = some b) ∧ im.canWrite im.entry = false := by
  have hv := link_valid h
  have he := (Image.valid_parts hv).2.2.2
  cases hb : im.fetch im.entry with
  | none => simp [hb] at he
  | some b => exact ⟨⟨b,rfl⟩, Image.write_xor_execute hv hb⟩

theorem link_reordered_writes {cfg : Config} {ps : Products} {im : Image}
    (h : link cfg ps = .ok im) (cs : List Chunk) (perm : im.chunks.Perm cs)
    (hs : separated cs) (addr : Nat) :
    im.read addr = {im with chunks := cs}.read addr :=
  read_permutation im cs perm (Image.valid_parts (link_valid h)).2.2.1 hs addr

end Flurry.Neo.Hydrate
