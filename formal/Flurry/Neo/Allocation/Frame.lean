import Flurry.Neo.Allocation.Constraints

/-! The allocation checker names distinct stack slots. The frame checker
    justifies that abstraction after spill coloring and hot slot packing.
    Its premises include a common time coordinate for the supplied lifetime
    intervals. It validates final offsets, independently of packing order. -/
namespace Flurry.Neo.Allocation.Frame
open Mach

def positive (f : Func) : Bool := f.arch == .aarch64

def usedReg (f : Func) (p : Nat) : Bool :=
  f.assigned.any (fun l => l == some (.reg p)) ||
  f.edits.any (fun m => m.dst == .reg p) ||
  f.copies.any (fun m => m.dst == .reg p) ||
  f.blocks.any fun b => b.insts.any fun i => i.operands.any fun o =>
    (o.role == .fixed_def || o.role == .clobber_preg) && o.aux == p

def inferred (f : Func) : Nat :=
  ((calleeRegs f).filter (usedReg f)).foldl (fun n p =>
    n + (if p < 32 || positive f then 8 else 16)) 0

def explicitBytes (f : Func) : Nat :=
  f.slots.foldl (fun n d => n + (if d.kind == .callee_save then capacity d else 0)) 0

def implicitBytes (f : Func) : Nat := inferred f - explicitBytes f

def hasCalls (f : Func) : Bool :=
  f.blocks.any fun b => b.insts.any fun i => i.flags.isCall

def alignUp (n a : Nat) : Nat :=
  if n % a = 0 then n else n + (a - n % a)

theorem alignUp_ge (n a : Nat) : n ≤ alignUp n a := by
  unfold alignUp
  split <;> omega

/-- All signed displacement and stack adjustment checks use i32.MAX before
    narrowing to the target representation. -/
def extend (cursor size align : Nat) : Option Nat :=
  let stop := alignUp (cursor+size) align
  if align > 0 ∧ stop ≤ 0x7fffffff then some stop else none

theorem extend_bounds {cursor size align stop : Nat}
    (h : extend cursor size align = some stop) :
    cursor + size ≤ stop ∧ stop ≤ 0x7fffffff := by
  simp only [extend] at h
  split at h
  · rename_i hlim
    cases h
    exact ⟨alignUp_ge _ _, hlim.2⟩
  · contradiction

/-- Non-reused cursor step. A downward frame must align after adding size.
    A positive frame must align the start address first. -/
def placeNew (up : Bool) (cursor : Nat) (d : SpillSlot) : Option (Int × Nat) := do
  if up then
    let lo ← extend cursor 0 (alignment d)
    let hi ← extend lo (capacity d) 1
    return (Int.ofNat lo, hi)
  else
    let hi ← extend cursor (capacity d) (alignment d)
    return (-Int.ofNat hi, hi)

def frameAlignment (f : Func) : Nat :=
  f.slots.foldl (fun a d => max a (alignment d)) 16

structure Layout where
  fixed : Nat
  align : Nat
  realign : Nat
  adjustment : Nat
  total : Nat
  probe : Bool
  deriving Repr, DecidableEq

/-- Recompute the target frame contract given the final packing cursor.
    Realignment overhead is included in the bound, outside the fixed part. -/
def finish (f : Func) (cursor : Nat) : Layout :=
  let arm := positive f
  let a := frameAlignment f
  let active := hasCalls f || explicitBytes f > 0 || cursor > (if arm then 16 else 0)
  let aligned := alignUp cursor 16
  let fixed := if active then aligned + (if arm then 0 else 16) else 0
  let realign := if active && a > 16 then a - 16 + (if arm then 0 else 32) else 0
  let total := fixed + realign
  let sub := if arm then total else aligned - (explicitBytes f + implicitBytes f)
  { fixed, align := a, realign, adjustment := sub, total
    probe := sub ≥ 4096 || realign ≥ 4096 }

def reserved (f : Func) : Nat :=
  implicitBytes f +
    (if positive f then 16 + (if frameAlignment f > 16 then 8 else 0) else 0)

def low (f : Func) (l : Layout) : Int :=
  if positive f then Int.ofNat (reserved f) else -Int.ofNat (l.fixed - 16)

def high (f : Func) (l : Layout) : Int :=
  if positive f then Int.ofNat l.fixed else -Int.ofNat (reserved f)

def endByte (d : SpillSlot) : Int := d.offset + Int.ofNat (capacity d)

/-- A missing or empty interval pins the slot for the entire frame. -/
abbrev Colorable (d : SpillSlot) : Prop :=
  d.kind = .spill ∧ d.liveStart < d.liveEnd

def Live (d : SpillSlot) (tick : Nat) : Prop :=
  Colorable d → d.liveStart ≤ tick ∧ tick < d.liveEnd

abbrev SeparateTime (a b : SpillSlot) : Prop :=
  Colorable a ∧ Colorable b ∧ (a.liveEnd ≤ b.liveStart ∨ b.liveEnd ≤ a.liveStart)

abbrev SeparateBytes (a b : SpillSlot) : Prop :=
  endByte a ≤ b.offset ∨ endByte b ≤ a.offset

def fits (f : Func) (l : Layout) (d : SpillSlot) : Bool :=
  decide (0 < alignment d ∧ l.align % alignment d = 0 ∧
    d.offset % Int.ofNat (alignment d) = 0 ∧
    low f l ≤ d.offset ∧ endByte d ≤ high f l)

def compatible (a b : Nat × SpillSlot) : Bool :=
  decide (a.1 = b.1 ∨ SeparateBytes a.2 b.2 ∨ SeparateTime a.2 b.2)

def indexed (f : Func) : List (Nat × SpillSlot) :=
  f.slots.zipIdx.map Prod.swap

def check (f : Func) (cursor : Nat) (l : Layout) : Bool :=
  f.arch != .wasm32 &&
  decide (l = finish f cursor) &&
  decide (reserved f ≤ cursor ∧ cursor ≤ 0x7fffffff ∧
    l.total ≤ 0x7fffffff ∧ l.total ≤ f.budget.getD 0x7fffffff) &&
  decide (l.align ≥ 16 ∧ l.align &&& (l.align - 1) = 0 ∧ l.fixed % 16 = 0) &&
  f.slots.all (fits f l) &&
  (indexed f).all (fun a => (indexed f).all (compatible a))

theorem budget {f : Func} {cursor n : Nat} {l : Layout}
    (ok : check f cursor l = true) (h : f.budget = some n) :
    l.fixed + l.realign ≤ n := by
  simp only [check, Bool.and_eq_true, decide_eq_true_eq] at ok
  have bound := ok.1.1.1.2.2.2.2
  rw [h] at bound
  have eq := ok.1.1.1.1.2
  subst l
  exact bound

theorem probe_if_large {f : Func} {cursor : Nat} {l : Layout}
    (ok : check f cursor l = true) (large : l.adjustment ≥ 4096 ∨ l.realign ≥ 4096) :
    l.probe = true := by
  simp only [check, Bool.and_eq_true, decide_eq_true_eq] at ok
  have eq := ok.1.1.1.1.2
  subst l
  simpa only [finish, Bool.or_eq_true, decide_eq_true_eq] using large

theorem live_disjoint {a b : SpillSlot} {i j tick : Nat}
    (h : compatible (i,a) (j,b) = true)
    (hne : i ≠ j) (ha : Live a tick) (hb : Live b tick) :
    SeparateBytes a b := by
  unfold compatible at h
  rcases of_decide_eq_true h with eq | apart | ⟨ac,bc,order⟩
  · exact (hne eq).elim
  · exact apart
  · have h₁ := ha ac
    have h₂ := hb bc
    change a.liveEnd ≤ b.liveStart ∨ b.liveEnd ≤ a.liveStart at order
    omega

theorem check_disjoint {f : Func} {cursor : Nat} {l : Layout}
    (ok : check f cursor l = true) {a b : SpillSlot} {i j tick : Nat}
    (ia : (i,a) ∈ indexed f) (ib : (j,b) ∈ indexed f)
    (hne : i ≠ j) (ha : Live a tick) (hb : Live b tick) :
    SeparateBytes a b := by
  have pairs := (Bool.and_eq_true_iff.mp ok).2
  exact live_disjoint (List.all_eq_true.mp (List.all_eq_true.mp pairs _ ia) _ ib) hne ha hb

def ByteOf (d : SpillSlot) (addr : Int) : Prop :=
  d.offset ≤ addr ∧ addr < endByte d

theorem byte_range {f : Func} {cursor : Nat} {l : Layout}
    (ok : check f cursor l = true) {a : SpillSlot} {x : Int}
    (member : a ∈ f.slots) (hx : ByteOf a x) : low f l ≤ x ∧ x < high f l := by
  simp only [check, Bool.and_eq_true] at ok
  have cap := List.all_eq_true.mp ok.1.2 _ member
  unfold fits at cap
  obtain ⟨_, _, _, hlo, hhi⟩ := of_decide_eq_true cap
  exact ⟨Int.le_trans hlo hx.1, Int.lt_of_lt_of_le hx.2 hhi⟩

abbrev Bytes := Int → Fin 256

/-- Writes to a private spill interval update exactly the addressed bytes. -/
def spill (mem : Bytes) (d : SpillSlot) (payload : Nat → Fin 256) : Bytes :=
  fun x => if d.offset ≤ x ∧ x < endByte d then payload (x-d.offset).toNat else mem x

theorem reload_spill (mem : Bytes) (a : SpillSlot) (payload : Nat → Fin 256)
    {i : Nat} (hi : i < capacity a) :
    spill mem a payload (a.offset + Int.ofNat i) = payload i := by
  change spill mem a payload (a.offset + (i : Int)) = payload i
  have h : a.offset ≤ a.offset + (i : Int) ∧ a.offset + (i : Int) < endByte a := by
    change a.offset ≤ a.offset + (i : Int) ∧ a.offset + (i : Int) < a.offset + (capacity a : Int)
    omega
  unfold spill
  rw [ite_eq_left h]
  congr 1
  omega

theorem spill_preserves_live {f : Func} {cursor : Nat} {l : Layout}
    (ok : check f cursor l = true) {a b : SpillSlot} {i j tick : Nat}
    (ia : (i,a) ∈ indexed f) (ib : (j,b) ∈ indexed f) (hne : i ≠ j)
    (ha : Live a tick) (hb : Live b tick)
    (mem : Bytes) (payload : Nat → Fin 256) {x : Int} (hx : ByteOf b x) :
    spill mem a payload x = mem x := by
  have apart := check_disjoint ok ia ib hne ha hb
  unfold SeparateBytes at apart
  unfold ByteOf at hx
  unfold spill
  exact ite_eq_right (by omega)

end Flurry.Neo.Allocation.Frame
