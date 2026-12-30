import Flurry.Neo.Core

namespace Flurry.Neo.TPDE

/- mach_ir/src/tpde_core.fl, TpdeFrameAllocator. Offsets are relative to the
   established frame pointer. Nat and Int denote the mathematical quantities
   before narrowing to u32 and i32 in the code emitter. -/

def alignUp (n a : Nat) : Nat :=
  let k := max a 1
  if n % k = 0 then n else n + (k - n % k)

theorem alignUp_ge (n a : Nat) : n ≤ alignUp n a := by
  simp only [alignUp]
  split <;> omega

theorem alignUp_multiple (n a : Nat) (ha : 0 < a) : alignUp n a % a = 0 := by
  have le : 1 ≤ a := ha
  have hr := Nat.mod_lt n ha
  simp only [alignUp, Nat.max_eq_left le]
  split
  · assumption
  · rw [Nat.add_mod, Nat.mod_eq_of_lt (show a - n % a < a by omega)]
    rw [show n % a + (a - n % a) = a by omega, Nat.mod_self]

def sizeOrWord (n : Nat) := if n = 0 then 8 else n

structure Interval where
  off : Int
  bytes : Nat
  deriving Repr, DecidableEq

def Interval.stop (i : Interval) : Int := i.off + i.bytes

def Interval.disjoint (i j : Interval) : Prop := i.stop ≤ j.off ∨ j.stop ≤ i.off

structure Frame where
  arch : Arch
  cursor : Nat
  spills : Nat := 0
  extra : List ((Nat × Nat) × Int) := []
  deriving Repr, DecidableEq

def Frame.start : Arch → Frame
  | .x86_64 => ⟨.x86_64, 0, 0, []⟩
  | .aarch64 => ⟨.aarch64, 16, 0, []⟩

def Frame.alloc (f : Frame) (size align : Nat) : Frame × Interval :=
  let sz := sizeOrWord size
  let al := sizeOrWord align
  match f.arch with
  | .x86_64 =>
      let endPos := alignUp (f.cursor + sz) al
      ({ f with cursor := endPos }, ⟨-(endPos : Int), sz⟩)
  | .aarch64 =>
      let base := alignUp f.cursor al
      ({ f with cursor := base + sz }, ⟨base, sz⟩)

/-- The valid range excludes the x29/x30 record. On x86 the record is at
    nonnegative addresses and all local slots are strictly below it. -/
def Frame.contains (f : Frame) (i : Interval) : Prop :=
  0 < i.bytes ∧ match f.arch with
    | .x86_64 => -(f.cursor : Int) ≤ i.off ∧ i.stop ≤ 0
    | .aarch64 => 16 ≤ i.off ∧ i.stop ≤ f.cursor

def Frame.valid (f : Frame) : Prop := f.arch = .aarch64 → 16 ≤ f.cursor

theorem Frame.alloc_spec (f : Frame) (n a : Nat) (hv : f.valid) :
    let p := f.alloc n a
    p.1.valid ∧ f.cursor < p.1.cursor ∧ p.1.contains p.2 ∧
    (∀ i, f.contains i → p.1.contains i ∧ i.disjoint p.2) := by
  have hs : 0 < sizeOrWord n := by unfold sizeOrWord; split <;> omega
  have hg := alignUp_ge (f.cursor + sizeOrWord n) (sizeOrWord a)
  have ha := alignUp_ge f.cursor (sizeOrWord a)
  cases h : f.arch <;>
    simp only [alloc, h, valid, contains, Interval.disjoint, Interval.stop]
  · refine ⟨by simp, by omega, ⟨hs, by omega, by omega⟩, ?_⟩
    intro i hi
    exact ⟨⟨hi.1, by omega, by omega⟩, Or.inr (by omega)⟩
  · have low := hv h
    refine ⟨fun _ => by omega, by omega, ⟨hs, by omega, by omega⟩, ?_⟩
    intro i hi
    exact ⟨⟨hi.1, by omega, by omega⟩, Or.inl (by omega)⟩

theorem Frame.two_allocations (f : Frame) (n a m b : Nat) (hv : f.valid) :
    (f.alloc n a).2.disjoint ((f.alloc n a).1.alloc m b).2 := by
  obtain ⟨h, _, first, _⟩ := f.alloc_spec n a hv
  exact (((f.alloc n a).1.alloc_spec m b h).2.2.2 _ first).2

/-- Never let the signed displacement or the u32 cursor wrap. -/
def Frame.reserve (f : Frame) (n a : Nat) : Option (Frame × Int) := do
  let (next, slot) := f.alloc n a
  guard (next.cursor < 2^31)
  return (next, slot.off)

def Frame.extraHome (f : Frame) (owner index : Nat) : Option (Frame × Int) := do
  let k := (owner, index)
  if let some off := f.extra.lookup k then return (f, off)
  let (f', off) ← f.reserve 8 8
  return ({ f' with extra := (k, off) :: f'.extra }, off)

theorem Frame.reuse_extra (f : Frame) (x y : Nat) (o : Int)
    (h : f.extra.lookup (x, y) = some o) : f.extraHome x y = some (f, o) := by
  simp [extraHome, h]

structure FinalFrame where
  total : Nat
  payload : Nat
  saved : Nat
  subImm : Nat
  probe : Bool
  deriving Repr, DecidableEq

/-- Counts here are physical registers. AArch64's driver doubles vecCount
    before calling finalize_frame, whose unit is a D register (8 B). It
    rounds the start of saves to 16 B and pads an odd GPR count before Qs. -/
def Frame.finish (f : Frame) (gpCount vecCount : Nat) (calls stackParams : Bool) : FinalFrame :=
  match f.arch with
  | .x86_64 =>
    let saved := 8 * gpCount + 16 * vecCount
    let payload := alignUp (f.cursor + saved) 16
    let subImm := payload - saved
    ⟨16 + payload, payload, saved, subImm, decide (4096 ≤ subImm)⟩
  | .aarch64 =>
    let pad := if vecCount > 0 ∧ gpCount % 2 ≠ 0 then 1 else 0
    let saved := 8 * (gpCount + pad) + 16 * vecCount
    let base := alignUp f.cursor 16
    let total := if base > 16 ∨ saved > 0 ∨ calls = true ∨ stackParams = true
                 then alignUp (base + saved) 16 else 0
    ⟨total, total - 16, saved, total, decide (4096 ≤ total)⟩

theorem Frame.final_alignment (f : Frame) (gp vec : Nat) (calls stack : Bool) :
    (f.finish gp vec calls stack).total % 16 = 0 := by
  cases h : f.arch <;> simp only [finish, h]
  · rw [Nat.add_mod, alignUp_multiple _ 16 (by decide)]
  · split <;> split
    all_goals first | rfl | exact alignUp_multiple _ 16 (by decide)

theorem Frame.saved_space (f : Frame) (gp vec : Nat) (calls stack : Bool)
    (used : (f.finish gp vec calls stack).total ≠ 0) :
    f.cursor + (f.finish gp vec calls stack).saved ≤ (f.finish gp vec calls stack).total := by
  cases h : f.arch <;> simp only [finish, h] at used ⊢
  · exact Nat.le_trans (alignUp_ge _ _) (Nat.le_add_left _ _)
  · generalize (if vec > 0 ∧ gp % 2 ≠ 0 then 1 else 0) = pad at used ⊢
    split
    · exact Nat.le_trans (Nat.add_le_add_right (alignUp_ge _ 16) _) (alignUp_ge _ 16)
    next hn => exact False.elim (used (ite_eq_right hn))

def FinalFrame.accepts (f : FinalFrame) (bound : Option Nat) : Bool :=
  decide (f.total < 2^32) && (bound.map (fun limit => decide (f.total ≤ limit))).getD true

theorem FinalFrame.certified (f : FinalFrame) (bound : Nat) (h : f.accepts (some bound) = true) :
    f.total ≤ bound := by
  simp [accepts] at h
  exact h.2

end Flurry.Neo.TPDE
