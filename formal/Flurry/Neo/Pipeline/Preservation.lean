import Flurry.Neo.Pipeline.Replay
import Flurry.Neo.Concurrency.Projection

namespace Flurry.Neo.Pipeline
open Driver Machine
variable {o : Options} {u : IIR.IirUnit} {g : Flow.Graph} {ev : Evidence}
  {bs : Hydrate.Bytes} {r : Request} {P : Input → Prop}

/-- Facts obtained from successful replay without accepting any semantic
certificate about lowering, selection or the supplied Mach changes. -/
structure Accepted (r : Request) (u : IIR.IirUnit) (before after : Flow.Graph)
    (bs : Hydrate.Bytes) : Prop where
  valid : IIR.checkProgram r.program = true
  entry : r.program.units[r.program.entry]? = some u
  lower : Lower.lowerWith r.program.pool r.depth u = .ok before
  first : before.valid = true
  middle : FlowOpt.Replay.replay (phases r) r.changes before = some after
  order : r.changes.map FlowOpt.Replay.Change.phase = phases r
  schedule : FlowOpt.Replay.Preserved before after
  code : generate r.options u after r.path = .ok bs
  image : publishedText r.options.link bs = some bs

theorem published {cfg : Hydrate.Config} {code : Hydrate.Bytes}
    (h : publish cfg code = .ok bs) : code = bs ∧ publishedText cfg code = some code := by
  unfold publish at h
  cases e : publishedText cfg code with
  | none => rw [e] at h; contradiction
  | some actual =>
    rw [e] at h
    by_cases eq : actual = code
    · subst actual
      exact ⟨by simpa using h, rfl⟩
    · simp [eq] at h

theorem replay_facts (ok : replay r = .ok bs) :
    ∃ u before after, Accepted r u before after bs := by
  unfold replay at ok
  split at ok
  · rename_i valid
    split at ok
    · contradiction
    · rename_i u entry
      split at ok
      · contradiction
      · rename_i before lower
        split at ok
        · contradiction
        · rename_i after middle
          split at ok
          · contradiction
          · rename_i code emitted
            obtain ⟨rfl, readback⟩ := published ok
            obtain ⟨seq, sched⟩ := FlowOpt.Replay.replay_sound _ _ _ _ middle
            exact ⟨u, before, after, valid, entry, lower, Lower.lower_valid lower,
              middle, seq, sched, emitted, readback⟩
  · contradiction

theorem Accepted.replay {before after : Flow.Graph} (a : Accepted r u before after bs) :
    Pipeline.replay r = .ok bs := by
  simp [Pipeline.replay, a.valid, a.entry, a.lower, a.middle, a.code, publish, a.image]

/-- Validated facts for every individual Mach transition. In particular
a verification-only snapshot is forbidden from changing the program. -/
inductive CheckedSteps (o : Options) (u : IIR.IirUnit) (g : Flow.Graph) (ev : Evidence) :
    Mach.Func → List Change → Mach.Func → Prop where
  | done (f) : CheckedSteps o u g ev f [] f
  | next {f : Mach.Func} {c : Change} {cs last} (shape : acceptMach o u g c.result = .ok ())
      (check : inspect ev f c = true)
      (rest : CheckedSteps o u g ev c.result cs last) :
      CheckedSteps o u g ev f (c :: cs) last

theorem checked_schedule {prev : Mach.Func} {c : Change} {phase : Schedule.Phase}
    (ok : inspect ev prev c = true) (stage : phaseOf c.pass = some phase) :
    Schedule.validate (schedulePolicy ev phase) prev c.result = true := by
  have h := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).1).1
  simpa [scheduleOK, stage] using h

theorem scheduled_paths {prev : Mach.Func} {c : Change} {phase : Schedule.Phase}
    (ok : inspect ev prev c = true) (stage : phaseOf c.pass = some phase)
    {s t : Mach.State} {b : Mach.Block}
    (block : prev.blocks[s.block]? = some b) (start : s.pos = 0) (running : s.exit = none)
    (done : Schedule.run (Schedule.stateStep prev) b.insts (some s) = some t) :
    (Mach.machine prev).Path s [] t ∧ (Mach.machine c.result).Path s [] t :=
  Schedule.snapshot_paths (checked_schedule ok stage) block start running done

theorem mach_facts {ps : List Pass} {cs : List Change} {f last : Mach.Func}
    (h : replayMach o u g ev ps cs f = .ok last) :
    cs.map Change.pass = ps ∧ CheckedSteps o u g ev f cs last := by
  induction ps generalizing cs f with
  | nil =>
    cases cs with
    | nil =>
      have eq : f = last := Except.ok.inj h
      subst f
      exact ⟨rfl, .done _⟩
    | cons => simp [replayMach] at h
  | cons p ps ih =>
    cases cs with
    | nil => simp [replayMach] at h
    | cons c cs =>
      rw [replayMach] at h
      split at h
      · rename_i phase
        split at h
        · contradiction
        · rename_i value shape
          cases value
          split at h
          · rename_i check
            obtain ⟨eq, tail⟩ := ih h
            exact ⟨by rw [List.map_cons, eq, phase], .next shape check tail⟩
          · contradiction
      · contradiction

structure Allocated (o : Options) (u : IIR.IirUnit) (g : Flow.Graph)
    (ev : Evidence) (last : Mach.Func) : Prop where
  selected : acceptMach o u g ev.selected = .ok ()
  sequence : ev.changes.map Change.pass = order o ev.threaded
  steps : CheckedSteps o u g ev ev.selected ev.changes last
  cert : ∃ c, Allocation.infer last ev.config ev.fuel = some c ∧
              Allocation.validate last ev.config c = true

theorem finish_facts {last : Mach.Func} (h : finishMach o u g ev = .ok last) :
    Allocated o u g ev last := by
  unfold finishMach at h
  split at h
  · contradiction
  · rename_i value shape
    cases value
    split at h
    · contradiction
    · rename_i finalFunc steps
      split at h
      · rename_i inferred
        cases h
        obtain ⟨seq, checked⟩ := mach_facts steps
        obtain ⟨c, found⟩ := Option.isSome_iff_exists.mp inferred
        exact ⟨shape, seq, checked, c, found, Allocation.inferred_valid found⟩
      · contradiction

theorem Allocated.unique_allocator {last : Mach.Func} (a : Allocated o u g ev last) :
    allocations (ev.changes.map Change.pass) = [o.mode] := by
  rw [a.sequence, one_allocation]

def atMach (P : Input → Prop) (f : Mach.Func) := (Mach.machine f).onInputs P
def atFlow (P : Input → Prop) (f : Flow.Graph) := (Flow.machine f).onInputs P
def atHost (P : Input → Prop) (o : Options) (u : IIR.IirUnit) (bs : Hydrate.Bytes) :=
  (Load.native o.link.arch (o.cc u) bs).onInputs P

/-- These are proof inputs. The checker does not derive an equivalence
from a pass name or from allocator success. Identity changes need no input. -/
inductive ChangesPreserve (P : Input → Prop) : Mach.Func → List Change → Prop where
  | done (f) : ChangesPreserve P f []
  | next {f : Mach.Func} {c : Change} {cs}
      (edge : f = c.result ∨ Nonempty (Diagram (atMach P f) (atMach P c.result)))
      (rest : ChangesPreserve P c.result cs) : ChangesPreserve P f (c :: cs)

theorem CheckedSteps.sound {cs : List Change} {f last : Mach.Func}
    (steps : CheckedSteps o u g ev f cs last) (proofs : ChangesPreserve P f cs) :
    (atMach P f).Refines (atMach P last) := by
  induction steps with
  | done => exact .refl _
  | next _ _ _ ih =>
    cases proofs with
    | next edge proofs =>
      rcases edge with eq | evidence
      · rw [eq]; exact ih proofs
      · obtain ⟨d⟩ := evidence
        exact d.sound.trans (ih proofs)

/-- A successful TPDE certificate supplies a concrete execution in the
projected graph for all arguments. This boundary asks only about the bytes
implementing the product, independently of the Flow program. -/
structure ImplementsProduct {S : Type} (cpu : Machine S) (P : Input → Prop)
    (cfg : TPDE.Config) (n : Nat) (p : TPDE.Product) : Prop where
  det : cpu.Determinate
  start : ∀ i, P i → cpu.Starts i
  execute : ∀ (ports : List Flow.Val), ports.length = n → ∀ args m v, TPDE.target cfg n p (TPDE.concrete args) = some v →
    ∀ s, cpu.initial {args := TPDE.actuals args ports.zipIdx, mem := m} s →
      cpu.Complete s {exit := .returned (.bits 64 v), mem := m}

def Admits (P : Input → Prop) (b : TPDE.Body) : Prop :=
  ∀ i, P i → ∃ args m, i = TPDE.arguments b args m

theorem certified_product {S : Type} {cpu : Machine S} {cfg : TPDE.Config}
    {b : TPDE.Body} {p : TPDE.Product}
    (accepted : TPDE.certify cfg g = some (b,p)) (scope : Admits P b)
    (impl : ImplementsProduct cpu P cfg b.args.length p) :
    (atFlow P g).Refines (cpu.onInputs P) := by
  apply (impl.det.restrict P).refine_of_complete
  · rintro i ⟨_, allowed, _⟩
    obtain ⟨s, init⟩ := impl.start i allowed
    exact ⟨s, allowed, init⟩
  · rintro i s ⟨allowed, init⟩
    obtain ⟨args, m, rfl⟩ := scope i allowed
    obtain ⟨_, _, v, run, source⟩ := TPDE.certified_flow accepted args m
    refine ⟨{exit := .returned (.bits 64 v), mem := m},
      (restricted_return _ _ _).mpr ⟨allowed, source⟩, ?_⟩
    obtain ⟨t, path, exit⟩ := impl.execute b.args rfl args m v run s init
    exact ⟨t, (restricted_path _).mpr path, exit⟩

/-- Semantic obligations indexed by the exact snapshots and byte string
used during replay. Both routes share the same entry contract. -/
inductive BackendProof (P : Input → Prop) (o : Options) (u : IIR.IirUnit)
    (g : Flow.Graph) (bs : Hydrate.Bytes) : PathChoice → Prop where
  | direct {body b p}
      (project : forDirect g = some body)
      (projection : Diagram (atFlow P g) (atFlow P body))
      (accepted : TPDE.certify (directCfg o u) body = some (b,p))
      (domain : Admits P b)
      (emitted : directBytes o.link.arch p = .ok bs)
      (product : ImplementsProduct (Load.native o.link.arch (o.cc u) bs)
        P (directCfg o u) b.args.length p) :
      BackendProof P o u g bs .direct
  | optimizing {ev : Evidence} {last}
      (select : Diagram (atFlow P g) (atMach P ev.selected))
      (allocated : finishMach o u g ev = .ok last)
      (changes : ChangesPreserve P ev.selected ev.changes)
      (emitted : Load.emit o.link.arch last = some bs)
      (assembly : Diagram (atMach P last) (atHost P o u bs)) :
      BackendProof P o u g bs (.optimizing ev)

theorem BackendProof.sound {path : PathChoice} (proof : BackendProof P o u g bs path) :
    (atFlow P g).Refines (atHost P o u bs) := by
  cases proof with
  | direct _ project checked allowed _ product =>
    exact project.sound.trans (certified_product checked allowed product)
  | optimizing select allocated changes _ assembly =>
    have chain := (finish_facts allocated).steps.sound changes
    exact select.sound.trans (chain.trans assembly.sound)

structure Obligations (P : Input → Prop) (r : Request) (u : IIR.IirUnit)
    (a b : Flow.Graph) (bs : Hydrate.Bytes) where
  lowering : Diagram ((IIR.machine r.program).onInputs P) (atFlow P a)
  optimize : Diagram (atFlow P a) (atFlow P b)
  backend : BackendProof P r.options u b bs r.path

/-- Conditional composition theorem. Merely obtaining bytes never
discharges the stage diagrams. The inputs quantify only over snapshots
actually accepted by this particular invocation. -/
theorem conditional_preservation (ok : replay r = .ok bs)
    (supply : ∀ u a b, Accepted r u a b bs → Nonempty (Obligations P r u a b bs)) :
    ∃ u, r.program.units[r.program.entry]? = some u ∧
      publishedText r.options.link bs = some bs ∧
      ((IIR.machine r.program).onInputs P).Refines (atHost P r.options u bs) := by
  obtain ⟨u, a, b, facts⟩ := replay_facts ok
  obtain ⟨proof⟩ := supply u a b facts
  exact ⟨u, facts.entry, facts.image,
    proof.lowering.sound.trans (proof.optimize.sound.trans proof.backend.sound)⟩

/-- Observable memory-channel corollary. The history is supplied by a
source execution proof, which must already justify its ordinary accesses.
Trace refinement alone cannot construct a reads-from relation. -/
theorem preserves_channel {S T : Type} {src : Machine S} {dst : Machine T}
    (proof : src.Refines dst) {ι : Type} (names : Concurrency.Names)
    (i : Input) (admissible : Concurrency.History ι → Prop)
    (source : ∀ x, src.Returns i x → ∃ h order, admissible h ∧
      h.Explains names order x.trace)
    {x : Outcome} (run : dst.Returns i x) :
    ∃ h order, admissible h ∧ h.Explains names order x.trace :=
  source x (proof.termination i x run)

end Flurry.Neo.Pipeline
