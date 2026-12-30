import Flurry.Neo.Pipeline.Preservation

/-! The Mach evaluator operates on virtual registers. Prove exactly which
columns determine that evaluator, for arbitrary CFGs and arbitrary host
services. This transports its semantics through changes to allocation
annotations. The physical assignment certificate and proof that emission
implements the *final* body are independent obligations. -/
namespace Flurry.Neo.Pipeline

def sameVirtual (f g : Mach.Func) : Bool :=
  decide (f.entry = g.entry ∧ f.blocks = g.blocks ∧ f.slots = g.slots ∧
    f.imm64Pool = g.imm64Pool)

private def executionBody (f : Mach.Func) : Mach.Func :=
  {entry := f.entry, blocks := f.blocks, slots := f.slots, imm64Pool := f.imm64Pool}

private theorem projection (host : Mach.Host) (f : Mach.Func) :
    Mach.machineWith host f = Mach.machineWith host (executionBody f) := by
  rfl

theorem sameVirtual_machine {f g : Mach.Func} (ok : sameVirtual f g = true)
    (host : Mach.Host) : Mach.machineWith host f = Mach.machineWith host g := by
  unfold sameVirtual at ok
  obtain ⟨entry,blocks,slots,immediates⟩ := of_decide_eq_true ok
  have same : executionBody f = executionBody g := by
    simp only [executionBody, entry, blocks, slots, immediates]
  rw [projection host f, projection host g, same]

noncomputable def virtualDiagram {f g : Mach.Func} (ok : sameVirtual f g = true)
    (P : Input → Prop) : Machine.Diagram (atMach P f) (atMach P g) := by
  unfold atMach Mach.machine
  rw [sameVirtual_machine ok]
  exact .identity _

def virtualChanges : Mach.Func → List Change → Bool
  | _, [] => true
  | f, c :: cs => sameVirtual f c.result && virtualChanges c.result cs

theorem ChangesPreserve.of_virtual {f : Mach.Func} {cs : List Change}
    (ok : virtualChanges f cs = true) (P : Input → Prop) :
    ChangesPreserve P f cs := by
  induction cs generalizing f with
  | nil => exact .done _
  | cons c cs ih =>
    obtain ⟨step, rest⟩ := Bool.and_eq_true_iff.mp ok
    exact .next (.inr ⟨virtualDiagram step P⟩) (ih rest)

theorem CheckedSteps.virtual_machine {o : Driver.Options} {u : IIR.IirUnit} {g : Flow.Graph}
    {ev : Evidence} {f last : Mach.Func} {cs : List Change}
    (steps : CheckedSteps o u g ev f cs last) (ok : virtualChanges f cs = true)
    (host : Mach.Host) : Mach.machineWith host f = Mach.machineWith host last := by
  induction steps with
  | done => rfl
  | next _ _ _ ih =>
    obtain ⟨step, rest⟩ := Bool.and_eq_true_iff.mp ok
    exact (sameVirtual_machine step host).trans (ih rest)

/-- Transport one pair of proven virtual-body diagrams to an independently
checked selection, any sequence of virtual-preserving annotations, and the
exact emitted bytes. A different final byte string needs its own proof. -/
theorem BackendProof.of_virtual {P : Input → Prop} {o : Driver.Options}
    {u : IIR.IirUnit} {g : Flow.Graph} {ev : Evidence} {ref last : Mach.Func}
    {bs : Hydrate.Bytes}
    (selection : Machine.Diagram (atFlow P g) (atMach P ref))
    (execution : Machine.Diagram (atMach P ref) (atHost P o u bs))
    (matchesRef : sameVirtual ev.selected ref = true)
    (unchanged : virtualChanges ev.selected ev.changes = true)
    (allocated : finishMach o u g ev = .ok last)
    (emitted : Load.emit o.link.arch last = some bs) :
    BackendProof P o u g bs (.optimizing ev) := by
  have first : Mach.machine ev.selected = Mach.machine ref := sameVirtual_machine matchesRef _
  have final : Mach.machine ev.selected = Mach.machine last :=
    (finish_facts allocated).steps.virtual_machine unchanged _
  refine .optimizing (ev := ev) ?_ allocated (.of_virtual unchanged P) emitted ?_
  · unfold atMach
    rw [first]
    exact selection
  · unfold atMach
    rw [← final,first]
    exact execution

end Flurry.Neo.Pipeline
