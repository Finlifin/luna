import Flurry.Neo.Core

namespace Flurry.Neo.Machine
variable {S T U : Type}

inductive Path (m : Machine S) : S → Trace → S → Prop where
  | nil (s : S) : Path m s [] s
  | next {s t u a b} : m.step s a t → Path m t b u → Path m s (a ++ b) u

/-- At least one step, even when the trace is empty. -/
inductive Plus (m : Machine S) : S → Trace → S → Prop where
  | head {s t u a b} : m.step s a t → m.Path t b u → Plus m s (a ++ b) u

section
variable {m : Machine S} {s t u : S} {a b : Trace}

theorem Path.single (h : m.step s a t) : m.Path s a t := by
  simpa using Path.next h (.nil t)

theorem Path.join (h : m.Path s a t) (k : m.Path t b u) : m.Path s (a ++ b) u := by
  induction h with
  | nil => exact k
  | next e _ ih => rw [List.append_assoc]; exact .next e (ih k)

theorem Plus.single (h : m.step s a t) : m.Plus s a t := by
  simpa using Plus.head h (.nil t)

theorem Plus.path (h : m.Plus s a t) : m.Path s a t := by
  cases h with | head e es => exact .next e es

theorem Plus.join (h : m.Plus s a t) (k : m.Path t b u) : m.Plus s (a ++ b) u := by
  cases h with
  | head e es => rw [List.append_assoc]; exact .head e (es.join k)
end

/-- The infinite run may go silent after a finite prefix. -/
inductive Tape where
  | stream (events : Nat → Event)
  | finite (events : Trace)

def Tape.push : Trace → Tape → Tape
  | [], t => t
  | a :: xs, t =>
    match push xs t with
    | .finite bs => .finite (a :: bs)
    | .stream f => .stream (fun i => match i with | 0 => a | n + 1 => f n)

theorem Tape.push_append (x y : Trace) (t : Tape) :
    push (x ++ y) t = push x (push y t) := by
  induction x with
  | nil => rfl
  | cons a xs ih => simp only [List.cons_append, push, ih]

def Productive (m : Machine S) (R : S → Tape → Prop) : Prop :=
  ∀ s t, R s t → ∃ a u tail, m.Plus s a u ∧ t = Tape.push a tail ∧ R u tail

/-- A single productive relation witnesses one consistent infinite run.
Arbitrarily long finite prefixes alone are insufficient with external choice. -/
def Forever (m : Machine S) (s : S) (t : Tape) : Prop :=
  ∃ R, m.Productive R ∧ R s t

def Starts (m : Machine S) (i : Input) : Prop := ∃ s, m.initial i s

def Reaches (m : Machine S) (i : Input) (a : Trace) (s : S) : Prop :=
  ∃ s₀, m.initial i s₀ ∧ m.Path s₀ a s

def Emits (m : Machine S) (i : Input) (a : Trace) : Prop :=
  ∃ b s, m.Reaches i (a ++ b) s

def Returns (m : Machine S) (i : Input) (o : Outcome) : Prop :=
  ∃ s, m.Reaches i o.trace s ∧ m.final s o.exit o.mem

def Diverges (m : Machine S) (i : Input) (t : Tape) : Prop :=
  ∃ s, m.initial i s ∧ m.Forever s t

def Stuck (m : Machine S) (s : S) : Prop :=
  (¬ ∃ a t, m.step s a t) ∧ (¬ ∃ x h, m.final s x h)

def Blocks (m : Machine S) (i : Input) (a : Trace) : Prop :=
  ∃ s, m.Reaches i a s ∧ m.Stuck s

/-- At this boundary private frames must already have been projected away. -/
structure Refines (src : Machine S) (dst : Machine T) : Prop where
  accepts : ∀ i, src.Starts i → dst.Starts i
  prefixes : ∀ i a, dst.Emits i a → src.Emits i a
  termination : ∀ i o, dst.Returns i o → src.Returns i o
  divergence : ∀ i t, dst.Diverges i t → src.Diverges i t
  stuck : ∀ i a, dst.Blocks i a → src.Blocks i a

namespace Refines
variable {m : Machine S} {n : Machine T} {k : Machine U}

theorem refl (m : Machine S) : m.Refines m :=
  ⟨fun _ h => h, fun _ _ h => h, fun _ _ h => h, fun _ _ h => h, fun _ _ h => h⟩

theorem trans (a : m.Refines n) (b : n.Refines k) : m.Refines k where
  accepts i h := b.accepts i (a.accepts i h)
  prefixes i t h := a.prefixes i t (b.prefixes i t h)
  termination i o h := a.termination i o (b.termination i o h)
  divergence i t h := a.divergence i t (b.divergence i t h)
  stuck i t h := a.stuck i t (b.stuck i t h)

theorem no_stuck (r : m.Refines n) (i : Input) (safe : ∀ a, ¬ m.Blocks i a) :
    ∀ a, ¬ n.Blocks i a :=
  fun a h => safe a (r.stuck i a h)

theorem preserves (r : m.Refines n) (i : Input) (post : Outcome → Prop)
    (spec : ∀ o, m.Returns i o → post o) :
    ∀ o, n.Returns i o → post o :=
  fun o h => spec o (r.termination i o h)

end Refines
end Flurry.Neo.Machine
