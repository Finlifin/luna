import Flurry.Neo.Pipeline.OptimizingVirtual
import Flurry.Neo.Pipeline.OptimizingRange

namespace Flurry.Neo.Pipeline
open Machine Driver

/-- A single request fixes the unit and both graphs, independently of
how acceptance is proved. This lets one construct stage evidence once,
without quantifying over hypothetical outputs of unrelated runs. -/
theorem Accepted.unique_graphs {r : Request} {u v : IIR.IirUnit} {a b c d : Flow.Graph}
    {bs cs : Hydrate.Bytes} (left : Accepted r u a b bs) (right : Accepted r v c d cs) :
    u = v ∧ a = c ∧ b = d ∧ bs = cs := by
  have entry := Option.some.inj (left.entry.symm.trans right.entry)
  subst v
  have lowered := Except.ok.inj (left.lower.symm.trans right.lower)
  subst c
  have optimized := Option.some.inj (left.middle.symm.trans right.middle)
  subst d
  exact ⟨rfl,rfl,rfl,Except.ok.inj (left.code.symm.trans right.code)⟩

/-- Bind semantic evidence to *every* aligned external snapshot of the
request. In particular, the conclusion concerns the exact fetched bytes
in that snapshot and the ABI selected for the decoded entry unit. -/
theorem Capture.certified {r : Request} {u : IIR.IirUnit} {a b : Flow.Graph}
    {bs : Hydrate.Bytes} {P : Input → Prop}
    (ok : Accepted r u a b bs) (proof : Obligations P r u a b bs)
    {s : Capture.Snapshot} (matchesRequest : s.check r = true) :
    s.fetched = bs ∧ Capture.graphOf s.lower = some a ∧
    publishedText r.options.link s.fetched = some s.fetched ∧
    ((IIR.machine r.program).onInputs P).Refines (atHost P r.options u s.fetched) := by
  have alignment := Capture.aligned matchesRequest
  have same := Except.ok.inj (alignment.code.symm.trans ok.replay)
  obtain ⟨v, entry, image, sem⟩ := conditional_preservation (P := P) alignment.code (by
    intro w c d other
    obtain ⟨rfl,rfl,rfl,eq⟩ := ok.unique_graphs other
    rw [← eq]
    exact ⟨proof⟩)
  have unit := Option.some.inj (entry.symm.trans ok.entry)
  subst v
  exact ⟨same, alignment.flow ok.entry ok.lower, image, sem⟩

/-- Invert the actual optimizing branch, including the last allocation
check. Rejecting other routes ensures the emitted bytes came from Mach. -/
theorem generated_mach {o : Options} {u : IIR.IirUnit} {g : Flow.Graph}
    {ev : Evidence} {bs : Hydrate.Bytes}
    (h : generate o u g (.optimizing ev) = .ok bs) :
    route o g = .mach ∧ ∃ last, finishMach o u g ev = .ok last ∧
      Load.emit o.link.arch last = some bs := by
  cases valid : g.valid with
  | false => simp [generate, valid] at h; contradiction
  | true =>
    cases names : (u.symbol == g.symbol) with
    | false => simp [generate, valid, names] at h; contradiction
    | true =>
      cases routeOk : route o g with
      | tpde => simp [generate, valid, names, routeOk] at h
      | mach =>
        refine ⟨rfl, ?_⟩
        simp [generate, valid, names, routeOk] at h
        cases finish : finishMach o u g ev with
        | error err => rw [finish] at h; contradiction
        | ok last =>
          rw [finish] at h
          refine ⟨last,rfl,?_⟩
          cases emit : Load.emit o.link.arch last with
          | none => simp [bind, Except.bind, emit] at h
          | some actual =>
            simp [bind, Except.bind, emit] at h
            exact congrArg some (Except.ok.inj h)

namespace Optimizing
open Witness

theorem transitions (a : Arch) (initial : Bool) (ps : List Pass) :
    virtualChanges (body a initial) (ps.map (change a)) = true := by
  induction ps generalizing initial with
  | nil => rfl
  | cons p ps ih =>
    have same : sameVirtual (body a initial) (body a (placed p)) = true := by
      cases a <;> rfl
    exact Bool.and_eq_true_iff.mpr ⟨same, ih (placed p)⟩

/-- Applies across profiles and both image formats. The optimizer may
supply arbitrary register assignments, pass counts and allocation edits.
The verifier must approve the individual steps. Selection preserves the
reference virtual program and emission matches its proven byte sequence. -/
noncomputable def supply (r : Request) (ev : Evidence) (last : Mach.Func)
    (src : r.program = program) (route : r.path = .optimizing ev)
    (selected : sameVirtual ev.selected (body r.options.link.arch false) = true)
    (changes : virtualChanges ev.selected ev.changes = true)
    (finish : finishMach r.options addUnit graph ev = .ok last)
    (emit : Load.emit r.options.link.arch last = some (code r.options.link.arch)) :
    Obligations InRange r addUnit graph graph (code r.options.link.arch) where
  lowering := by rw [src]; exact lowering
  optimize := .identity _
  backend := by
    rw [route]
    exact .of_virtual (selection _) (assembly r.options) selected changes finish emit

/-- All diagrams are constructed. In particular, there is no assumption
that a successful register-allocation check implies semantic preservation. -/
noncomputable def obligations (a : Arch) :
    Obligations InRange (request a) addUnit graph graph (code a) :=
  supply (request a) (evidence a) (body a true) rfl rfl
    (by cases a <;> rfl) (transitions a false (machinePasses a)) (checked a) (emits a)

/-- Executable acceptance test for externally supplied snapshots of
`Witness.program`. The caller supplies the program itself, including the
world and pool. The raw columns check its body but cannot establish equality
of external services. The source equality is explicit in `validate_sound`. -/
def validate (r : Request) (s : Capture.Snapshot) : Bool :=
  s.check r && Capture.graphOK s.lower graph &&
    decide (FlowOpt.Replay.replay (phases r) r.changes graph = some graph) &&
    decide (s.fetched = code r.options.link.arch) &&
    match r.path with
    | .direct => false
    | .optimizing ev =>
      sameVirtual ev.selected (body r.options.link.arch false) &&
      virtualChanges ev.selected ev.changes

theorem validate_sound {r : Request} {s : Capture.Snapshot}
    (src : r.program = program) (ok : validate r s = true) :
    route r.options graph = .mach ∧
    Nonempty (Obligations InRange r addUnit graph graph s.fetched) ∧
    source.Refines (atHost InRange r.options addUnit s.fetched) := by
  simp only [validate, Bool.and_eq_true, Capture.graphOK, decide_eq_true_eq] at ok
  obtain ⟨⟨⟨⟨aligned, lower⟩, mid⟩, bytes⟩, stage⟩ := ok
  obtain ⟨u,_,before,after,_,_,raw,facts⟩ := Capture.capture_facts aligned
  have entry : u = addUnit := by
    have h := facts.entry
    rw [src] at h
    exact Option.some.inj h.symm
  subst u
  have beforeEq := Option.some.inj (raw.symm.trans lower)
  subst before
  have afterEq := Option.some.inj (facts.middle.symm.trans mid)
  subst after
  cases path : r.path with
  | direct => rw [path] at stage; contradiction
  | optimizing ev =>
    rw [path] at stage
    obtain ⟨selected,changes⟩ := Bool.and_eq_true_iff.mp stage
    have generatedCode := facts.code
    rw [path] at generatedCode
    obtain ⟨which,last,finish,emit⟩ := generated_mach generatedCode
    have proof : Obligations InRange r addUnit graph graph s.fetched := by
      rw [bytes] at emit ⊢
      exact supply r ev last src path selected changes finish emit
    refine ⟨which, ⟨proof⟩, ?_⟩
    have refinement := (Capture.certified facts proof aligned).2.2.2
    rw [src] at refinement
    exact refinement

theorem validated (a : Arch) : validate (request a) (snapshot a) = true := by
  simp only [validate, Bool.and_eq_true, Capture.graphOK, decide_eq_true_eq]
  refine ⟨⟨⟨⟨snapshot_ok a,graph_matches⟩,(accepted a).middle⟩,rfl⟩,?_⟩
  exact Bool.and_eq_true_iff.mpr
    ⟨show sameVirtual (body a false) (body a false) = true by cases a <;> rfl,
     transitions a false (machinePasses a)⟩

/-- Successful replay alone does not authorize widening the contract.
This equivalence uses the actual readback bytes and all legal initial
register values, not a single execution of the reference program. -/
theorem validated_range {r : Request} {s : Capture.Snapshot}
    (src : r.program = program) (ok : validate r s = true)
    (P : Input → Prop) (scope : ∀ i, P i → Words i) :
    ((IIR.machine r.program).onInputs P).Refines (atHost P r.options addUnit s.fetched) ↔
      ∀ i, P i → InRange i := by
  have bytes : s.fetched = code r.options.link.arch := by
    simp only [validate, Bool.and_eq_true, decide_eq_true_eq] at ok
    exact ok.1.2
  have cc : r.options.cc addUnit = (options r.options.link.arch).cc addUnit := by
    unfold Driver.Options.cc ABI.physicalConvention Driver.Options.platform
    cases r.options.link.arch <;> cases r.options.link.format <;> rfl
  unfold atHost
  rw [src,bytes,cc]
  exact exact_range _ P scope

theorem snapshot_refines (a : Arch) {s : Capture.Snapshot}
    (ok : s.check (request a) = true) :
    s.fetched = code a ∧ Capture.graphOf s.lower = some graph ∧
    publishedText (options a).link s.fetched = some s.fetched ∧
    source.Refines (atHost InRange (options a) addUnit s.fetched) :=
  Capture.certified (accepted a) (obligations a) ok

/-- Non-vacuity of the checked path. Both target cases include full pass
order, the change of the assignment column, emission, and load readback. -/
theorem source_to_fetched (a : Arch) :
    (snapshot a).check (request a) = true ∧
    replay (request a) = .ok (snapshot a).fetched ∧
    source.Refines (atHost InRange (options a) addUnit (snapshot a).fetched) :=
  ⟨snapshot_ok a, replay_ok a, (snapshot_refines a (snapshot_ok a)).2.2.2⟩

theorem refines (a : Arch) {bs : Hydrate.Bytes} (ok : replay (request a) = .ok bs) :
    source.Refines (atHost InRange (options a) addUnit bs) := by
  have eq : bs = (snapshot a).fetched := Except.ok.inj (ok.symm.trans (replay_ok a))
  rw [eq]
  exact (source_to_fetched a).2.2

theorem accepts_inputs (x y : Nat) (m : Memory) (fits : x+y < 2^64) (a : Arch) :
    source.Starts (input x y m) ∧
    (atHost InRange (options a) addUnit (code a)).Starts (input x y m) := by
  obtain ⟨_, ⟨s, init, _⟩, _⟩ := (Witness.checked x y fits m).1
  have src : source.Starts (input x y m) := ⟨s,⟨x,y,m,rfl,fits⟩,init⟩
  exact ⟨src,(refines a (replay_ok a)).accepts _ src⟩

/-- A valid image cannot substitute bytes from another compilation. -/
theorem reject_text (a : Arch) (s : Capture.Snapshot) (bad : s.fetched ≠ code a) :
    s.check (request a) = false := by
  cases result : s.check (request a) with
  | false => rfl
  | true => exact (bad (snapshot_refines a result).1).elim

theorem reject_unallocated (a : Arch) :
    (Allocation.infer (body a false) {} 4).isSome = false := by
  cases a <;> rfl

theorem reject_truncated (a : Arch) :
    ({snapshot a with path := .mach (machRows a false) []} : Capture.Snapshot).check
      (request a) = false := by
  cases a <;> rfl

end Optimizing
end Flurry.Neo.Pipeline
