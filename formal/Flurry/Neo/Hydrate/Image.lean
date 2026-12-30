import Flurry.Neo.Hydrate.Layout

namespace Flurry.Neo.Hydrate

structure Chunk where
  offset : Nat
  bytes : Bytes
  deriving Repr

def Chunk.stop (c : Chunk) := c.offset + c.bytes.length

def Chunk.includes (c : Chunk) (off : Nat) : Bool :=
  c.offset ≤ off && off < c.stop

def Chunk.separate (c d : Chunk) : Bool :=
  c.stop ≤ d.offset || d.stop ≤ c.offset

def Chunk.read (c : Chunk) (off : Nat) : Option UInt8 :=
  if c.includes off then c.bytes[off-c.offset]? else none

def fileByte (off : Nat) : List Chunk → UInt8
  | [] => 0
  | c :: cs => (c.read off).getD (fileByte off cs)

def separated (cs : List Chunk) := cs.Pairwise fun c d => c.separate d = true

theorem separate_symm {c d : Chunk} (h : c.separate d = true) : d.separate c = true := by
  unfold Chunk.separate at *
  rw [Bool.or_comm]
  exact h

theorem separate_not_both {c d : Chunk} {off : Nat}
    (h : c.separate d = true) (hc : c.includes off = true) :
    d.includes off = false := by
  simp only [Chunk.separate, Chunk.includes, Bool.and_eq_true,
    Bool.or_eq_true, decide_eq_true_eq] at h hc
  by_cases hd : d.includes off = true
  · simp only [Chunk.includes, Bool.and_eq_true, decide_eq_true_eq] at hd
    omega
  · exact Bool.eq_false_iff.mpr hd

theorem fileByte_of_mem {cs : List Chunk} {c : Chunk} {off : Nat}
    (hs : separated cs) (hm : c ∈ cs) (hc : c.includes off = true) :
    fileByte off cs = (c.bytes[off-c.offset]?).getD 0 := by
  induction cs with
  | nil => contradiction
  | cons d ds ih =>
    have ⟨pair,tail⟩ := List.pairwise_cons.mp hs
    rcases List.mem_cons.mp hm with eq | hm
    · subst d
      have hfit := hc
      simp only [Chunk.includes, Chunk.stop, Bool.and_eq_true, decide_eq_true_eq] at hfit
      have hidx : off - c.offset < c.bytes.length := by
        have addBound : c.offset + (off - c.offset) < c.offset + c.bytes.length := by
          rw [Nat.add_sub_of_le hfit.1]
          exact of_decide_eq_true hfit.2
        exact Nat.add_lt_add_iff_left.mp addBound
      simp [fileByte, Chunk.read, hc, List.getElem?_eq_getElem hidx]
    · have hd := separate_not_both (separate_symm (pair c hm)) hc
      rw [fileByte, Chunk.read, hd]
      exact ih tail hm

theorem fileByte_outside {cs : List Chunk} {off : Nat}
    (h : ∀ c ∈ cs, c.includes off ≠ true) : fileByte off cs = 0 := by
  induction cs with
  | nil => rfl
  | cons c cs ih =>
    have hc := h c List.mem_cons_self
    simp [fileByte, Chunk.read, hc, ih (fun d hd => h d (List.mem_cons_of_mem _ hd))]

/-- Parallel and streaming writes may arrive in different orders. Byte
equivalence follows from range separation and equal multisets of chunks.
This does not assume equality of the resulting file images. -/
theorem fileByte_permutation {xs ys : List Chunk} (h : xs.Perm ys)
    (hx : separated xs) (hy : separated ys) (off : Nat) :
    fileByte off xs = fileByte off ys := by
  by_cases hit : ∃ c ∈ xs, c.includes off = true
  · obtain ⟨c,hm,hc⟩ := hit
    rw [fileByte_of_mem hx hm hc, fileByte_of_mem hy (h.mem_iff.mp hm) hc]
  · have miss : ∀ c ∈ xs, c.includes off ≠ true := fun c hm hc => hit ⟨c,hm,hc⟩
    rw [fileByte_outside miss, fileByte_outside (fun c hm => miss c (h.mem_iff.mpr hm))]

structure Image where
  entry : Nat
  chunks : List Chunk
  arch : Arch
  format : Format
  regions : List Region
  deriving Repr

def Image.regionAt (im : Image) (addr : Nat) : Option Region :=
  im.regions.find? (·.contains addr)

def Image.read (im : Image) (addr : Nat) : Option UInt8 := do
  let r ← im.regionAt addr
  let delta := addr - r.addr
  return if delta < r.fileSize then fileByte (r.offset + delta) im.chunks else 0

def Image.fetch (im : Image) (addr : Nat) : Option UInt8 := do
  let r ← im.regionAt addr
  if r.executable then im.read addr else none

def Image.canWrite (im : Image) (addr : Nat) : Bool :=
  ((im.regionAt addr).map Region.writable).getD false

theorem read_bss {im : Image} {addr : Nat} {r : Region}
    (h : im.regionAt addr = some r) (hz : r.fileSize ≤ addr - r.addr) :
    im.read addr = some 0 := by
  simp [Image.read, h, Nat.not_lt.mpr hz]

theorem read_permutation (im : Image) (xs : List Chunk)
    (h : im.chunks.Perm xs) (h₀ : separated im.chunks) (h₁ : separated xs)
    (addr : Nat) : im.read addr = {im with chunks := xs}.read addr := by
  unfold Image.read Image.regionAt
  simp only [fileByte_permutation h h₀ h₁]

def pairCheck {α : Type} (f : α → α → Bool) : List α → Bool
  | [] => true
  | x :: xs => xs.all (f x) && pairCheck f xs

theorem pairCheck_sound {α : Type} {f : α → α → Bool} {xs : List α}
    (h : pairCheck f xs = true) : xs.Pairwise fun x y => f x y = true := by
  induction xs with
  | nil => exact .nil
  | cons _ _ ih =>
    rw [pairCheck, Bool.and_eq_true, List.all_eq_true] at h
    exact .cons h.1 (ih h.2)

def Image.valid (im : Image) : Bool :=
  im.regions.all Region.valid &&
  pairCheck Region.separate im.regions &&
  pairCheck Chunk.separate im.chunks &&
  (im.fetch im.entry).isSome

def sealImage (im : Image) : Except LinkError Image :=
  if im.valid then .ok im else .error .badPlacement

theorem valid_of_seal {im result : Image} (h : sealImage im = .ok result) :
    result.valid = true := by
  unfold sealImage at h
  split at h
  · cases h; assumption
  · contradiction

theorem Image.valid_parts {im : Image} (h : im.valid = true) :
    (∀ r ∈ im.regions, r.valid = true) ∧
    (im.regions.Pairwise fun x y => x.separate y = true) ∧
    separated im.chunks ∧ (im.fetch im.entry).isSome = true := by
  simp only [Image.valid, Bool.and_eq_true, List.all_eq_true] at h
  exact ⟨h.1.1.1, pairCheck_sound h.1.1.2, pairCheck_sound h.1.2, h.2⟩

theorem Image.write_xor_execute {im : Image} (h : im.valid = true) {addr : Nat}
    {v : UInt8} (hf : im.fetch addr = some v) : im.canWrite addr = false := by
  cases hr : im.regionAt addr with
  | none => simp [Image.fetch, hr] at hf
  | some r =>
    have hm : r ∈ im.regions := List.mem_of_find?_eq_some hr
    have hv := (Image.valid_parts h).1 r hm
    cases hex : r.executable with
    | false => simp [Image.fetch, hr, hex] at hf
    | true =>
      cases hw : r.writable with
      | true => simp [Region.valid, hex, hw] at hv
      | false => simp [Image.canWrite, hr, hw]

def phdr (typ flags off va file mem alignment : Nat) : Bytes :=
  le typ 4 ++ le flags 4 ++ le off 8 ++ le va 8 ++ le va 8 ++ le file 8 ++
  le mem 8 ++ le alignment 8

def loadHeader (page : Nat) (r : Region) : Bytes :=
  phdr 1 (4 + (if r.writable then 2 else 0) + (if r.executable then 1 else 0))
    r.offset r.addr r.fileSize r.memSize page

/-- Program-header projection. The ELF section table and build ID are
excluded from the model. The note payload starts at file byte 360. -/
def elfHeaders (cfg : Config) (entry : Nat) (regions : List Region) : Bytes :=
  let machine := if cfg.arch = .x86_64 then 62 else 183
  let header : Bytes := [0x7f,0x45,0x4c,0x46,2,1,1,0] ++ le 0 8 ++
    le 2 2 ++ le machine 2 ++ le 1 4 ++ le entry 8 ++ le 64 8 ++ le 0 8 ++
    le 0 4 ++ le 64 2 ++ le 56 2 ++ le 5 2 ++ le 64 2 ++ le 0 4
  let note := phdr 4 4 344 (cfg.base + 344) 48 48 4
  let stack := phdr 0x6474e551 6 0 0 0 0 16
  header ++ regions.flatMap (loadHeader cfg.page) ++ note ++ stack ++
    le 4 4 ++ le 32 4 ++ le 3 4 ++ [0x47,0x4e,0x55,0]

def machSegment (name : String) (r : Region) (prot : Nat) : Bytes :=
  let ident := name.toUTF8.data.toList
  le 0x19 4 ++ le 72 4 ++ ident ++ le 0 (16-ident.length) ++
    le r.addr 8 ++ le r.memSize 8 ++ le r.offset 8 ++ le r.fileSize 8 ++
    le prot 4 ++ le prot 4 ++ le 0 8

/-- Fixed slide zero. Only the mapping commands and LC_MAIN are observed. -/
def machHeaders (cfg : Config) (entry : Nat) (regions : List Region) : Bytes :=
  let (cpu,sub) := if cfg.arch = .x86_64 then (0x1000007,3) else (0x100000c,0)
  let header := le 0xfeedfacf 4 ++ le cpu 4 ++ le sub 4 ++ le 2 4 ++ le 4 4 ++
    le 240 4 ++ le 0x200085 4 ++ le 0 4
  let guardPage := machSegment "__PAGEZERO" ⟨0,0,0,cfg.base,false,false⟩ 0
  let loads := regions.flatMap fun r =>
    if r.executable then machSegment "__TEXT" r 5 else machSegment "__DATA" r 3
  let main := le 0x80000028 4 ++ le 24 4 ++ le (entry-cfg.base) 8 ++ le 0 8
  header ++ guardPage ++ loads ++ main

end Flurry.Neo.Hydrate
