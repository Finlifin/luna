import Flurry.Neo.Pipeline.OptimizingRows

namespace Flurry.Neo.Pipeline.Optimizing
open Witness Driver Capture

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

def options (a : Arch) : Options :=
  {link := {arch := a}, level := 3, verifyRA := true}

def decisions (a : Arch) : FlowOpt.Decisions :=
  {profile := .maxOpt, arch := a}

/-- This leaf has no spills and needs no copies on CFG edges. Allocation
changes the physical home column. Preparatory and cleanup passes leave
these snapshots unchanged. The checker still inspects each transition. -/
def placed : Pass → Bool
  | .allocate _ | .verify | .postSchedule | .elideMoves => true
  | _ => false

def change (a : Arch) (p : Pass) : Change := ⟨p, body a (placed p)⟩
def machinePasses (a : Arch) := order (options a) false
def flowPasses (a : Arch) := FlowOpt.midend (decisions a)

def evidence (a : Arch) : Evidence :=
  {selected := body a false, changes := (machinePasses a).map (change a), fuel := 4}

def request (a : Arch) : Request :=
  {options := options a, depth := 2, program := program, decisions := decisions a
   changes := (flowPasses a).map fun p => ⟨p,graph⟩
   path := .optimizing (evidence a)}

def snapshot (a : Arch) : Snapshot :=
  {units := [sourceRows], lower := graphRows,
   middle := (flowPasses a).map fun p => (p,graphRows)
   path := .mach (machRows a false) ((machinePasses a).map fun p => (p,machRows a (placed p)))
   fetched := code a}

theorem max_path (a : Arch) :
    route (options a) graph = .mach ∧ (options a).profile = .maxOpt ∧
    .preSchedule ∈ machinePasses a ∧ .postSchedule ∈ machinePasses a ∧
    allocations (machinePasses a) = [.hybrid true] ∧
    (evidence a).selected ≠ body a true := by
  cases a <;> decide

theorem middle (ps : List FlowOpt.Pass) :
    FlowOpt.Replay.replay ps (ps.map fun p => ⟨p,graph⟩) graph = some graph := by
  induction ps with
  | nil => rfl
  | cons p ps ih =>
    have ok : FlowOpt.Replay.accepts graph graph = true := rfl
    simp only [List.map_cons, FlowOpt.Replay.replay, ok, and_self, ite_true, ih]

theorem checked (a : Arch) :
    finishMach (options a) addUnit graph (evidence a) = .ok (body a true) := by
  cases a <;> rfl

theorem allocation_certificate (a : Arch) :
    ∃ c, Allocation.infer (body a true) {} 4 = some c ∧
      Allocation.validate (body a true) {} c = true :=
  (finish_facts (checked a)).cert

theorem generated (a : Arch) :
    generate (options a) addUnit graph (.optimizing (evidence a)) = .ok (code a) := by
  have stage := checked a
  have schedule := (max_path a).1
  have valid : graph.valid = true := rfl
  have names : (addUnit.symbol == graph.symbol) = true := rfl
  simp [generate, valid, names, schedule, stage]
  cases a <;> rfl

theorem accepted (a : Arch) :
    Accepted (request a) addUnit graph graph (code a) := by
  have schedule : phases (request a) = flowPasses a := by cases a <;> rfl
  have m : FlowOpt.Replay.replay (phases (request a)) (request a).changes graph =
      some graph := by rw [schedule]; exact middle _
  obtain ⟨seq, cert⟩ := FlowOpt.Replay.replay_sound _ _ _ _ m
  refine ⟨Lower.Function.source_checked _ _, rfl, lowered, rfl, m, seq, cert,
    generated a, ?_⟩
  cases a <;> rfl

theorem replay_ok (a : Arch) : replay (request a) = .ok (code a) := (accepted a).replay

theorem agrees_map {α β γ : Type} {check : α → β → Bool}
    (f : γ → α) (g : γ → β) (h : ∀ k, check (f k) (g k) = true) (ps : List γ) :
    agrees check (ps.map f) (ps.map g) = true := by
  induction ps with
  | nil => rfl
  | cons p ps ih => simp [agrees, h, ih]

theorem snapshot_ok (a : Arch) : (snapshot a).check (request a) = true := by
  have units : agrees bodyOK (snapshot a).units (request a).program.units = true := rfl
  have lower : (snapshot a).lowerOK (request a) = true := by
    have u : (request a).program.units[(request a).program.entry]? = some addUnit := rfl
    have l : Lower.lowerWith (request a).program.pool (request a).depth addUnit = .ok graph := lowered
    simp only [Snapshot.lowerOK, u, l, graphOK]
    change decide (graphOf graphRows = some graph) = true
    exact decide_eq_true graph_matches
  have mid : agrees flowChangeOK (snapshot a).middle (request a).changes = true := by
    apply agrees_map (fun p => (p,graphRows)) (fun p => ⟨p,graph⟩)
    intro p
    simp [flowChangeOK, graphOK, graph_matches]
  have machine : (snapshot a).path.matchesRequest (request a).path = true := by
    change machOK (machRows a false) (body a false) &&
      agrees machChangeOK ((machinePasses a).map fun p => (p,machRows a (placed p)))
        ((machinePasses a).map (change a)) = true
    apply Bool.and_eq_true_iff.mpr
    refine ⟨by simp [machOK, columns], agrees_map _ _ ?_ _⟩
    intro p
    simp [machChangeOK, machOK, change, columns]
  simp only [Snapshot.check, units, lower, mid, machine, replay_ok]
  simp [snapshot]

end Flurry.Neo.Pipeline.Optimizing
