import Flurry.Neo.TPDE.Frame

namespace Flurry.Neo.TPDE

/- The target-independent bank masks are represented extensionally. The
   iteration order of findFree is low bit first, including its preference
   for a previously used physical register over a fresh callee save. -/

inductive CallConv where
  | platform | fast | cold
  deriving DecidableEq, Repr

structure Config where
  arch : Arch
  cc : CallConv := .fast
  maxFrame : Option Nat := none
  deriving DecidableEq, Repr

def Config.paramRegs (c : Config) : List Nat :=
  match c.arch, c.cc with
  | .x86_64, .platform => [7, 6, 2, 1, 8, 9]
  | .x86_64, .fast => [7, 6, 2, 1, 8, 9, 10, 0]
  | .x86_64, .cold => [7, 6, 2]
  | .aarch64, .cold => [0, 1, 2, 3]
  | .aarch64, _ => [0, 1, 2, 3, 4, 5, 6, 7]

inductive RegBank where
  | gp | vec
  deriving DecidableEq, Repr

structure Masks where
  count : Nat
  allocable : Nat
  caller : Nat
  callee : Nat
  deriving Repr, DecidableEq

/-- X86 TPDE overrides the generic allocation mask. In particular r10 is
    usable, r11 is reserved and rsp/rbp are structurally excluded. AArch64
    uses RegTargetConfig directly, including in the cold path. -/
def Config.masks (c : Config) (kind : RegBank) : Masks :=
  match c.arch, kind with
  | .x86_64, .gp =>
    if c.cc = .cold then ⟨16, 0xf7cf, 0x0800, 0xf7ef⟩
    else ⟨16, 0xf7cf, 0x0fc7, 0xf028⟩
  | .x86_64, .vec => ⟨16, 0x3fff, 0xffff, 0⟩
  | .aarch64, .gp => ⟨32, 0x1ff8ffff, 0x0003ffff, 0x1ff80000⟩
  | .aarch64, .vec => ⟨32, 0x3fffffff, 0xffff00ff, 0x0000ff00⟩

def put {ι α : Type} [DecidableEq ι] (m : ι → α) (i : ι) (x : α) : ι → α :=
  fun j => if j = i then x else m j

@[simp] theorem put_here {ι α : Type} [DecidableEq ι] (m : ι → α) (i : ι) (x : α) :
    put m i x i = x := ite_eq_left rfl

theorem put_other {ι α : Type} [DecidableEq ι] (m : ι → α) (i j : ι) (x : α) (h : j ≠ i) :
    put m i x j = m j := ite_eq_right h

def pick (ok : Nat → Bool) : List Nat → Option Nat
  | [] => none
  | r :: rs => if ok r then some r else pick ok rs

theorem pick_ok {ok : Nat → Bool} {rs : List Nat} {r : Nat}
    (h : pick ok rs = some r) : ok r = true := by
  induction rs with
  | nil => contradiction
  | cons s ss ih =>
    simp only [pick] at h
    split at h
    · cases h; assumption
    · exact ih h

theorem pick_none {ok : Nat → Bool} {rs : List Nat} :
    pick ok rs = none ↔ ∀ r ∈ rs, ok r = false := by
  induction rs with
  | nil => simp [pick]
  | cons x xs ih =>
    cases h : ok x <;> simp [pick, h, ih]

structure Bank where
  masks : Masks
  owner : Nat → Option Nat := fun _ => none
  fixed : Nat → Bool := fun _ => false
  locked : Nat → Bool := fun _ => false
  used : Nat → Bool := fun _ => false
  cursor : Nat := 0

def Bank.available (b : Bank) (r : Nat) : Bool :=
  decide (r < b.masks.count) && b.masks.allocable.testBit r && !b.fixed r && !b.locked r

def Bank.free (b : Bank) (r : Nat) : Bool := b.available r && (b.owner r).isNone

def Bank.cheap (b : Bank) (r : Nat) : Bool :=
  b.free r && (b.masks.caller.testBit r || b.used r)

def Bank.indices (b : Bank) : List Nat := List.range b.masks.count

def Bank.findFree (b : Bank) : Option Nat :=
  match pick b.cheap b.indices with
  | some r => some r
  | none => pick b.free b.indices

def Bank.findPin (b : Bank) : Option Nat :=
  pick (fun r => b.free r && b.masks.callee.testBit r) b.indices

def Bank.clock (b : Bank) : Option Nat :=
  pick b.available (b.indices.map fun step => (b.cursor + step) % b.masks.count)

def Bank.select (b : Bank) : Option Nat :=
  match b.findFree with
  | some r => some r
  | none => b.clock

def Bank.mark (b : Bank) (r : Nat) : Bank :=
  { b with used := put b.used r true }

def Bank.advance (b : Bank) (r : Nat) : Bank :=
  if b.findFree.isSome then b.mark r
  else { b with cursor := (r + 1) % b.masks.count }

def Bank.lock (b : Bank) (r : Nat) : Bank :=
  { b.mark r with locked := put b.locked r true }

def Bank.unlock (b : Bank) (r : Nat) : Bank :=
  { b with locked := put b.locked r false }

def Bank.bind (b : Bank) (r slot : Nat) (pin : Bool) : Bank :=
  { b.mark r with owner := put b.owner r (some slot),
                  fixed := put b.fixed r (pin || b.fixed r) }

def Bank.unbind (b : Bank) (r : Nat) : Bank :=
  { b with owner := put b.owner r none, fixed := put b.fixed r false }

def Bank.releaseIfOwner (b : Bank) (r slot : Nat) : Bank :=
  if b.owner r = some slot then { b with owner := put b.owner r none } else b

def Bank.callerSpill (b : Bank) : List Nat :=
  b.indices.filter (fun r => b.masks.caller.testBit r && (b.owner r).isSome)

def Bank.boundarySpill (b : Bank) : List Nat :=
  b.indices.filter (fun r => (b.owner r).isSome && !b.fixed r && !b.locked r)

def Bank.saved (b : Bank) : List Nat :=
  b.indices.filter (fun r => b.masks.callee.testBit r && b.masks.allocable.testBit r && b.used r)

theorem Bank.selected_free {b : Bank} {r : Nat} (h : b.findFree = some r) :
    b.available r = true ∧ b.owner r = none := by
  unfold findFree at h
  have hf : b.free r = true := by
    split at h
    next k hcheap =>
      cases h
      have cheapOk := pick_ok hcheap
      simp only [cheap, Bool.and_eq_true] at cheapOk
      exact cheapOk.1
    next => exact pick_ok h
  simpa [free] using hf

theorem Bank.selected_safe {b : Bank} {r : Nat} (h : b.select = some r) :
    r < b.masks.count ∧ b.masks.allocable.testBit r = true ∧
    b.fixed r = false ∧ b.locked r = false := by
  have ha : b.available r = true := by
    unfold select at h
    split at h
    next k hf => cases h; exact (selected_free hf).1
    next => exact pick_ok h
  simpa [available, and_assoc] using ha

theorem Bank.cannot_evict_locked (b : Bank) (r : Nat) : (b.lock r).select ≠ some r := by
  intro h
  have bad := (selected_safe h).2.2.2
  simp [lock] at bad

theorem Bank.cannot_evict_pinned (b : Bank) (r slot : Nat) :
    (b.bind r slot true).select ≠ some r := by
  intro h
  have bad := (selected_safe h).2.2.1
  simp [bind] at bad

theorem Bank.release_reassigned (b : Bank) (r old newSlot : Nat) (h : old ≠ newSlot) :
    (b.bind r newSlot false).releaseIfOwner r old = b.bind r newSlot false := by
  simp [releaseIfOwner, bind, Ne.symm h]

theorem Bank.findPin_spec {b : Bank} {r : Nat} (h : b.findPin = some r) :
    b.free r = true ∧ b.masks.callee.testBit r = true := by
  unfold findPin at h
  simpa using pick_ok h

theorem Bank.callee_save_accounted (b : Bank) (r slot : Nat) (hf : b.findPin = some r) :
    r ∈ (b.bind r slot true).saved := by
  obtain ⟨fr, hc⟩ := findPin_spec hf
  simp only [free, available, Bool.and_eq_true, decide_eq_true_eq] at fr
  simp [saved, indices, bind, mark, hc, fr.1.1.1.1, fr.1.1.1.2]

theorem Bank.no_unlocked_free (b : Bank) (h : b.findFree = none) :
    ∀ r ∈ b.indices, b.free r = false := by
  unfold findFree at h
  split at h
  · contradiction
  · exact pick_none.mp h

end Flurry.Neo.TPDE
