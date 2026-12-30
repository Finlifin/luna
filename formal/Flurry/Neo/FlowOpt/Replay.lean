import Flurry.Neo.FlowOpt.Constants
import Flurry.Neo.Flow.Verify
import Flurry.Neo.Pipeline.Driver

/-!
The stage order is the order of calls in `driver/src/native_inline.fl`.
The evidence language is intentionally smaller than the optimizer: a proposal
must keep all regions and normalize to identical scheduled rows. The pass
label, profitability, a graph validity bit, and a rule digest never replace
a semantic check. This admits local scalar changes even across several phases.
Changes of control structure require separate transport of region boundaries.
-/
namespace Flurry.Neo.FlowOpt

open Flow

open Driver (Profile)

inductive Pass where
  | mem2reg | hoDosl | ifConvert | sccp | dce | aegraph | statewalk
  | tco | rotate | localCse | liveness | licm | pre | vectorize | unroll
  | slp | reduceStride | verify
  deriving Repr, DecidableEq

structure Decisions where
  profile : Profile
  arch : Arch
  widthBytes : Nat := 0
  sse2 : Bool := false
  avx2 : Bool := false
  avx512f : Bool := false
  neon : Bool := false
  rotated : Bool := false
  expanded : Bool := false
  finalRegions : Nat := 1
  deriving DecidableEq, Repr

def Decisions.withOptions (d : Decisions) (o : Driver.Options) : Decisions :=
  { d with profile := o.profile, arch := o.link.arch, avx2 := o.avx2 }

def Decisions.simd (d : Decisions) : Bool :=
  decide (16 ≤ d.widthBytes) &&
    match d.arch with
    | .x86_64 => d.sse2 || d.avx2 || d.avx512f
    | .aarch64 => d.neon

def preInline (p : Profile) (nodes scale : Nat) : List Pass :=
  if p == .debug then [] else
  [.mem2reg, .ifConvert] ++
  (if p == .maxOpt && decide (nodes ≤ 2048 * scale) then [.sccp] else []) ++ [.dce]

def late (d : Decisions) : List Pass :=
  [.rotate, .localCse, .sccp] ++
  (if d.rotated then [.dce] else []) ++
  [.liveness, .licm, .pre] ++
  (if d.simd then [.vectorize] else []) ++ [.unroll] ++
  (if d.expanded then [.sccp, .localCse] else []) ++
  (if d.simd then [.slp] else []) ++
  (if 1 < d.finalRegions then [.reduceStride] else []) ++ [.dce]

def midend (d : Decisions) : List Pass :=
  if d.profile == .debug then [] else
  [.mem2reg, .hoDosl, .ifConvert, .sccp, .dce,
   if d.profile == .o1 then .aegraph else .statewalk, .dce, .tco] ++
  (if d.profile == .maxOpt || d.profile == .safe then late d else []) ++
  [.verify]

theorem no_simd_stages (d : Decisions) (h : d.simd = false) :
    .vectorize ∉ late d ∧ .slp ∉ late d := by
  cases hr : d.rotated <;> cases he : d.expanded <;>
    by_cases hf : 1 < d.finalRegions <;> simp [late, hr, he, hf, h]

/-- A separate decision point for the inter-CGU caller scan. The first
empty leaf round opens wrappers. The eighth round permits them regardless. -/
structure Round where
  index : Nat := 0
  wrapperStart : Nat := 7
  deriving Repr, DecidableEq

def Round.allowsWrapper (r : Round) : Bool := decide (r.wrapperStart ≤ r.index)

def Round.next (r : Round) (changed : Bool) : Option Round :=
  if r.index + 1 ≥ 8 then none
  else if changed then some { r with index := r.index + 1 }
  else if r.allowsWrapper then none
  else some ⟨r.index + 1, r.index + 1⟩

theorem Round.bounded {r r' : Round} {changed : Bool} (h : r.next changed = some r') :
    r'.index = r.index + 1 ∧ r'.index < 8 := by
  unfold next at h
  split at h
  · contradiction
  · split at h
    · cases h
      exact ⟨rfl, Nat.lt_of_not_ge (by assumption)⟩
    · split at h
      · contradiction
      · cases h
        exact ⟨rfl, Nat.lt_of_not_ge (by assumption)⟩

theorem Round.empty_promotes {r r' : Round} (h : r.next false = some r') :
    r'.allowsWrapper = true := by
  unfold next at h
  split at h
  · contradiction
  · simp only [Bool.false_eq_true, ite_false] at h
    split at h
    · contradiction
    · cases h
      simp [allowsWrapper]

namespace Replay

open Constants

def sameRegion (a b : Graph) (i : Nat) : Bool :=
  match schedule a i, schedule b i with
  | some before, some after => decide (optimize clear before = optimize clear after)
  | _, _ => false

def accepts (a b : Graph) : Bool :=
  a.valid && b.valid &&
  decide ({ b with nodes := a.nodes, epoch := a.epoch } = a) &&
  decide (a.nodes.length = b.nodes.length) &&
  (List.range a.regions.length).all (sameRegion a b)

/-- Equality includes failure, all register bindings and the accumulated
trace, for every input and every interpretation of unfused barriers. -/
structure Preserved (a b : Graph) : Prop where
  regions : a.regions = b.regions
  valid : b.valid = true
  schedules : ∀ {σ : Type} (barrier : Barrier σ) (s : Frame σ) (id : Nat),
    id < a.regions.length → runRegion barrier b id s = runRegion barrier a id s

theorem Preserved.trans {a b c : Graph} (x : Preserved a b) (y : Preserved b c) :
    Preserved a c := by
  refine ⟨x.regions.trans y.regions, y.valid, ?_⟩
  intro σ barrier s id h
  rw [y.schedules barrier s id (by rw [← x.regions]; exact h), x.schedules barrier s id h]

theorem accepted {a b : Graph} (h : accepts a b = true) : Preserved a b := by
  simp only [accepts, Bool.and_eq_true, decide_eq_true_eq] at h
  have hrs := congrArg Graph.regions h.1.1.2.symm
  refine ⟨hrs, h.1.1.1.2, ?_⟩
  intro σ barrier s id hi
  have same := List.all_eq_true.mp h.2 id (List.mem_range.mpr hi)
  unfold runRegion
  cases x : schedule a id with
  | none => simp [sameRegion, x] at same
  | some src =>
    cases y : schedule b id with
    | none => simp [sameRegion, x, y] at same
    | some dst =>
      simp only [sameRegion, x, y, decide_eq_true_eq] at same
      have eq : run barrier dst s = run barrier src s := by
        rw [← optimize_sound barrier dst s (clear_sound _), ← same,
          optimize_sound barrier src s (clear_sound _)]
      exact congrArg some eq

structure Change where
  phase : Pass
  output : Graph
  deriving Repr, DecidableEq

/-- Check every transition, not just the initial and final graph.
A failed transaction returns no partially rewritten graph. -/
def replay : List Pass → List Change → Graph → Option Graph
  | [], [], g => if g.valid then some g else none
  | p :: ps, c :: cs, g =>
    if p = c.phase ∧ accepts g c.output = true then replay ps cs c.output
    else none
  | _, _, _ => none

theorem replay_sound (passes : List Pass) (changes : List Change) (a b : Graph)
    (ok : replay passes changes a = some b) :
    changes.map Change.phase = passes ∧ Preserved a b := by
  induction passes generalizing changes a with
  | nil =>
    cases changes with
    | cons => simp [replay] at ok
    | nil =>
      rw [replay] at ok
      split at ok
      · rename_i valid
        cases ok
        exact ⟨rfl, rfl, valid, fun _ _ _ _ => rfl⟩
      · contradiction
  | cons p ps ih =>
    cases changes with
    | nil => simp [replay] at ok
    | cons c cs =>
      rw [replay] at ok
      split at ok
      · rename_i check
        obtain ⟨phases, tail⟩ := ih cs c.output ok
        exact ⟨by simp only [List.map_cons, phases, check.1], (accepted check.2).trans tail⟩
      · contradiction

def applyPlan (d : Decisions) (changes : List Change) (g : Graph) : Graph :=
  (replay (midend d) changes g).getD g

theorem applyPlan_sound (d : Decisions) (changes : List Change) (g : Graph)
    (valid : g.valid = true) : Preserved g (applyPlan d changes g) := by
  unfold applyPlan
  cases h : replay (midend d) changes g with
  | none => exact ⟨rfl, valid, fun _ _ _ _ => rfl⟩
  | some out => exact (replay_sound _ _ _ _ h).2

end Replay
end Flurry.Neo.FlowOpt
