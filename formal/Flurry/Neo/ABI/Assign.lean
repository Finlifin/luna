import Flurry.Neo.ABI.Wire

/-! Target argument assigners. Unlike the static C classifier, the physical
methods receive a compact map from the caller and may use private or cold
register banks. Indirect caller copies have already become pointer arguments.
-/
namespace Flurry.Neo.ABI

structure ArmArg where
  fp : Option FPKind := none
  count : Nat := 1
  align : Nat := 8
  unnamed : Bool := false
  deriving Repr, DecidableEq

def ArmArg.bytes (a : ArmArg) : Nat :=
  max 1 (match a.fp with
    | some k => k.bytes * a.count
    | none => if a.count = 1 then min 8 a.align else 8 * a.count)

structure StackRequest where
  size : Nat
  align : Nat
  pack : Bool
  deriving Repr, DecidableEq

/-- During a register reservation the cursor is committed only after
checking all classes. Failure may saturate one bank on AArch64. -/
structure Reservation where
  gpEnd : Nat
  fpEnd : Nat
  direct : ParamMode
  closeGP : Bool
  closeFP : Bool
  forceStack : Bool
  fallback : StackRequest
  deriving Repr, DecidableEq

def Reservation.accepted (r : Reservation) (s : RegSpec) : Prop :=
  r.forceStack = false ∧ r.gpEnd ≤ s.gpArgs.length ∧ r.fpEnd ≤ s.fpArgs

instance (r : Reservation) (s : RegSpec) : Decidable (r.accepted s) := by
  unfold Reservation.accepted
  infer_instance

def commit (s : RegSpec) (c : Cursor) (r : Reservation) : Assignment :=
  if r.accepted s then
    ⟨r.direct, ⟨r.gpEnd, r.fpEnd, c.stack⟩⟩
  else
    let b := r.fallback
    let after := {c with gp := if r.closeGP then s.gpArgs.length else c.gp,
                         fp := if r.closeFP then s.fpArgs else c.fp}
    spill after b.size b.align b.pack (fun off => .stack off b.size b.align)

def armRequest (cc : Conv) (c : Cursor) (a : ArmArg) : Reservation :=
  let size := a.bytes
  let align := max a.align 1
  if a.unnamed && cc.regs.unnamedOnStack then
    ⟨c.gp, c.fp, .ignore, false, false, true, ⟨max size 8, max align 8, false⟩⟩
  else
    match a.fp with
    | some kind =>
      let need := min (max a.count 1) 4
      let pack := cc.regs.packedSubword && decide (need = 1)
      let k := FPKind.ofPacket kind.packet
      ⟨c.gp, c.fp + need, .fp k c.fp need, false, true, false, ⟨size, align, pack⟩⟩
    | none =>
      let need := min (max a.count 1) 2
      let first := if cc ≠ .darwin ∧ need = 2 ∧ 16 ≤ align ∧ c.gp % 2 ≠ 0
        then c.gp + 1 else c.gp
      let pack := cc.regs.packedSubword && decide (need = 1)
      ⟨first + need, c.fp, .gp first need, true, false, false, ⟨size, align, pack⟩⟩

def x86Request (c : Cursor) (a : SysvArg) : Reservation :=
  let word : StackRequest := ⟨8, 8, false⟩
  let pair : StackRequest := ⟨16, 8, false⟩
  match a with
  | .gp => ⟨c.gp + 1, c.fp, .gp c.gp 1, false, false, false, word⟩
  | .xmm => ⟨c.gp, c.fp + 1, .fp .f64 c.fp 1, false, false, false, word⟩
  | .pair ⟨true, true⟩ => ⟨c.gp, c.fp + 2, .fp .f64 c.fp 2, false, false, false, pair⟩
  | .pair ⟨false, false⟩ => ⟨c.gp + 2, c.fp, .gp c.gp 2, false, false, false, pair⟩
  | .pair m => ⟨c.gp + 1, c.fp + 1, .mixed m.lowFP c.gp c.fp, false, false, false, pair⟩

def armAssign (cc : Conv) (c : Cursor) (a : ArmArg) : Assignment :=
  commit cc.regs c (armRequest cc c a)

def x86Assign (cc : Conv) (c : Cursor) (a : SysvArg) : Assignment :=
  commit cc.regs c (x86Request c a)

def foldAssignments {α : Type} (step : Cursor → α → Assignment)
    (c : Cursor) : List α → List Assignment
  | [] => []
  | a :: args =>
    let selected := step c a
    selected :: foldAssignments step selected.next args

def Cursor.bounded (c : Cursor) (s : RegSpec) : Prop :=
  c.gp ≤ s.gpArgs.length ∧ c.fp ≤ s.fpArgs

def Cursor.precedes (c c' : Cursor) : Prop :=
  c.gp ≤ c'.gp ∧ c.fp ≤ c'.fp ∧ c.stack ≤ c'.stack

theorem commit_bounded {s : RegSpec} {c : Cursor} (hc : c.bounded s) (r : Reservation) :
    (commit s c r).next.bounded s := by
  unfold commit
  split
  · rename_i ok
    exact ok.2
  · unfold Cursor.bounded
    simp only [spill]
    constructor
    · split
      · exact Nat.le_refl _
      · exact hc.1
    · split
      · exact Nat.le_refl _
      · exact hc.2

theorem commit_monotone {s : RegSpec} {c : Cursor} (hc : c.bounded s) (r : Reservation)
    (gp : c.gp ≤ r.gpEnd) (fp : c.fp ≤ r.fpEnd) :
    c.precedes (commit s c r).next := by
  unfold commit
  split
  · exact ⟨gp, fp, Nat.le_refl _⟩
  · have low := (stackSlot_valid c.stack r.fallback.size r.fallback.align r.fallback.pack).1
    unfold Cursor.precedes
    simp only [spill]
    refine ⟨?_, ?_, Nat.le_trans low (Nat.le_add_right _ _)⟩
    · split
      · exact hc.1
      · exact Nat.le_refl _
    · split
      · exact hc.2
      · exact Nat.le_refl _

theorem x86_monotone {cc : Conv} {c : Cursor} (hc : c.bounded cc.regs) (a : SysvArg) :
    c.precedes (x86Assign cc c a).next := by
  refine commit_monotone hc (x86Request c a) ?_ ?_
  all_goals
    cases a with
    | gp | xmm => simp [x86Request]
    | pair x =>
      obtain ⟨lo, hi⟩ := x
      cases lo <;> cases hi <;> simp [x86Request]

theorem arm_monotone {cc : Conv} {c : Cursor} (hc : c.bounded cc.regs) (a : ArmArg) :
    c.precedes (armAssign cc c a).next := by
  have h : c.gp ≤ (armRequest cc c a).gpEnd ∧ c.fp ≤ (armRequest cc c a).fpEnd := by
    unfold armRequest
    dsimp only
    split
    · exact ⟨Nat.le_refl _, Nat.le_refl _⟩
    · split
      · exact ⟨Nat.le_refl _, Nat.le_add_right _ _⟩
      · refine ⟨?_, Nat.le_refl _⟩
        dsimp only
        split <;> omega
  exact commit_monotone hc (armRequest cc c a) h.1 h.2

theorem x86_no_partial_pair (cc : Conv) (c : Cursor) (m : PairMask)
    (spillAll : ¬(x86Request c (.pair m)).accepted cc.regs) :
    let a := x86Assign cc c (.pair m)
    a.next.gp = c.gp ∧ a.next.fp = c.fp ∧
    a.mode = .stack (roundUp c.stack 8) 16 8 := by
  unfold x86Assign commit
  rw [ite_eq_right spillAll]
  obtain ⟨lo, hi⟩ := m
  cases lo <;> cases hi <;> exact ⟨rfl, rfl, rfl⟩

theorem foldAssignments_bounded {α : Type} (s : RegSpec)
    (step : Cursor → α → Assignment)
    (preserve : ∀ {c}, Cursor.bounded c s → ∀ a, (step c a).next.bounded s)
    {c : Cursor} (hc : c.bounded s) (args : List α) (a : Assignment)
    (ha : a ∈ foldAssignments step c args) : a.next.bounded s := by
  induction args generalizing c with
  | nil => simp [foldAssignments] at ha
  | cons x xs ih =>
    rw [foldAssignments, List.mem_cons] at ha
    rcases ha with rfl | later
    · exact preserve hc x
    · exact ih (preserve hc x) later

theorem arm_all_bounded (cc : Conv) (args : List ArmArg)
    (a : Assignment) (ha : a ∈ foldAssignments (armAssign cc) {} args) :
    a.next.bounded cc.regs :=
  foldAssignments_bounded cc.regs (armAssign cc)
    (fun {c} hc x => commit_bounded hc (armRequest cc c x))
    (c := {}) ⟨Nat.zero_le _, Nat.zero_le _⟩ args a ha

theorem x86_all_bounded (cc : Conv) (args : List SysvArg)
    (a : Assignment) (ha : a ∈ foldAssignments (x86Assign cc) {} args) :
    a.next.bounded cc.regs :=
  foldAssignments_bounded cc.regs (x86Assign cc)
    (fun {c} hc x => commit_bounded hc (x86Request c x))
    (c := {}) ⟨Nat.zero_le _, Nat.zero_le _⟩ args a ha

theorem arm_aligned_pair :
    (armAssign .aapcs64 {gp := 1} {count := 2, align := 16}).mode = .gp 2 2 ∧
    (armAssign .darwin {gp := 1} {count := 2, align := 16}).mode = .gp 1 2 := by
  decide

theorem arm_saturate_example :
    let c := (armAssign .aapcs64 {fp := 7} {fp := some .f32, count := 2, align := 4}).next
    c.fp = 8 ∧ (armAssign .aapcs64 c {fp := some .f32, align := 4}).mode = .stack 8 4 4 := by
  decide

end Flurry.Neo.ABI
