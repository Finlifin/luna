import Flurry.VC

/-! Proof-carrying selection of checks for immutable observations. Dynamic
    checks cannot create spatial permissions. Build modes do not supply proofs. -/
namespace Flurry

inductive Site where
  | asserts
  | assumes
  | synchronous
  deriving DecidableEq

def Site.canCheck (s : Site) : Prop := s = .assumes ∨ s = .synchronous

variable {α β : Type}

/-- D is the established domain of a snapshot. F is the needed fact.
    Lost evidence can establish neither F nor its negation. -/
structure Monitor (D F : α → Prop) where
  test : α → Verdict
  pass : ∀ x, D x → test x = .pass → F x
  reject : ∀ x, D x → test x = .reject → ¬ F x

inductive Finding (D F : α → Prop) where
  | proved (proof : ∀ x, D x → F x)
  | refuted (x : α) (inDomain : D x) (counterexample : ¬ F x)
  | unknown

inductive Plan (s : Site) (D F : α → Prop) where
  | proved (proof : ∀ x, D x → F x)
  | residual (allowed : s.canCheck) (monitor : Monitor D F)

inductive Resolution (s : Site) (D F : α → Prop) where
  | ready (p : Plan s D F)
  | refuted (x : α) (inDomain : D x) (counterexample : ¬ F x)
  | missing

variable {D F : α → Prop} {s : Site}

def resolve (site : Site) (finding : Finding D F) (monitor : Option (Monitor D F)) :
    Resolution site D F :=
  match finding, monitor with
  | .proved proof, _ => .ready (.proved proof)
  | .refuted x hx no, _ => .refuted x hx no
  | .unknown, none => .missing
  | .unknown, some m =>
    if h : site = .assumes ∨ site = .synchronous then .ready (.residual h m)
    else .missing

theorem static_only (no : ¬ s.canCheck) (p : Plan s D F) : ∀ x, D x → F x := by
  cases p with
  | proved pf => exact pf
  | residual h _ => exact (no h).elim

theorem assumes_checked (m : Monitor D F) :
    resolve .assumes .unknown (some m) = .ready (.residual (.inl rfl) m) := rfl

theorem assumes_missing :
    resolve .assumes (.unknown (D := D) (F := F)) none = .missing := rfl

theorem asserts_gap (m : Option (Monitor D F)) :
    resolve .asserts .unknown m = .missing := by
  cases m <;> rfl

/-- The protected action follows the check immediately. It receives only
    the original snapshot, and still needs its own access proof. -/
def protect (p : Plan s D F) (label : String) (x : α) (body : Cmd β) : Cmd β :=
  match p with
  | .proved _ => body
  | .residual _ m => .bind (.step (.check label (m.test x))) fun _ => body

def guardedPost (label : String) (fact : Prop) (entry : Heap) (q : Outcomes β) : Outcomes β :=
  fun o =>
    (fact ∧ ∃ y, q y ∧ (o = y ∨ o = y.prepend [.check label .pass])) ∨
    (∃ v, v ≠ Verdict.pass ∧ o = ⟨.stop (.failed label), entry, [.check label v]⟩)

theorem protect_stop {allowed : s.canCheck} {m : Monitor D F} {x : α}
    (failure : m.test x ≠ .pass) (label : String) (body : Cmd β) (h : Heap) :
    run (protect (.residual allowed m) label x body) h =
      [⟨.stop (.failed label), h, [.check label (m.test x)]⟩] := by
  simp [protect, run, advance, Prim.eval, failure]

/-- Promotion is exact modulo one successful check event. A proof of F
    alone does not justify erasure of an observable monitor outage. -/
theorem promote {allowed : s.canCheck} {m : Monitor D F} {x : α}
    (domain : D x) (proof : ∀ a, D a → F a) (available : m.test x ≠ .lost)
    (label : String) (body : Cmd β) (h : Heap) :
    run (protect (.residual allowed m) label x body) h =
      (run (protect (Plan.proved (s := s) proof) label x body) h).map
        (Obs.prepend [.check label .pass]) := by
  have ok : m.test x = .pass := by
    cases ht : m.test x with
    | pass => rfl
    | reject => exact (m.reject _ domain ht (proof _ domain)).elim
    | lost => exact (available ht).elim
  simp [protect, run, advance, Prim.eval, ok]

/-- Every accepted plan either stops at the named boundary without running
    the body, or establishes F and delivers the body's verified behavior. -/
theorem gradual_sound (p : Plan s D F) (label : String) (x : α) (hx : D x)
    (body : Cmd β) (h : Heap) (q : Outcomes β)
    (verify : F x → vc .all body h (fun y => y.exit ≠ .stop .fault ∧ q y)) :
    Triple (fun t => t = h) (protect p label x body) (must (guardedPost label (F x) h q)) := by
  rw [vc_must]
  intro t ht
  subst t
  rw [vc_correct]
  intro o ho
  have useBody (fact : F x) (y : Obs β) (hy : exec body h y) :
      y.exit ≠ .stop .fault ∧ q y :=
    (vc_correct .all body h _).mp (verify fact) y hy
  cases p with
  | proved pf =>
    have fact := pf _ hx
    have res := useBody fact o ho
    exact ⟨res.1, .inl ⟨fact, o, res.2, .inl rfl⟩⟩
  | residual allowed m =>
    by_cases ht : m.test x = .pass
    · have fact := m.pass _ hx ht
      simp [exec, support, protect, run, advance, Prim.eval, ht] at ho
      obtain ⟨y, hy, rfl⟩ := ho
      have res := useBody fact y hy
      exact ⟨res.1, .inl ⟨fact, y, res.2, .inr rfl⟩⟩
    · simp only [exec, support, protect_stop ht, List.mem_singleton] at ho
      subst o
      exact ⟨by simp, .inr ⟨_, ht, rfl⟩⟩

end Flurry
