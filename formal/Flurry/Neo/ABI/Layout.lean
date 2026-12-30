import Std

/-!
Layout input is the instantiated, finite list of fields seen by
`compiler-neo/pool/src/layout.fl`. Type lookup, width queries (including
pattern representations) and recursive type cycle rejection precede this API.
Offsets for packed bits are in bits. All other offsets are in bytes.
-/
namespace Flurry.Neo.ABI

def roundUp (n a : Nat) : Nat := n + ((a - n % a) % a)

theorem le_roundUp (n a : Nat) : n ≤ roundUp n a := Nat.le_add_right _ _

theorem roundUp_aligned (n a : Nat) (ha : 0 < a) : roundUp n a % a = 0 := by
  have h := Nat.mod_lt n ha
  unfold roundUp
  rw [Nat.add_mod, Nat.mod_mod, Nat.add_mod_mod, Nat.add_sub_of_le (Nat.le_of_lt h),
    Nat.mod_self]

theorem roundUp_eq (n a : Nat) (h : n % a = 0) : roundUp n a = n := by
  simp [roundUp, h]

theorem roundUp_lt (n a : Nat) (ha : 0 < a) : roundUp n a < n + a :=
  Nat.add_lt_add_left (Nat.mod_lt _ ha) n

def validAlignment (a : Nat) : Bool :=
  decide (0 < a ∧ a ≤ 536870912 ∧ (a &&& (a - 1)) = 0)

inductive Niche where
  | absent
  | nonzero
  | boolean
  | discrete (bitOffset width sentinel : Nat)
  | custom
  deriving Repr, DecidableEq

structure Layout where
  size : Nat
  align : Nat
  niche : Niche := .absent
  fields : List Nat := []
  payload : Option Nat := none
  deriving Repr, DecidableEq

def Layout.checked (l : Layout) : Option Layout :=
  if l.size < 2^64 ∧ l.fields.length < 2^32 then some l else none

def Layout.zst : Layout := {size := 0, align := 1}

def Layout.ptr (fat : Bool) : Layout :=
  {size := if fat then 16 else 8, align := 8, niche := .nonzero}

def Layout.bits (width : Nat) : Layout :=
  let bytes := (width + 7) / 8
  let a := if bytes ≤ 1 then 1 else if bytes ≤ 2 then 2 else
    if bytes ≤ 4 then 4 else if bytes ≤ 8 then 8 else 16
  {size := roundUp bytes a, align := a}

/-- Neo host primitive TermId data codes. Extended integers use `bits`. -/
def Layout.primitive : Nat → Option Layout
  | 2 => some {size := 1, align := 1, niche := .boolean}
  | 3 | 16 | 21 | 28 => some {size := 4, align := 4}
  | 4 | 5 => some {size := 16, align := 8}
  | 8 | 9 | 10 => some .zst
  | 14 | 19 => some {size := 1, align := 1}
  | 15 | 20 | 26 | 27 => some {size := 2, align := 2}
  | 11 | 17 | 22 | 24 | 25 | 29 => some {size := 8, align := 8}
  | 18 | 23 => some {size := 16, align := 16}
  | _ => none

def Layout.arrayOf (elem : Layout) (len : Nat) : Option Layout :=
  Layout.checked {size := elem.size * len, align := elem.align}

def Layout.vectorOf (elem lanes : Nat) : Option Layout :=
  if elem ∈ [1, 2, 4, 8] ∧ lanes ∈ [2, 4, 8, 16, 32, 64] then
    some {size := elem * lanes, align := elem * lanes}
  else none

def tagBytes (count : Nat) : Nat :=
  if count ≤ 256 then 1 else if count ≤ 65536 then 2 else 4

def Layout.tagged (size align count : Nat) : Layout :=
  if count = 0 then .zst else
  let t := tagBytes count
  let a := max align t
  let start := roundUp t align
  {size := roundUp (start + size) a, align := a, payload := some start}

def Layout.optional (inner : Layout) : Option Layout :=
  match inner.niche with
  | .absent => (Layout.tagged inner.size inner.align 2).checked
  | _ => ({inner with niche := .absent} : Layout).checked

/-- Raising the outer alignment never moves the discriminant or payload. -/
def Layout.overalign (inner : Layout) (a : Nat) : Option Layout :=
  if !validAlignment a then none
  else if inner.align < a then
    Layout.checked {inner with align := a, size := roundUp inner.size a}
  else inner.checked

theorem Layout.tagged_capacity (s a n : Nat) (hn : n ≠ 0) :
    roundUp (tagBytes n) a + s ≤ (tagged s a n).size := by
  unfold tagged
  rw [ite_eq_right hn]
  exact le_roundUp _ _

theorem Layout.tagged_no_overlap (s a n : Nat) (hn : n ≠ 0) :
    (tagged s a n).payload = some (roundUp (tagBytes n) a) ∧
    tagBytes n ≤ roundUp (tagBytes n) a := by
  unfold tagged
  rw [ite_eq_right hn]
  exact ⟨rfl, le_roundUp _ _⟩

theorem Layout.optional_consumes (l : Layout) (h : l.niche ≠ .absent) :
    l.optional = Layout.checked {l with niche := .absent} := by
  unfold optional
  cases he : l.niche <;> first | rfl | exact (h he).elim

def packedOffsets (start : Nat) : List Nat → List Nat
  | [] => []
  | w :: rest => start :: packedOffsets (start + w) rest

def Layout.packedBits (widths : List Nat) : Option Layout :=
  if widths.sum < 2^32 then
    Layout.checked {Layout.bits widths.sum with fields := packedOffsets 0 widths}
  else none

theorem packedOffsets_length (ws : List Nat) (start : Nat) :
    (packedOffsets start ws).length = ws.length := by
  induction ws generalizing start with
  | nil => rfl
  | cons w ws ih => simp [packedOffsets, ih]

def Layout.projectNiche (l : Layout) (off : Nat) : Option Niche :=
  let base := off * 8
  if base ≥ 2^32 then none else
  match l.niche with
  | .boolean => some (.discrete base 8 2)
  | .nonzero =>
    if 0 < l.size ∧ l.size ≤ 8 then some (.discrete base (l.size * 8) 0) else none
  | .discrete b w s =>
    if base + b < 2^32 then some (.discrete (base + b) w s) else none
  | _ => none

structure Member where
  shape : Layout
  minimum : Nat := 1
  deriving DecidableEq, Repr

inductive ProductKind where
  | record
  | packedByte
  | sharedStorage
  deriving DecidableEq, Repr

def Member.alignment (m : Member) (k : ProductKind) : Nat :=
  max m.minimum (if k = .packedByte then 1 else m.shape.align)

def Member.start (m : Member) (k : ProductKind) (cursor : Nat) : Nat :=
  if k = .sharedStorage then 0 else roundUp cursor (m.alignment k)

def Member.finish (m : Member) (k : ProductKind) (cursor : Nat) : Nat :=
  max cursor (m.start k cursor + m.shape.size)

def offsets (k : ProductKind) (cursor : Nat) : List Member → List Nat
  | [] => []
  | m :: rest => m.start k cursor :: offsets k (m.finish k cursor) rest

def endOfFields (k : ProductKind) (cursor : Nat) : List Member → Nat
  | [] => cursor
  | m :: rest => endOfFields k (m.finish k cursor) rest

def firstSpare (k : ProductKind) (cursor : Nat) : List Member → Option Niche
  | [] => none
  | m :: rest =>
    match m.shape.projectNiche (m.start k cursor) with
    | some n => some n
    | none => firstSpare k (m.finish k cursor) rest

def productLayout (k : ProductKind) (ms : List Member)
    (propagate : Bool) (baseNiche : Niche := .absent) : Option Layout :=
  if ms.all (fun m => validAlignment m.minimum) then
    let a := ms.foldl (fun n m => max n (m.alignment k)) 1
    let n := if propagate && decide (k ≠ .sharedStorage) then
        (firstSpare k 0 ms).getD baseNiche else baseNiche
    Layout.checked {
      size := roundUp (endOfFields k 0 ms) a, align := a, niche := n,
      fields := offsets k 0 ms}
  else none

def sumLayout (cases : List Layout) (useSpare : Bool := false) : Option Layout :=
  let size := cases.foldl (fun n m => max n m.size) 0
  let a := cases.foldl (fun n m => max n m.align) 1
  let l := Layout.tagged size a cases.length
  if useSpare ∧ size = 0 ∧ 0 < cases.length ∧ cases.length < 256 then
    Layout.checked {l with niche := .discrete 0 8 cases.length}
  else l.checked

theorem offsets_length (k : ProductKind) (ms : List Member) (c : Nat) :
    (offsets k c ms).length = ms.length := by
  induction ms generalizing c with
  | nil => rfl
  | cons m ms ih => simp [offsets, ih]

theorem endOfFields_mono (k : ProductKind) (ms : List Member) (c : Nat) :
    c ≤ endOfFields k c ms := by
  induction ms generalizing c with
  | nil => exact Nat.le_refl _
  | cons m ms ih => exact Nat.le_trans (Nat.le_max_left _ _) (ih (m.finish k c))

theorem offsets_after (k : ProductKind) (hk : k ≠ .sharedStorage)
    (ms : List Member) (c off : Nat) (h : off ∈ offsets k c ms) : c ≤ off := by
  induction ms generalizing c with
  | nil => simp [offsets] at h
  | cons m ms ih =>
    rw [offsets, List.mem_cons] at h
    rcases h with rfl | h
    · unfold Member.start
      rw [ite_eq_right hk]
      exact le_roundUp _ _
    · exact Nat.le_trans (Nat.le_max_left _ _) (ih (m.finish k c) h)

/-- For ordinary and packed-byte records even an unaligned member cannot
overlap any later member. Shared storage intentionally lacks this property. -/
theorem fields_separated (k : ProductKind) (hk : k ≠ .sharedStorage)
    (m : Member) (ms : List Member) (c off : Nat)
    (h : off ∈ offsets k (m.finish k c) ms) :
    m.start k c + m.shape.size ≤ off :=
  Nat.le_trans (Nat.le_max_right _ _) (offsets_after k hk ms _ _ h)

theorem field_within_product (k : ProductKind) (m : Member)
    (ms : List Member) (c a : Nat) :
    m.start k c + m.shape.size ≤ roundUp (endOfFields k c (m :: ms)) a :=
  Nat.le_trans (Nat.le_max_right _ _)
    (Nat.le_trans (endOfFields_mono k ms (m.finish k c)) (le_roundUp _ _))

end Flurry.Neo.ABI
