import Flurry.Neo.Pipeline.Behavior

namespace Flurry.Neo.Machine
variable {S T : Type} {m : Machine S}

/-- Restrict only the initial states. Reached states must still account for
every step, including traps, invalid calls and indefinite stuttering. -/
def onInputs (m : Machine S) (P : Input → Prop) : Machine S :=
  {m with initial := fun i s => P i ∧ m.initial i s}

theorem restricted_path (P : Input → Prop) {s t : S} {a : Trace} :
    (m.onInputs P).Path s a t ↔ m.Path s a t := by
  constructor <;> intro p <;> induction p with
  | nil => exact .nil _
  | next e _ ih => exact .next e ih

theorem restricted_return (P : Input → Prop) (i : Input) (o : Outcome) :
    (m.onInputs P).Returns i o ↔ P i ∧ m.Returns i o := by
  constructor
  · rintro ⟨u, ⟨t, ⟨ok, init⟩, path⟩, final⟩
    exact ⟨ok, u, ⟨t, init, (restricted_path P).mp path⟩, final⟩
  · rintro ⟨ok, u, ⟨t, init, path⟩, final⟩
    exact ⟨u, ⟨t, ⟨ok, init⟩, (restricted_path P).mpr path⟩, final⟩

/-- Initialization need not be unique. In particular an ABI may leave
unmentioned registers arbitrary. Determinacy starts after delivery. -/
structure Determinate (m : Machine S) : Prop where
  step : ∀ {s a u b v}, m.step s a u → m.step s b v → a = b ∧ u = v
  exit : ∀ {s e h x g}, m.final s e h → m.final s x g → e = x ∧ h = g
  terminal : ∀ {s e h a t}, m.final s e h → m.step s a t → False

def Complete (m : Machine S) (s : S) (o : Outcome) : Prop :=
  ∃ u, m.Path s o.trace u ∧ m.final u o.exit o.mem

namespace Determinate
variable {s u t : S} {a b : Trace} {e : Exit} {h : Memory} (d : m.Determinate)
include d

/-- Every finite path starting at the same state as a completed path
is a prefix. There is a concrete continuation to its endpoint. -/
theorem residual (p : m.Path s a u) (fin : m.final u e h) (q : m.Path s b t) :
    ∃ c, a = b ++ c ∧ m.Path t c u := by
  induction q generalizing a with
  | nil => exact ⟨a, rfl, p⟩
  | next first _ ih =>
    cases p with
    | nil => exact (d.terminal fin first).elim
    | next hd tl =>
      obtain ⟨rfl, rfl⟩ := d.step hd first
      obtain ⟨c, rfl, tail⟩ := ih tl
      exact ⟨c, (List.append_assoc ..).symm, tail⟩

theorem unique {x y : Outcome} (left : m.Complete s x) (right : m.Complete s y) :
    x = y := by
  obtain ⟨_, p, fin⟩ := left
  obtain ⟨_, q, stop⟩ := right
  obtain ⟨_, len, tail⟩ := d.residual p fin q
  cases tail with
  | next hd _ => exact (d.terminal stop hd).elim
  | nil =>
    obtain ⟨he, hm⟩ := d.exit fin stop
    change Outcome.mk x.exit x.mem x.trace = Outcome.mk y.exit y.mem y.trace
    rw [he, hm, len, List.append_nil]

omit d in
private def Leads (m : Machine S) (R : S → Tape → Prop) (s : S) : Prop :=
  ∃ a u z, m.Path s a u ∧ R u z

omit d in
private theorem unfold_leads {R : S → Tape → Prop} (prod : m.Productive R)
    (l : Leads m R s) : ∃ tr t, m.step s tr t ∧ Leads m R t := by
  obtain ⟨_, w, z, path, live⟩ := l
  cases path with
  | next first more => exact ⟨_, _, first, _, _, z, more, live⟩
  | nil =>
    obtain ⟨_, _, tail, chunk, _, rest⟩ := prod _ _ live
    cases chunk with
    | head first more => exact ⟨_, _, first, _, _, tail, more, rest⟩

theorem finite {o : Outcome} (done : m.Complete s o) (z : Tape) : ¬ m.Forever s z := by
  rintro ⟨R, prod, live⟩
  obtain ⟨w, path, term⟩ := done
  have begins : Leads m R s := ⟨[], s, z, .nil _, live⟩
  clear live
  generalize o.trace = a at path
  revert term begins
  induction path with
  | nil =>
    intro term begins
    obtain ⟨_, _, hd, _⟩ := unfold_leads prod begins
    exact d.terminal term hd
  | next first _ ih =>
    intro term begins
    obtain ⟨_, _, hd, cont⟩ := unfold_leads prod begins
    obtain ⟨rfl, rfl⟩ := d.step first hd
    exact ih term cont

theorem restrict (P : Input → Prop) : (m.onInputs P).Determinate :=
  ⟨fun l r => d.step l r, fun l r => d.exit l r, fun l r => d.terminal l r⟩

/-- Every legal entry register file must have a witness. -/
theorem refine_of_complete {src : Machine T}
    (accept : ∀ i, src.Starts i → m.Starts i)
    (deliver : ∀ i s, m.initial i s → ∃ o, src.Returns i o ∧ m.Complete s o) :
    src.Refines m where
  accepts := accept
  prefixes i a obs := by
    obtain ⟨b, _, s₀, start, path⟩ := obs
    obtain ⟨_, ⟨v, reach, _⟩, _, run, halt⟩ := deliver i s₀ start
    obtain ⟨c, eq, _⟩ := d.residual run halt path
    exact ⟨b ++ c, v, by rw [← List.append_assoc, ← eq]; exact reach⟩
  termination i o obs := by
    obtain ⟨v, ⟨s₀, start, path⟩, stop⟩ := obs
    obtain ⟨x, srcRun, tgtRun⟩ := deliver i s₀ start
    rw [d.unique (x := o) ⟨v, path, stop⟩ tgtRun]
    exact srcRun
  divergence i z obs := by
    obtain ⟨s₀, start, live⟩ := obs
    obtain ⟨_, _, run⟩ := deliver i s₀ start
    exact (d.finite run z live).elim
  stuck i _ obs := by
    obtain ⟨_, ⟨s₀, start, path⟩, noStep, noExit⟩ := obs
    obtain ⟨_, _, _, run, endState⟩ := deliver i s₀ start
    obtain ⟨_, _, more⟩ := d.residual run endState path
    cases more with
    | nil => exact (noExit ⟨_, _, endState⟩).elim
    | next hd _ => exact (noStep ⟨_, _, hd⟩).elim

end Determinate
end Flurry.Neo.Machine
