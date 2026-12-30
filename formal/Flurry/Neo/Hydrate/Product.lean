import Flurry.Neo.Core

/-!
Projection of the native payload of pipeline/src/product.fl (FLPROD v4).
SectionToc.reloc_start/count and imported string identities have been
decoded. Coordinates are relative to the start of the owning section.
BSS carries a length but occupies no bytes of the product payload.
-/
namespace Flurry.Neo.Hydrate

abbrev Bytes := List UInt8

inductive Format where
  | elf | machO
  deriving DecidableEq, Repr

structure Config where
  arch : Arch := .x86_64
  format : Format := .elf
  entry : String := "_start"
  base : Nat := 0x400000
  gc : Bool := true
  icf : Bool := true
  ipra : Bool := true
  emitGot : Bool := false
  loopAlign : Nat := 16
  deriving Repr

def Config.darwin (arch : Arch) : Config :=
  { arch, format := .machO, entry := "_main", base := 0x100000000 }

def Config.page (c : Config) : Nat :=
  match c.arch, c.format with
  | .x86_64, _ => 4096
  | .aarch64, .elf => 65536
  | .aarch64, .machO => 16384

inductive LinkError where
  | corruptProduct | overflow | tlsForbidden | duplicate (name : String)
  | missing (name : String) | interfaceMismatch (name : String)
  | frameExceeded | unsupported (kind : Nat) | missingGot
  | badPlacement | badEntry | badPatch | incompleteClosure | badFold
  deriving DecidableEq, Repr

inductive SectionKind where
  | textHot | textNormal | textCold | rodata | dataRW | bssZero
  | ehFrame | flurryMeta | customNamed
  deriving DecidableEq, Repr

def SectionKind.code : SectionKind → Bool
  | .textHot | .textNormal | .textCold => true
  | _ => false

def SectionKind.mutableData : SectionKind → Bool
  | .dataRW | .bssZero => true
  | _ => false

inductive Handle where
  | localSec (index : Nat)
  | imported (index : Nat)
  deriving DecidableEq, Repr

structure Reloc where
  offset : Nat
  kind : Nat
  target : Handle
  addend : Int := 0
  /-- CompactReloc._pad1 = 1 marks x86 branch operands. -/
  branchHint : Bool := false
  deriving DecidableEq, Repr

def Reloc.mach (r : Reloc) : Bool := r.kind >= 0x8000

def Reloc.isBranch (r : Reloc) (arch : Arch) : Bool :=
  match arch with
  | .aarch64 => r.kind == 282 || r.kind == 283
  | .x86_64 => r.branchHint && (r.kind == 2 || r.kind == 4)

def Reloc.tls (r : Reloc) (arch : Arch) : Bool :=
  match arch with
  | .x86_64 => [18,22,23,0x8009].contains r.kind
  | .aarch64 =>
    (512 <= r.kind && r.kind <= 567) || r.kind == 0x8008 || r.kind == 0x8009

structure Section where
  kind : SectionKind
  name : String := ""
  bytes : Bytes := []
  bssSize : Nat := 0
  alignLog : Nat := 0
  relocs : List Reloc := []
  foldable : Bool := false
  addressTaken : Bool := false
  writable : Bool := false
  loopHeader : Bool := false
  deriving Repr

def Section.size (s : Section) : Nat :=
  if s.kind = .bssZero then s.bssSize else s.bytes.length

def Section.tls (s : Section) (c : Config) : Bool :=
  s.name == ".tdata" || s.name == ".tbss" ||
  (c.format == .machO &&
   ["__thread_data","__thread_bss","__thread_vars"].contains s.name) ||
  s.relocs.any (·.tls c.arch)

inductive Visibility where
  | localInternal | packageHidden | globalExport | externDynamic
  deriving DecidableEq, Repr

structure Exported where
  name : String
  sectionIdx : Nat
  offset : Nat := 0
  size : Nat := 0
  visibility : Visibility := .globalExport
  deriving Repr

structure Imported where
  name : String
  expectedInterface : Option Nat := none
  externC : Bool := false
  weak : Bool := false
  deriving Repr

structure Patch where
  sectionIdx : Nat
  kind : Nat
  reg : Nat
  offset : Nat
  length : Nat
  shrink : Nat
  deriving Repr

structure Summary where
  gpr : Nat := 0
  vec : Nat := 0
  kmask : Nat := 0
  fast : Bool := false
  indirect : Bool := false
  externC : Bool := false
  frame : Nat := 0
  bound : Option Nat := none
  deriving Repr

structure Product where
  sections : List Section
  exports : List Exported := []
  imports : List Imported := []
  interfaceId : Option Nat := none
  summary : Summary := {}
  certifiedMaxFrame : Option Nat := none
  runtimePrimitive : Bool := false
  dataUnit : Bool := false
  cffiTls : Bool := false
  patches : List Patch := []
  deriving Repr

def Product.text (name : String) (code : Bytes) : Product :=
  { sections := [{ kind := .textNormal, name := ".text", alignLog := 4, bytes := code }]
    exports := [{ name, sectionIdx := 0, size := code.length }] }

def Product.validRef (p : Product) (r : Reloc) : Bool :=
  r.kind < 65536 && r.offset < 2^32 &&
  -2147483648 <= r.addend && r.addend < 2147483648 &&
  match r.target with
  | .localSec i => i < p.sections.length
  | .imported i => i < p.imports.length

def Product.check (c : Config) (p : Product) : Except LinkError Unit := do
  if !p.cffiTls && p.sections.any (·.tls c) then throw .tlsForbidden
  if p.summary.frame > p.summary.bound.getD p.summary.frame ||
      p.summary.frame > p.certifiedMaxFrame.getD p.summary.frame then throw .frameExceeded
  for s in p.sections do
    if s.alignLog > 31 || s.size >= 2^32 || !s.relocs.all p.validRef then
      throw .corruptProduct
    if s.kind == .bssZero then
      if !s.bytes.isEmpty || !s.relocs.isEmpty then throw .corruptProduct
    else if s.bssSize != 0 then throw .corruptProduct
  for e in p.exports do
    let some s := p.sections[e.sectionIdx]? | throw .corruptProduct
    if e.offset + e.size > s.size then throw .corruptProduct
  for a in p.patches do
    let some s := p.sections[a.sectionIdx]? | throw .corruptProduct
    if a.offset + a.length > s.bytes.length then throw .badPatch

/-- Keep both coordinates, avoiding accidental lookup in a neighbouring CGU. -/
structure Id where
  cgu : Nat
  idx : Nat
  deriving DecidableEq, Repr, Inhabited

abbrev Products := List Product

def allIds (ps : Products) : List Id :=
  ps.zipIdx.flatMap fun (p, i) => (List.range p.sections.length).map (Id.mk i)

def getSection (ps : Products) (id : Id) : Option Section := do
  let p ← ps[id.cgu]?
  p.sections[id.idx]?

/-- symtab.fl. Inverse priority is clamped before packing. -/
def winnerWord (rank file slot : Nat) : Nat :=
  rank % 16 * 1152921504606846976 +
    (268435455 - file) * 4294967296 + slot % 4294967296

theorem winner_rank (r f i : Nat) (h : r < 16) :
    winnerWord r f i / 1152921504606846976 = r := by
  unfold winnerWord
  rw [Nat.mod_eq_of_lt h]
  omega

theorem winner_file (r f i : Nat) (h : f ≤ 268435455) :
    268435455 - (winnerWord r f i / 4294967296) % 268435456 = f := by
  unfold winnerWord
  omega

theorem winner_slot (r f i : Nat) (h : i < 4294967296) :
    winnerWord r f i % 4294967296 = i := by
  unfold winnerWord
  rw [Nat.mod_eq_of_lt h]
  omega

def claim : List Nat → Nat
  | [] => 0
  | w :: ws => max w (claim ws)

/-- At the CAS linearization point a claim contributes a max.
This argument concerns the winner, not duplicate diagnostics. -/
theorem claim_permutation {xs ys : List Nat} (h : xs.Perm ys) :
    claim xs = claim ys := by
  induction h with
  | nil => rfl
  | cons _ _ ih => simp only [claim, ih]
  | swap => simp only [claim]; omega
  | trans _ _ ih₁ ih₂ => exact ih₁.trans ih₂

structure Binding where
  name : String
  id : Id
  offset : Nat
  interfaceId : Option Nat
  deriving Repr

abbrev Symbols := List Binding

def lookup (syms : Symbols) (name : String) : Option Binding :=
  syms.find? (·.name == name)

/-- Every exported product row enters register_global_symbols as RANK_STRONG.
We reject ambiguous tables even if all uses were removed by GC. -/
def register (ps : Products) : Except LinkError Symbols := do
  let mut syms : Symbols := []
  for (p, i) in ps.zipIdx do
    for e in p.exports do
      if (lookup syms e.name).isSome then throw (.duplicate e.name)
      syms := ⟨e.name, ⟨i, e.sectionIdx⟩, e.offset, p.interfaceId⟩ :: syms
  for p in ps do
    for im in p.imports do
      if let some want := im.expectedInterface then
        if let some b := lookup syms im.name then
          if let some actual := b.interfaceId then
            if actual != want then throw (.interfaceMismatch im.name)
  return syms

def lookupEntry (cfg : Config) (syms : Symbols) : Option Binding :=
  match lookup syms cfg.entry with
  | some b => some b
  | none =>
    if cfg.format = .machO then
      let alt := match cfg.entry.toList with
        | '_' :: rest => String.ofList rest
        | _ => "_" ++ cfg.entry
      lookup syms alt
    else none

def resolve (ps : Products) (syms : Symbols) (i : Nat) : Handle → Option Binding
  | .localSec j => some ⟨"", ⟨i,j⟩, 0, none⟩
  | .imported j => do
    let p ← ps[i]?
    let im ← p.imports[j]?
    lookup syms im.name

end Flurry.Neo.Hydrate
