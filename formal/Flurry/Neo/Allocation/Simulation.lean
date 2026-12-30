import Flurry.Neo.Core
import Flurry.Neo.Allocation.Graph

/-! Forward and backward simulation over every finite path, including arbitrary
    repetitions of loop headers. A paired file is a product of logical and
    physical register files. Each run observes only one projection. The other
    projection is ghost state updated with the same chosen outputs.

    The instruction relation can inspect an instruction and its operand
    values, a memory/control state and an outgoing successor occurrence.
    It cannot directly inspect the ghost file. It may emit events, trap in
    its own control state, or permit multiple results. -/
namespace Flurry.Neo.Allocation
open Mach

inductive Side where
  | logical
  | allocated

def Side.observe {α} (side : Side) (t : Transfer) (s : File α) : List α :=
  match side with
  | .logical => t.vread s
  | .allocated => t.pread s

abbrev Execute (α σ : Type) :=
  Action → List α → σ → Trace → Results α → σ → Prop

/-- A caller of the allocation theorem can choose a machine-state relation
    where successor slots must match the branch taken in σ. -/
inductive Walk {α σ : Type} (f : Func) (cfg : Config) (run : Execute α σ)
    (side : Side) : Point → File α → σ → Trace → Point → File α → σ → Prop where
  | stop (p s w) : Walk f cfg run side p s w [] p s w
  | next {a : Arc} {s w tr r w' rest p finalS finalW}
      (ha : a ∈ arcs f cfg)
      (exec : run a.action (side.observe a.plan s) w tr r w')
      (tail : Walk f cfg run side a.dst (a.plan.exec s r) w' rest p finalS finalW) :
      Walk f cfg run side a.src s w (tr ++ rest) p finalS finalW

/-- A semantic obligation on instructions marked rematerializable.
    An arbitrary allocator hint alone never discharges this obligation. -/
def MaterialSound {α σ : Type} (f : Func) (cfg : Config) (cert : Certificate)
    (run : Execute α σ) : Prop :=
  ∀ a ∈ arcs f cfg, ∀ s w tr r w', Models s (factsAt cert a.src) →
    run a.action (a.plan.vread s) w tr r w' → r.Valid s a.plan

variable {f : Func} {cfg : Config} {cert : Certificate}
  {α σ : Type} {run : Execute α σ} {p q : Point} {s t : File α} {w z : σ} {tr : Trace}

theorem no_material_sound (h : ∀ a ∈ arcs f cfg, a.plan.material = []) :
    MaterialSound f cfg cert run := by
  intro a ha _ _ _ _ _ _ _ v k hv
  rw [h a ha] at hv
  exact (List.not_mem_nil hv).elim

theorem walk_simulation (ok : validate f cfg cert = true)
    (remat : MaterialSound f cfg cert run) (src dst : Side)
    (path : Walk f cfg run src p s w tr q t z)
    (start : Models s (factsAt cert p)) :
    Walk f cfg run dst p s w tr q t z ∧ Models t (factsAt cert q) := by
  induction path with
  | stop => exact ⟨.stop _ _ _, start⟩
  | @next a s w tr r w' rest last out world ha op _ ih =>
    have check := validated_arc ok ha
    unfold Arc.ok at check
    have input := Transfer.reads start check
    have agree : ∀ side : Side, side.observe a.plan s = a.plan.vread s := by
      intro side
      cases side with
      | logical => rfl
      | allocated => exact input.symm
    rw [agree src] at op
    have valid := remat a ha s w tr r w' start op
    have inv := (validated_step ok ha start valid).2.1
    obtain ⟨nextPath, finalInv⟩ := ih inv
    rw [← agree dst] at op
    exact ⟨.next ha op nextPath, finalInv⟩

theorem allocation_equivalence (ok : validate f cfg cert = true)
    (remat : MaterialSound f cfg cert run) (start : Models s (entryFacts f)) :
    Walk f cfg run .logical (entryPoint f) s w tr q t z ↔
    Walk f cfg run .allocated (entryPoint f) s w tr q t z := by
  constructor
  · intro h
    exact (walk_simulation ok remat _ _ h (validated_entry ok start)).1
  · intro h
    exact (walk_simulation ok remat _ _ h (validated_entry ok start)).1

theorem Walk.entry_fixed {side : Side} (path : Walk f cfg run side p s w tr q t z)
    (reg : Nat) : t (.entry reg) = s (.entry reg) := by
  induction path with
  | stop => rfl
  | next _ _ _ ih => exact ih.trans (Transfer.entry_fixed _ _ _ _)

theorem restored_at_exit (ok : validate f cfg cert = true)
    (remat : MaterialSound f cfg cert run) (start : Models s (entryFacts f))
    (path : Walk f cfg run .allocated (entryPoint f) s w tr q t z)
    (enabled : enforceSaves f cfg = true) (exit : q ∈ exits f)
    {reg : Nat} (saved : reg ∈ calleeRegs f) :
    t (.loc (.reg reg)) = s (.loc (.reg reg)) := by
  have last := (walk_simulation ok remat .allocated .logical path (validated_entry ok start)).2
  have initial : s (.loc (.reg reg)) = s (.entry reg) := by
    apply start
    exact List.mem_append.mpr (.inr (List.mem_map.mpr ⟨reg, saved, rfl⟩))
  exact (validated_return ok enabled exit last saved).trans
    ((path.entry_fixed reg).trans initial.symm)

/-- A direct embedding of the Mach model's register files. None is an
    uninitialized word, distinct from zero. Literal/recipe evaluation and
    the callee snapshot are supplied by the target implementation. -/
def paired (vr : RegFile) (pr : PhysFile) (saved lit : Nat → Option Nat) :
    File (Option Nat)
  | .v v => vr v
  | .loc l => pr l
  | .entry p => saved p
  | .token k => lit k

theorem material_absent_on_edge (f : Func) (p : Point) (slot : Nat) (e : Edge)
    (s : File α) (r : Results α) : r.Valid s (edgeArc f p slot e).plan := by
  intro _ _ h
  simp [edgeArc] at h

end Flurry.Neo.Allocation
