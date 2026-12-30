import Flurry.Neo.ABI.Layout
import Flurry.Neo.Core

/-!
`flow_ir/src/native_lower{,_state,_calls}.fl`. A row uses its published
*concrete term* order, including instantiated arguments. Digest ordering in
`pool/src/abi.fl` concerns canonical identity, not the run-time tag.
-/
namespace Flurry.Neo.ABI

inductive ReturnKind where
  | scalar | pair16 | sret | gprs | hfa
  deriving DecidableEq, Repr

def ReturnKind.code : ReturnKind → Nat
  | .scalar => 0
  | .pair16 => 1
  | .sret => 2
  | .gprs => 3
  | .hfa => 4

def ReturnKind.decode : Nat → Option ReturnKind
  | 0 => some .scalar
  | 1 => some .pair16
  | 2 => some .sret
  | 3 => some .gprs
  | 4 => some .hfa
  | _ => none

theorem ReturnKind.inverse (k : ReturnKind) : decode k.code = some k := by cases k <;> rfl

structure ReturnDesc where
  kind : ReturnKind
  bytes : Nat
  deriving DecidableEq, Repr

def nativeReturn (size : Nat) : ReturnDesc :=
  if size ≤ 8 then ⟨.scalar, size⟩ else if size ≤ 16 then ⟨.pair16, 16⟩ else ⟨.sret, size⟩

/-- The model takes size zero to mean ZST. Missing or oversized layouts
fall back to one word, matching layout_type_size_bytes. -/
def layoutWidth : Option Layout → Nat
  | none => 8
  | some l => if l.size = 0 then 0 else if l.size ≥ 2^32 then 8 else l.size

structure ErrorRow where
  ok : Layout
  labels : List (Nat × Layout)
  deriving DecidableEq, Repr

def ErrorRow.ids (r : ErrorRow) : List Nat := r.labels.map Prod.fst

def ErrorRow.tag (r : ErrorRow) (term : Nat) : Option Nat :=
  (r.ids.idxOf? term).map Nat.succ

def ErrorRow.payloadSize (r : ErrorRow) : Nat :=
  r.labels.foldl (fun sz e => max sz (layoutWidth (some e.2))) (layoutWidth (some r.ok))

def ErrorRow.stored (r : ErrorRow) : Option Layout :=
  sumLayout (r.ok :: r.labels.map Prod.snd)

def rowReturn (width : Nat) : ReturnDesc :=
  if width ≤ 8 then ⟨.pair16, 16⟩ else ⟨.sret, 8 + roundUp width 8⟩

/-- An empty error row has no tag at all. -/
def effectiveReturn (r : ErrorRow) : ReturnDesc :=
  if r.labels.isEmpty then nativeReturn (layoutWidth (some r.ok)) else rowReturn r.payloadSize

theorem rowReturn_fits (w : Nat) : 8 + w ≤ (rowReturn w).bytes := by
  have h := le_roundUp w 8
  unfold rowReturn
  split <;> dsimp only <;> omega

theorem rowReturn_aligned (w : Nat) : (rowReturn w).bytes % 8 = 0 := by
  unfold rowReturn
  split
  · rfl
  · change (8 + roundUp w 8) % 8 = 0
    rw [Nat.add_mod, roundUp_aligned _ _ (by decide)] <;> rfl

theorem rowReturn_kind (w : Nat) :
    (rowReturn w).kind = .pair16 ∨ (rowReturn w).kind = .sret := by
  unfold rowReturn
  split
  · exact Or.inl rfl
  · exact Or.inr rfl

theorem ErrorRow.tag_exact {r : ErrorRow} {term tag : Nat} (h : r.tag term = some tag) :
    0 < tag ∧ r.ids[tag - 1]? = some term := by
  unfold ErrorRow.tag at h
  cases he : r.ids.idxOf? term with
  | none => rw [he] at h; contradiction
  | some i =>
    rw [he] at h
    change some (Nat.succ i) = some tag at h
    cases h
    obtain ⟨hi, eq, _⟩ := List.idxOf?_eq_some_iff.mp he
    exact ⟨Nat.succ_pos i, List.getElem?_eq_some_iff.mpr ⟨hi, eq⟩⟩

theorem ErrorRow.tag_injective {r : ErrorRow} {a b t : Nat}
    (ha : r.tag a = some t) (hb : r.tag b = some t) : a = b :=
  Option.some.inj ((tag_exact ha).2.symm.trans (tag_exact hb).2)

theorem ErrorRow.tag_present {r : ErrorRow} {x : Nat} (h : x ∈ r.ids) :
    ∃ n, r.tag x = some n := by
  cases he : r.ids.idxOf? x with
  | none => exact (List.idxOf?_eq_none_iff.mp he h).elim
  | some n => exact ⟨n + 1, by simp [tag, he]⟩

def ErrorRow.sameMap (src dst : ErrorRow) : Bool :=
  src.ids.zipIdx.all fun item => decide (dst.tag item.1 = some (item.2 + 1))

/-- Partial because the default switch arm traps for absent labels.
`includeOk` distinguishes coercion from the error-propagation path. -/
def retag (src dst : ErrorRow) (includeOk : Bool) : Nat → Option Nat
  | 0 => if includeOk then some 0 else none
  | i + 1 => src.ids[i]?.bind dst.tag

theorem retag_exact {src dst : ErrorRow} {term t : Nat} (ok : Bool)
    (h : src.tag term = some t) : retag src dst ok t = dst.tag term := by
  obtain ⟨pos, eq⟩ := ErrorRow.tag_exact h
  cases t with
  | zero => omega
  | succ i =>
    change src.ids[i]? = some term at eq
    rw [retag, eq] <;> rfl

/-- A zero-copy coercion can reuse all source tags, even when the destination
has additional labels. Capacity of the destination remains a separate issue. -/
theorem retag_same_map {src dst : ErrorRow} {term t : Nat} (ok : Bool)
    (same : src.sameMap dst = true) (h : src.tag term = some t) :
    retag src dst ok t = some t := by
  rw [retag_exact ok h]
  obtain ⟨pos, eq⟩ := ErrorRow.tag_exact h
  have member : (term, t - 1) ∈ src.ids.zipIdx :=
    List.mk_mem_zipIdx_iff_getElem?.mpr eq
  unfold ErrorRow.sameMap at same
  have tag : dst.tag term = some (t - 1 + 1) :=
    of_decide_eq_true (List.all_eq_true.mp same _ member)
  rw [show t - 1 + 1 = t by omega] at tag
  exact tag

theorem retag_composes {a b c : ErrorRow} {term t : Nat}
    (ok : Bool) (ha : a.tag term = some t) (hb : term ∈ b.ids) :
    (retag a b ok t).bind (retag b c ok) = retag a c ok t := by
  obtain ⟨n, hn⟩ := ErrorRow.tag_present hb
  rw [retag_exact ok ha, retag_exact ok ha, hn]
  exact retag_exact ok hn

theorem retag_missing {a b : ErrorRow} {term t : Nat} (ok : Bool)
    (ha : a.tag term = some t) (hb : term ∉ b.ids) :
    retag a b ok t = none := by
  rw [retag_exact ok ha]
  simp [ErrorRow.tag, List.idxOf?_eq_none_iff.mpr hb]

def retagExit (src dst : ErrorRow) (target : Nat) : Exit → Exit
  | .error _ tag payload =>
    match retag src dst false tag with
    | some newTag => .error target newTag payload
    | none => .trapped .abort
  | other => other

theorem retag_exit_payload {src dst : ErrorRow} {term t u : Nat}
    (s d : Nat) (v : Value) (h : src.tag term = some t) (h' : dst.tag term = some u) :
    retagExit src dst d (.error s t v) = .error d u v := by
  simp [retagExit, retag_exact false h, h']

structure RowFormat where
  tagWidth : Nat
  payloadOffset : Nat
  payloadWidth : Nat
  size : Nat
  deriving DecidableEq, Repr

def transportFormat (w : Nat) : RowFormat := ⟨8, 8, w, (rowReturn w).bytes⟩

def storageFormat (r : ErrorRow) : Option RowFormat := do
  let l ← r.stored
  let off ← l.payload
  return ⟨tagBytes (r.labels.length + 1), off, r.payloadSize, l.size⟩

def RowFormat.Fits (fmt : RowFormat) : Prop :=
  fmt.tagWidth ≤ fmt.payloadOffset ∧ fmt.payloadOffset + fmt.payloadWidth ≤ fmt.size

theorem transport_fits (w : Nat) : (transportFormat w).Fits :=
  ⟨Nat.le_refl 8, rowReturn_fits w⟩

/-- Read only the payload-width bytes. The separate `load_stored_row`
zero store for a short return initializes the unused upper part of a word. -/
def readParts (fmt : RowFormat) (m : Memory) (p : Ptr) : Option (Nat × Nat) := do
  let tag ← m.read p fmt.tagWidth 1
  if fmt.payloadWidth = 0 then return (tag, 0)
  let payload ← m.read (p.advance fmt.payloadOffset) fmt.payloadWidth 1
  return (tag, payload)

def writeParts (fmt : RowFormat) (m : Memory) (p : Ptr)
    (tag : Nat) (data : Memory.Bytes) : Option Memory := do
  let mid ← m.write p fmt.tagWidth 1 tag
  if fmt.payloadWidth = 0 then return mid
  mid.storeBytes (p.advance fmt.payloadOffset) fmt.payloadWidth 1 data

/-- The payload store cannot clobber the tag and retains byte provenance.
A read of uninitialized raw payload bytes is not licensed by this lemma. -/
theorem read_after_write_parts {fmt : RowFormat} {m out : Memory} {p : Ptr} {t v : Nat}
    {data : Memory.Bytes} (fits : fmt.Fits) (tagFits : t < 256 ^ fmt.tagWidth)
    (hw : writeParts fmt m p t data = some out)
    (hd : Memory.decode data fmt.payloadWidth = some v) :
    readParts fmt out p = some (t, v) := by
  unfold writeParts at hw
  cases h : m.write p fmt.tagWidth 1 t with
  | none => rw [h] at hw; contradiction
  | some mid =>
    have ht := Memory.read_write h
    rw [Nat.mod_eq_of_lt tagFits] at ht
    rw [h] at hw
    by_cases hz : fmt.payloadWidth = 0
    · simp [hz] at hw
      subst out
      rw [hz] at hd
      have hv : (0 : Nat) = v := Option.some.inj hd
      subst v
      simp [readParts, hz, ht]
    · have store : mid.storeBytes (p.advance fmt.payloadOffset) fmt.payloadWidth 1 data =
          some out := by simpa [hz] using hw
      have value := Memory.read_storeBytes store
      rw [hd] at value
      have still : out.read p fmt.tagWidth 1 = some t := by
        obtain ⟨_, rfl⟩ := Memory.stored store
        rw [Memory.read_patch_disjoint mid (p.advance fmt.payloadOffset) p
          fmt.payloadWidth fmt.tagWidth 1 data
          (Or.inr (Or.inr (Nat.add_le_add_left fits.1 p.offset)))]
        exact ht
      simp [readParts, hz, still, value]

def transferRow (src dst : RowFormat) (m : Memory) (p q : Ptr) : Option Memory := do
  let (t, _) ← readParts src m p
  if src.payloadWidth = dst.payloadWidth ∧ t < 256 ^ dst.tagWidth then
    let data := Memory.window (m.slots p.storage).bytes (p.offset + src.payloadOffset)
    writeParts dst m q t data
  else none

/-- Nonvolatile transport for an initialized pod payload. Both source ranges
are observed before writing the destination, including an aliasing destination. -/
theorem transfer_payload {src dst : RowFormat} {m out : Memory} {p q : Ptr} {t v : Nat}
    (fits : dst.Fits) (w : src.payloadWidth = dst.payloadWidth)
    (representable : t < 256 ^ dst.tagWidth) (hr : readParts src m p = some (t, v))
    (hd : Memory.decode (Memory.window (m.slots p.storage).bytes
      (p.offset + src.payloadOffset)) src.payloadWidth = some v)
    (hmove : transferRow src dst m p q = some out) :
    readParts dst out q = some (t, v) := by
  rw [w] at hd
  refine read_after_write_parts (m := m) fits representable ?_ hd
  simpa [transferRow, w, hr, representable] using hmove

/-- Addressable-to-private direction including the short-payload zero fill.
The backing bytes are snapshotted before publication. The proof domain here
is ordinary memory. Observable volatile operations need separate traces. -/
def loadStoredRow (r : ErrorRow) (m : Memory) (base slot : Ptr) : Option Memory := do
  let fmt ← storageFormat r
  let (t, _) ← readParts fmt m base
  let data := Memory.window (m.slots base.storage).bytes (base.offset + fmt.payloadOffset)
  let mid ← m.write slot 8 1 t
  let init ← if fmt.payloadWidth < 8 then mid.write (slot.advance 8) 8 1 0 else some mid
  if fmt.payloadWidth = 0 then return init
  init.storeBytes (slot.advance 8) fmt.payloadWidth 1 data

def storeRow (r : ErrorRow) (m : Memory) (slot base : Ptr) : Option Memory := do
  let fmt ← storageFormat r
  transferRow (transportFormat r.payloadSize) fmt m slot base

theorem short_zero_preserves_tag {m tagged zeroed : Memory} {p : Ptr} {t : Nat}
    (tag : m.write p 8 1 t = some tagged)
    (pad : tagged.write (p.advance 8) 8 1 0 = some zeroed) :
    zeroed.read p 8 1 = some (t % 256^8) ∧
    zeroed.read (p.advance 8) 8 1 = some 0 := by
  have sep : p.offset + 8 ≤ (p.advance 8).offset := Nat.le_refl _
  have eq : zeroed.read p 8 1 = tagged.read p 8 1 :=
    Memory.read_write_disjoint pad (Or.inr (Or.inr sep))
  exact ⟨eq.trans (Memory.read_write tag), Memory.read_write pad⟩

def wideRow : ErrorRow := ⟨Layout.bits 128, [(42, Layout.bits 8)]⟩

theorem wide_row_split :
    storageFormat wideRow = some ⟨1, 16, 16, 32⟩ ∧
    transportFormat wideRow.payloadSize = ⟨8, 8, 16, 24⟩ ∧
    effectiveReturn wideRow = ⟨.sret, 24⟩ := by
  decide

end Flurry.Neo.ABI
