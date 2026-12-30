import Flurry.Neo.Pipeline.ProjectionPlan
import Flurry.Neo.Pipeline.Preservation
import Flurry.Neo.Pipeline.OptimizingDiagram

/-!
Eliminate the TPDE projection obligation for every graph accepted by the
driver's two checks. No a priori simulation, concrete run, or restriction
on the number and positions of the erased rows is needed.
-/
namespace Flurry.Neo.Pipeline.Projection
open Machine TPDE
variable {g body : Flow.Graph} {cfg : Config} {b : Body} {p : Product} {P : Input → Prop}

theorem certified (accepted : certify cfg body = some (b,p)) :
    Corresponds body b ∧ ∀ args, ∃ v, b.eval (concrete args) = some v ∧
      target cfg b.args.length p (concrete args) = some v := by
  cases hp : project body with
  | none => simp [certify, hp] at accepted
  | some prog =>
    cases hi : TPDE.inspect body prog with
    | none => simp [certify, hp, hi] at accepted
    | some proof =>
      cases hc : checked cfg body with
      | none => simp [certify, hp, hc] at accepted
      | some generated =>
        have eq : (prog, generated) = (b,p) := by simpa [certify, hp, hi, hc] using accepted
        cases eq
        obtain ⟨_, other, decoded, _, semantics⟩ := checked_correct cfg body _ hc
        have same := Option.some.inj (decoded.symm.trans hp)
        subst other
        exact ⟨proof.down, semantics⟩

/-- The same 64-bit result is delivered on both sides of the projection and
by the TPDE register/spill machine, including when the graph has no ALU rows. -/
theorem executions (projected : forDirect g = some body)
    (accepted : certify cfg body = some (b,p)) (args : Nat → Nat) (m : Memory) :
    ∃ v, target cfg b.args.length p (concrete args) = some v ∧
      (Flow.machine g).Returns (arguments b args m) {exit := .returned (.bits 64 v), mem := m} ∧
      (Flow.machine body).Returns (arguments b args m) {exit := .returned (.bits 64 v), mem := m} := by
  obtain ⟨corr, sound⟩ := certified accepted
  obtain ⟨v, eval, run⟩ := sound args
  exact ⟨v, run, (source projected corr).returns args m v eval, corr.returns args m v eval⟩

theorem deterministic (g : Flow.Graph) : (Flow.machine g).Determinate where
  step l r := Flow.deterministic l r
  exit l r := Prod.mk.inj (Option.some.inj (l.symm.trans r))
  terminal fin step := by
    have h := (Flow.halted_no_step fin).symm.trans step
    contradiction

private noncomputable def fromRuns
    (runs : ∀ i, P i → ∃ x m, (Flow.machine g).Returns i {exit := x, mem := m} ∧
       (Flow.machine body).Returns i {exit := x, mem := m}) :
    Diagram (atFlow P g) (atFlow P body) := by
  apply Diagram.ofSilent ((deterministic body).restrict P)
  · rintro i ⟨_, hi, _⟩
    obtain ⟨_, _, _, _, ⟨s, init, _⟩, _⟩ := runs i hi
    exact ⟨s, hi, init⟩
  · rintro i t ⟨hi, _, ht⟩
    obtain ⟨x, m, src, u, ⟨s, ⟨_, hs⟩, path⟩, out⟩ := runs i hi
    have eq : t = s := ht.symm.trans hs
    rw [eq]
    exact ⟨x, m, (restricted_return _ _ _).mpr ⟨hi, src⟩,
      u, (restricted_path _).mpr path, out⟩

noncomputable def diagram (projected : forDirect g = some body)
    (accepted : certify cfg body = some (b,p)) (domain : Admits P b) :
    Diagram (atFlow P g) (atFlow P body) := by
  apply fromRuns
  intro i hi
  obtain ⟨args, m, rfl⟩ := domain i hi
  obtain ⟨v, _, src, dst⟩ := executions projected accepted args m
  exact ⟨.returned (.bits 64 v), m, src, dst⟩

theorem equivalent (projected : forDirect g = some body)
    (accepted : certify cfg body = some (b,p)) (domain : Admits P b) :
    (atFlow P g).Refines (atFlow P body) ∧ (atFlow P body).Refines (atFlow P g) := by
  refine ⟨(diagram projected accepted domain).sound, Diagram.sound ?_⟩
  apply fromRuns
  intro i hi
  obtain ⟨args, m, rfl⟩ := domain i hi
  obtain ⟨v, _, src, dst⟩ := executions projected accepted args m
  exact ⟨.returned (.bits 64 v), m, dst, src⟩

/-- A caller of the composition theorem now supplies just the argument
domain and the byte execution proof, in addition to successful checks. -/
theorem direct {o : Driver.Options} {u : IIR.IirUnit} {bs : Hydrate.Bytes}
    (projected : forDirect g = some body)
    (accepted : certify (directCfg o u) body = some (b,p)) (domain : Admits P b)
    (emitted : directBytes o.link.arch p = .ok bs)
    (product : ImplementsProduct (Load.native o.link.arch (o.cc u) bs)
      P (directCfg o u) b.args.length p) :
    BackendProof P o u g bs .direct :=
  .direct projected (diagram projected accepted domain) accepted domain emitted product

theorem generated {o : Driver.Options} {u : IIR.IirUnit} {bs : Hydrate.Bytes}
    (success : generate o u g .direct = .ok bs) :
    ∃ body b p, forDirect g = some body ∧ certify (directCfg o u) body = some (b,p) ∧
      b.args.length ≤ (directCfg o u).paramRegs.length ∧ directBytes o.link.arch p = .ok bs := by
  simp only [generate] at success
  split at success <;> try contradiction
  split at success <;> try contradiction
  split at success <;> try contradiction
  split at success <;> try contradiction
  rename_i image projected
  split at success <;> try contradiction
  rename_i b output accepted
  split at success <;> try contradiction
  rename_i domain
  exact ⟨image, b, output, projected, accepted, domain, success⟩

end Flurry.Neo.Pipeline.Projection
