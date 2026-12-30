import Flurry.Neo.Schedule.Dead

namespace Flurry.Neo.Schedule.Dead

open Mach

/-- Flag observation along a concrete path. An instruction that both
reads and writes the flags still observes the incoming value. -/
inductive Observes : List Inst → Prop where
  | head {i xs} (read : flagsUse i = true) : Observes (i :: xs)
  | tail {i xs} (kept : flagsDef i = false) (later : Observes xs) : Observes (i :: xs)

theorem flags_exact (xs : List Inst) :
    xs.foldr flagsBefore false = true ↔ Observes xs := by
  induction xs with
  | nil =>
    constructor
    · simp
    · intro h
      cases h
  | cons i xs ih =>
    change flagsBefore i (xs.foldr flagsBefore false) = true ↔ _
    constructor
    · intro h
      rcases Bool.or_eq_true_iff.mp h with read | kept
      · exact .head read
      · obtain ⟨ht, hd⟩ := Bool.and_eq_true_iff.mp kept
        exact .tail (by simpa using hd) (ih.mp ht)
    · intro h
      cases h with
      | head read => simp [flagsBefore, read]
      | tail kept later => simp [flagsBefore, kept, ih.mpr later]

theorem flags_monotone (xs : List Inst) {a b : Bool} (h : a = true → b = true) :
    xs.foldr flagsBefore a = true → xs.foldr flagsBefore b = true := by
  induction xs with
  | nil => exact h
  | cons i xs ih =>
    intro live
    rcases Bool.or_eq_true_iff.mp live with read | kept
    · exact Bool.or_eq_true_iff.mpr (Or.inl read)
    · obtain ⟨ht, hd⟩ := Bool.and_eq_true_iff.mp kept
      exact Bool.or_eq_true_iff.mpr (Or.inr (Bool.and_eq_true_iff.mpr ⟨ih ht, hd⟩))

/-- A path can stop at any block boundary. This lets the finite witness
stop immediately after the block containing the first relevant read, even
if the enclosing execution diverges. -/
inductive Path (f : Func) : Nat → List Inst → Prop where
  | stop (idx : Nat) : Path f idx []
  | step {idx : Nat} {b : Block} {e : Edge} {tail : List Inst}
      (fetch : f.blocks[idx]? = some b)
      (edge : e ∈ b.succs)
      (rest : Path f e.target tail) : Path f idx (b.insts ++ tail)
  | last {idx : Nat} {b : Block} (fetch : f.blocks[idx]? = some b) :
      Path f idx b.insts

/-- Soundness requires an upper bound on liveness, not a proof of the exact
iteration count of the producer. Taking `out` to be all true is safe but
can inhibit elimination. -/
def FlagSolution (f : Func) (out : Nat → Bool) : Prop :=
  ∀ (idx : Nat) (b : Block), f.blocks[idx]? = some b → ∀ e : Edge, e ∈ b.succs →
  ∀ target : Block, f.blocks[e.target]? = some target →
    flagsIn target (out e.target) = true → out idx = true

theorem path_live {f : Func} {out : Nat → Bool} (solution : FlagSolution f out)
    {idx : Nat} {xs : List Inst} (path : Path f idx xs)
    (live : xs.foldr flagsBefore false = true) :
    ∃ b, f.blocks[idx]? = some b ∧ flagsIn b (out idx) = true := by
  induction path with
  | stop => simp at live
  | @last idx b fetch =>
    exact ⟨b, fetch, flags_monotone b.insts (fun h => by contradiction) live⟩
  | @step idx b e tail fetch edge _ ih =>
    rw [List.foldr_append] at live
    refine ⟨b, fetch, flags_monotone b.insts ?_ live⟩
    intro later
    obtain ⟨target, ht, observed⟩ := ih later
    exact solution idx b fetch e edge target ht observed

theorem dead_out_excludes_observation {f : Func} {out : Nat → Bool}
    (solution : FlagSolution f out) {idx : Nat} {b : Block} {e : Edge}
    (fetch : f.blocks[idx]? = some b) (edge : e ∈ b.succs) (dead : out idx = false)
    {xs : List Inst} (path : Path f e.target xs) : ¬ Observes xs := by
  intro reads
  obtain ⟨t, ht, observed⟩ := path_live solution path ((flags_exact xs).mpr reads)
  have live := solution idx b fetch e edge t ht observed
  rw [dead] at live
  contradiction

def acceptsEdge (f : Func) (out : Nat → Bool) (idx : Nat) (e : Edge) : Bool :=
  match f.blocks[e.target]? with
  | none => false
  | some t => !flagsIn t (out e.target) || out idx

def acceptsBlock (f : Func) (out : Nat → Bool) (idx : Nat) : Bool :=
  match f.blocks[idx]? with
  | none => false
  | some b => b.succs.all (acceptsEdge f out idx)

def acceptsFlags (f : Func) (out : Nat → Bool) : Bool :=
  (List.range f.blocks.length).all (acceptsBlock f out)

theorem flags_certificate {f : Func} {out : Nat → Bool}
    (ok : acceptsFlags f out = true) : FlagSolution f out := by
  intro idx b fetch e edge target ht live
  have bound : idx < f.blocks.length := by
    apply Decidable.by_contra
    intro ge
    have miss : f.blocks[idx]? = none := List.getElem?_eq_none_iff.mpr (by omega)
    rw [miss] at fetch
    contradiction
  have block := List.all_eq_true.mp ok idx (List.mem_range.mpr bound)
  simp only [acceptsBlock, fetch] at block
  have good := List.all_eq_true.mp block e edge
  simpa [acceptsEdge, ht, live] using good

end Flurry.Neo.Schedule.Dead
