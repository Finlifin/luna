import Flurry.Neo.Pipeline.RecordedMach

/-! The two Flow observations bracket the entire middle end. No intermediate
graph is inferred from an optimizer's name. -/
namespace Flurry.Neo.Recorded
open Pipeline Machine
open Pipeline.Identity (input output Allowed Executes)

set_option maxRecDepth 8192
set_option maxHeartbeats 3000000

def unit : Arch → IIR.IirUnit
  | .x86_64 => AMD64.source
  | .aarch64 => ARM64.source

def raw : Arch → IIR.RawBody
  | .x86_64 => AMD64.raw
  | .aarch64 => ARM64.raw

def image : Arch → Hydrate.ELFRead.Image
  | .x86_64 => AMD64.image
  | .aarch64 => ARM64.image

def code : Arch → Hydrate.Bytes
  | .x86_64 => AMD64.code
  | .aarch64 => ARM64.code

def program (a : Arch) : IIR.Program := { units := [unit a], entry := 0 }

def columns : Arch → Bool → Flow.Columns.Image
  | .x86_64, false => AMD64.lowered
  | .x86_64, true => AMD64.optimized
  | .aarch64, false => ARM64.lowered
  | .aarch64, true => ARM64.optimized

def graph (a : Arch) (optimized : Bool) :=
  (Capture.graphOf (columns a optimized)).get (by cases a <;> cases optimized <;> decide)

def evidence : Capture.Path → Option Evidence
  | .direct => none
  | .mach first outputs => do
    let selected ← first.decode
    let changes ← outputs.mapM fun (pass, rows) => do
      return (⟨pass, ← rows.decode⟩ : Change)
    return {selected, changes, fuel := 10}

def ev (a : Arch) := (evidence (RecordedMach.path a)).get (by cases a <;> decide)
def last (a : Arch) := (RecordedMach.elided a).decode.get (by cases a <;> decide)

def options (a : Arch) : Driver.Options :=
  { link := {arch := a}, backend := .maxOpt, level := 1, verifyRA := true }

theorem fetched (a : Arch) : Hydrate.ELFRead.fetch a (image a) "identity" = some (code a) := by
  cases a
  · exact AMD64.fetched
  · exact ARM64.fetched

theorem decoded (a : Arch) :
    (raw a).decode = some (unit a).body ∧ IIR.checkProgram (program a) = true ∧
    Capture.graphOf (columns a false) = some (graph a false) ∧
    Capture.graphOf (columns a true) = some (graph a true) ∧
    (RecordedMach.path a).matchesRequest (.optimizing (ev a)) = true ∧
    (RecordedMach.elided a).decode = some (last a) := by
  cases a <;> decide

theorem lowered (a : Arch) :
    Lower.lower 2 (unit a) = .ok (graph a false) := by
  cases a <;> rfl

theorem finished (a : Arch) :
    finishMach (options a) (unit a) (graph a true) (ev a) = .ok (last a) := by
  cases a <;> rfl

theorem allocated (a : Arch) :
    Allocated (options a) (unit a) (graph a true) (ev a) (last a) :=
  finish_facts (finished a)

theorem emitted (a : Arch) : Load.emit a (last a) = some (code a) := by
  cases a <;> rfl

theorem generated (a : Arch) :
    generate (options a) (unit a) (graph a true) (.optimizing (ev a)) = .ok (code a) := by
  cases a <;> rfl

theorem source_runs (a : Arch) : Executes (IIR.machine (program a)) := by
  intro x m _
  have run : (IIR.machine (program a)).Returns (input x m) (output x m) :=
    IIR.run_sound (fuel := 10) (by cases a <;> rfl)
  obtain ⟨t, ⟨s, hs, path⟩, fin⟩ := run
  refine ⟨⟨s, hs⟩, ?_⟩
  intro u hu
  have eq : u = s := Eq.trans hu (Eq.symm hs)
  rw [eq]
  exact ⟨t, path, fin⟩

theorem flow_runs (a : Arch) (optimized : Bool) : Executes (Flow.machine (graph a optimized)) := by
  intro x m _
  have run : (Flow.machine (graph a optimized)).Returns (input x m) (output x m) := by
    apply (Flow.execute_iff {} _ _ _).mp
    exact ⟨if optimized then 1 else 2, by cases a <;> cases optimized <;> rfl⟩
  obtain ⟨t, ⟨s, hs, path⟩, fin⟩ := run
  refine ⟨⟨s, hs⟩, ?_⟩
  intro u hu
  have eq : u = s := hu.2.symm.trans hs.2
  rw [eq]
  exact ⟨t, path, fin⟩

theorem flow_det (g : Flow.Graph) : (Flow.machine g).Determinate where
  step l r := Flow.deterministic l r
  exit l r := Prod.mk.inj (Option.some.inj (l.symm.trans r))
  terminal fin step := by
    have h := (Flow.halted_no_step fin).symm.trans step
    contradiction

def start (a : Arch) := (IIR.machine (program a)).onInputs Allowed

theorem lower_refines (a : Arch) : (start a).Refines (atFlow Allowed (graph a false)) :=
  (RecordedMach.diagram (source_runs a) (flow_runs a false) (flow_det _)).sound

theorem middle_refines (a : Arch) :
    (atFlow Allowed (graph a false)).Refines (atFlow Allowed (graph a true)) :=
  (RecordedMach.diagram (flow_runs a false) (flow_runs a true) (flow_det _)).sound

theorem through_stage (a : Arch) (r : RecordedMach.Row)
    (member : r ∈ RecordedMach.stages (RecordedMach.path a)) :
    ∃ f, RecordedMach.decoder r.1 r.2 = some f ∧
      (atFlow Allowed (graph a true)).Refines (atMach Allowed f) ∧
      (atMach Allowed f).Refines (atHost Allowed (options a) (unit a) (code a)) := by
  obtain ⟨f, hf, src⟩ := RecordedMach.executes (RecordedMach.recorded a r member)
  refine ⟨f, hf, (RecordedMach.diagram (flow_runs a true) src (RecordedMach.mach_det _)).sound, ?_⟩
  obtain ⟨dst, det⟩ := Identity.runs a
  have proof := (RecordedMach.diagram src dst det).sound
  cases a <;> exact proof

theorem source_to_fetched (a : Arch) {bs : Hydrate.Bytes}
    (read : Hydrate.ELFRead.fetch a (image a) "identity" = some bs) :
    (start a).Refines (atHost Allowed (options a) (unit a) bs) := by
  have same := Option.some.inj ((fetched a).symm.trans read)
  subst bs
  obtain ⟨_, _, select, target⟩ := through_stage a _ (RecordedMach.path_nonempty a).2.1
  exact (((lower_refines a).trans (middle_refines a)).trans select).trans target

theorem verified (a : Arch) :
    ∃ bs, generate (options a) (unit a) (graph a true) (.optimizing (ev a)) = .ok bs ∧
      Load.emit a (last a) = some bs ∧
      Hydrate.ELFRead.fetch a (image a) "identity" = some bs ∧
      (start a).Refines (atHost Allowed (options a) (unit a) bs) :=
  ⟨_, generated a, emitted a, fetched a, source_to_fetched a (fetched a)⟩

end Flurry.Neo.Recorded
