import Flurry.Logic

/-! A quantitative interpretation of the same traces. Bounds range over
    all reachable outcomes, including checked failures and cleanup. -/
namespace Flurry

variable {α β : Type}

def work (w : Event → Nat) (tr : List Event) : Nat := (tr.map w).sum

theorem work_append (w : Event → Nat) (a b : List Event) :
    work w (a ++ b) = work w a + work w b := by
  simp [work]

def budget (w : Event → Nat) (n : Nat) : Post α :=
  must fun o => work w o.trace ≤ n

variable {P : Assertion} {w : Event → Nat} {b d : Nat} {c e : Cmd α}

theorem budget_frame (proof : Triple P c (budget w b)) (R : Assertion) :
    Triple (P ∗ R) c (budget w b) := by
  apply consequence (frame proof R) (fun _ => id)
  rintro _ ⟨_, _, _, bound, m⟩ o ho
  obtain ⟨x, hx, ext⟩ := m.backward _ ho
  rw [← ext.trace]
  exact bound _ hx

theorem budget_choice (l : Triple P c (budget w b)) (r : Triple P e (budget w d)) :
    Triple P (.choice c e) (budget w (max b d)) := by
  apply consequence (choice l r) (fun _ => id)
  rintro _ ⟨_, _, cover, a, z⟩ o ho
  rcases (cover _).mp ho with hx | hy
  · exact Nat.le_trans (a o hx) (Nat.le_max_left _ _)
  · exact Nat.le_trans (z o hy) (Nat.le_max_right _ _)

/-- The second budget is required only after a delivered value. The
    intermediate assertion can carry the spatial precondition for k. -/
theorem budget_bind {k : α → Cmd β} {Φ : Post α}
    (first : Triple P c (fun X => Φ X ∧ budget w b X))
    (next : ∀ X, Φ X → ∀ a, X a → ∀ v, a.exit = .ok v →
      Triple (fun m => m = a.heap) (k v) (budget w d)) :
    Triple P (.bind c k) (budget w (b + d)) := by
  intro h hp
  obtain ⟨safe, post, bound⟩ := first h hp
  have each : ∀ o, exec (.bind c k) h o →
      o.exit ≠ .stop .fault ∧ work w o.trace ≤ b + d := by
    intro o ho
    obtain ⟨⟨exit, m, tr⟩, ha, hy⟩ := List.mem_flatMap.mp ho
    have cost : work w tr ≤ b := bound _ ha
    cases exit with
    | stop s =>
      simp [advance] at hy
      subst o
      exact ⟨fun e => safe _ ha (congrArg Exit.stop (Exit.stop.inj e)),
        Nat.le_trans cost (Nat.le_add_right _ _)⟩
    | ok v =>
      obtain ⟨y, mem, rfl⟩ := List.mem_map.mp hy
      obtain ⟨valid, tail⟩ := next _ post _ ha v rfl m rfl
      refine ⟨valid y mem, ?_⟩
      change work w (tr ++ y.trace) ≤ b + d
      rw [work_append]
      exact Nat.add_le_add cost (tail y mem)
  exact ⟨fun o ho => (each o ho).1, fun o ho => (each o ho).2⟩

/-- Univariate eventual domination over natural inputs. -/
def BigO (f g : Nat → Nat) : Prop :=
  ∃ C N : Nat, 0 < C ∧ ∀ n, N ≤ n → f n ≤ C * g n

def Theta (f g : Nat → Nat) : Prop := BigO f g ∧ BigO g f

/-- A sharp bound needs an admissible heap and an actual witness for
    each size, ruling out a vacuous claim over an empty precondition. -/
structure WorstCase (w : Event → Nat) (pre : Nat → Assertion) (prog : Nat → Cmd α)
    (cost : Nat → Nat) : Prop where
  upper : ∀ n, Triple (pre n) (prog n) (budget w (cost n))
  tight : ∀ n, ∃ h, pre n h ∧ may (fun o => work w o.trace = cost n) (exec (prog n) h)

theorem WorstCase.asymptotic {pre : Nat → Assertion} {prog : Nat → Cmd α}
    {cost g : Nat → Nat} (wc : WorstCase w pre prog cost) (bound : BigO cost g) :
    ∃ C N : Nat, 0 < C ∧ ∀ n, N ≤ n → Triple (pre n) (prog n) (budget w (C * g n)) := by
  obtain ⟨C, N, pos, dom⟩ := bound
  refine ⟨C, N, pos, ?_⟩
  intro n hn
  apply consequence (wc.upper n) (fun _ => id)
  exact fun _ bnd o ho => Nat.le_trans (bnd o ho) (dom _ hn)

end Flurry
