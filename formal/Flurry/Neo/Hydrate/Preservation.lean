import Flurry.Neo.Hydrate.Link

namespace Flurry.Neo.Hydrate

/-- A byte in a file-backed region is the byte of the unique covering
chunk. No condition on the contents of other chunks is needed. -/
theorem loaded_byte {cfg : Config} {ps : Products} {im : Image}
    (h : link cfg ps = .ok im) {r : Region} {va : Nat}
    (hr : im.regionAt va = some r) (hf : va - r.addr < r.fileSize)
    {c : Chunk} (hm : c ∈ im.chunks) {i : Nat} (hi : i < c.bytes.length)
    (ha : r.offset + (va - r.addr) = c.offset + i) :
    im.read va = some c.bytes[i] := by
  have hs := (Image.valid_parts (link_valid h)).2.2.1
  have hc : c.includes (c.offset + i) = true := by
    unfold Chunk.includes Chunk.stop
    exact Bool.and_eq_true_iff.mpr ⟨decide_eq_true (Nat.le_add_right _ _),
      decide_eq_true (Nat.add_lt_add_iff_left.mpr hi)⟩
  have he := fileByte_of_mem hs hm hc
  rw [Nat.add_sub_cancel_left, List.getElem?_eq_getElem hi] at he
  simp [Image.read, hr, hf, ha, he]

theorem loaded_instruction {cfg : Config} {ps : Products} {im : Image}
    (h : link cfg ps = .ok im) {r : Region} {va : Nat}
    (hr : im.regionAt va = some r) (hx : r.executable = true)
    (hf : va - r.addr < r.fileSize)
    {c : Chunk} (hm : c ∈ im.chunks) {i : Nat} (hi : i < c.bytes.length)
    (ha : r.offset + (va - r.addr) = c.offset + i) :
    im.fetch va = some c.bytes[i] ∧ im.canWrite va = false := by
  have hfet : im.fetch va = some c.bytes[i] := by
    simp [Image.fetch, hr, hx, loaded_byte h hr hf hm hi ha]
  exact ⟨hfet,Image.write_xor_execute (link_valid h) hfet⟩

theorem pc32_after_edit (s : Site) (a : s.addend = -4) (bs : Bytes) {e : Edit}
    (h : x86Edit 2 s bs = .ok e) {out : Bytes} (hwrite : e.apply bs = .ok out) :
    out.length = bs.length ∧
    unsigned64 ((s.place : Int) + 4 + decode32 ((out.drop s.offset).take 4)) =
      s.sym % 18446744073709551616 := by
  have he := Edit.applied hwrite
  have hd := pc32_destination s a bs h
  change signedEdit s.offset (s.delta s.sym) = .ok e at h
  unfold signedEdit at h
  split at h
  · cases h
    have hslice := he.2.2.2.1
    simp only [enc32, le_length] at hslice
    refine ⟨he.2.1,?_⟩
    rw [hslice]
    exact hd
  · cases h

theorem arm_call_after_edit {s : Site} {insn word : Nat} {bs out : Bytes}
    (hi : insn < 4294967296) (h : armWord 283 s insn = .ok word)
    (hwrite : Edit.apply ⟨s.offset, le word 4⟩ bs = .ok out) :
    out.length = bs.length ∧
    unsigned64 ((s.place : Int) + decode26 (unLE ((out.drop s.offset).take 4))) =
      unsigned64 ((s.branch : Int) + s.addend) := by
  have he := Edit.applied hwrite
  have hslice := he.2.2.2.1
  simp only [le_length] at hslice
  have hop := (patch26_sound (insn := insn) (d := s.delta s.branch) h).1
  have hw : word < 256^4 := by
    change word < 4294967296
    omega
  refine ⟨he.2.1,?_⟩
  rw [hslice, read_le _ _ hw]
  exact branch26_destination h

/-- The static linker cannot use an unwind record to retain an otherwise
dead function. This consequence uses actual graph closure, not the order
of the worklist. -/
theorem gc_predecessor (ps : Products) (syms : Symbols)
    (roots : List Id) (rounds : Nat) {i : Id}
    (hi : i ∈ saturate (gcEdges ps syms) roots rounds) (hn : i ∉ roots) :
    ∃ j s, getSection ps j = some s ∧ s.kind ≠ .ehFrame ∧
      Reach (gcEdges ps syms) roots j ∧ i ∈ gcEdges ps syms j := by
  have hr := reaches (gcEdges ps syms) roots rounds hi
  cases hr with
  | root h => exact False.elim (hn h)
  | follow r edge =>
    rename_i j
    cases hs : getSection ps j with
    | none =>
      have hempty : gcEdges ps syms j = [] := by
        unfold gcEdges
        rw [hs]
        cases ps[j.cgu]? <;> rfl
      rw [hempty] at edge
      contradiction
    | some s =>
      refine ⟨j,s,hs,?_,r,edge⟩
      intro h
      rw [unwind_no_forward_edge ps syms j hs h] at edge
      contradiction

end Flurry.Neo.Hydrate
