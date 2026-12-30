import Flurry.Neo.Mach.Machine

namespace Flurry.Neo.Schedule.Semantics
open Mach

/-- All transfers either terminate, jump to a block entry (including a
back-edge to the same block), or consume exactly the fetched instruction. -/
def Destination (s t : State) : Prop :=
  t.exit ≠ none ∨ t.pos = 0 ∨ (t.block = s.block ∧ t.pos = s.pos + 1)

theorem bind_args {s t : State} {ds : List Nat} {vs : List Value}
    (h : s.bindArgs ds vs = some t) : t.pos = s.pos ∧ t.block = s.block := by
  induction ds generalizing vs s with
  | nil => cases vs <;> simp [State.bindArgs] at h; subst t; exact ⟨rfl,rfl⟩
  | cons d ds ih =>
    cases vs with
    | nil => contradiction
    | cons v vs =>
      cases e : bitsOf v with
      | none => simp [State.bindArgs,e] at h
      | some n =>
        simp [State.bindArgs,e] at h
        exact ih (s := s.bindReg d n (originOf v)) h

private theorem result_pc {s t : State} {i : Inst} {v : Nat} {p : Option Ptr}
    (h : s.result i v p = some t) : t.block = s.block ∧ t.pos = s.pos + 1 := by
  unfold State.result at h
  split at h <;> cases h
  exact ⟨rfl,rfl⟩

private theorem consume_pc {s t : State} {i : Inst} (h : consumeArg s i = some t) :
    Destination s t := by
  simp [Option.bind_eq_some_iff, consumeArg] at h
  obtain ⟨_, _, _, _, _, eq, rfl⟩ := h
  exact .inr (.inr (by have val := result_pc eq; exact val))

private theorem frame_pc {s t : State} {i : Inst} (h : frameAddress s i = some t) :
    Destination s t := by
  simp [Option.bind_eq_some_iff, frameAddress] at h
  obtain ⟨_, _, _, _, _, _, eq⟩ := h
  exact .inr (.inr (result_pc eq))

private theorem select_pc {s t : State} {i : Inst} {xs : List Nat}
    (h : selectResult s i xs = some t) : Destination s t := by
  unfold selectResult at h
  dsimp only at h
  split at h <;> try contradiction
  all_goals
    obtain ⟨_, _, h⟩ := Option.bind_eq_some_iff.mp h
    try exact .inr (.inr (result_pc h))
  all_goals
    obtain ⟨_, _, h⟩ := Option.bind_eq_some_iff.mp h
    exact .inr (.inr (result_pc h))

private theorem store_pc {s t : State} {a : Access} {o : Operand}
    (h : store s a o = some t) : Destination s t := by
  by_cases e : o.role = .imm32
  · simp [store, e, Option.bind_eq_some_iff] at h
    obtain ⟨_, _, rfl⟩ := h
    exact .inr (.inr ⟨rfl,rfl⟩)
  · cases p : s.origins o.payload <;> simp [store, e, p, Option.bind_eq_some_iff] at h
    · obtain ⟨_, _, _, _, _, rfl⟩ := h
      exact .inr (.inr ⟨rfl,rfl⟩)
    · obtain ⟨_, _, _, _, _, _, rfl⟩ := h
      exact .inr (.inr ⟨rfl,rfl⟩)

private theorem access_pc {s t : State} {i : Inst} {op : MemOp}
    (h : accessStep s i op = some t) : Destination s t := by
  cases e : op.write
  · simp [Option.bind_eq_some_iff, accessStep, e, load] at h
    obtain ⟨_, _, _, _, eq⟩ := h
    exact .inr (.inr (result_pc eq))
  · simp [Option.bind_eq_some_iff, accessStep, e] at h
    obtain ⟨_, _, _, _, eq⟩ := h
    exact store_pc eq

private theorem atomic_pc {s t : State} {i : Inst} {a : AtomicAccess} {tr : Trace}
    (h : atomicStep s i a = some (tr,t)) : Destination s t := by
  cases e : a.op == 1 <;> simp [Option.bind_eq_some_iff, atomicStep, guard, e] at h
  · obtain ⟨_, _, _, _, _, _, _, _, _, eq, _, rfl⟩ := h
    exact .inr (.inr (by have val := result_pc eq; exact val))
  · obtain ⟨_, _, _, _, _, _, _, _, _, rfl⟩ := h
    exact .inr (.inr ⟨rfl,rfl⟩)

private theorem invoke_pc {s t : State} {i : Inst} {c : Invocation} {host : Host} {tr : Trace}
    (h : invoke host s i c = some (tr,t)) : Destination s t := by
  cases e : host c with
  | none => simp [invoke,e] at h
  | some out =>
    cases tail : c.tail with
    | true =>
      simp [invoke,e,tail] at h
      obtain ⟨_,rfl⟩ := h
      exact .inl (by simp [State.finish])
    | false =>
      cases k : out.exit <;> simp [Option.bind_eq_some_iff, invoke,e,tail,k] at h
      · have eq := bind_args h.1
        exact .inr (.inr ⟨eq.2, eq.1⟩)
      · obtain ⟨_,rfl⟩ := h
        exact .inl (by simp [State.finish])


private theorem jump_pc {f : Func} {s t : State} {target : Nat}
    (h : jump f s target = some t) : Destination s t := by
  simp [jump, Option.bind_eq_some_iff] at h
  obtain ⟨_, _, _, _, _, _, _, _, rfl⟩ := h
  exact .inr (.inl rfl)

private theorem control_pc {f : Func} {s t : State} {i : Inst} {xs : List Nat}
    (h : controlStep f s i xs = some t) : Destination s t := by
  unfold controlStep at h
  split at h
  · split at h
    · split at h
      · exact jump_pc h
      · cases h; exact .inr (.inr ⟨rfl,rfl⟩)
    · contradiction
  dsimp only at h
  split at h
  focus
    split at h
    · cases h; exact .inr (.inr ⟨rfl,rfl⟩)
  all_goals
    split at h <;> first
      | exact consume_pc h
      | exact frame_pc h
      | exact select_pc h
      | cases h; exact .inr (.inr ⟨rfl,rfl⟩)
      | cases h; exact .inl (by simp [State.finish])
      | split at h <;> first | exact consume_pc h | cases h; exact .inr (.inr ⟨rfl,rfl⟩)
      | obtain ⟨_, _, h⟩ := Option.bind_eq_some_iff.mp h; cases h; exact .inl (by simp [State.finish])

theorem execute_pc {f : Func} {s t : State} {i : Inst} {host : Host} {tr : Trace}
    (h : execute host f s i = some (tr,t)) : Destination s t := by
  unfold execute at h
  split at h
  · cases h; exact .inr (.inr ⟨rfl,rfl⟩)
  split at h
  · cases h; exact .inr (.inr ⟨rfl,rfl⟩)
  split at h
  · rename_i a _; exact atomic_pc (a := a) (by simpa using h)
  split at h
  · split at h
    · rename_i he
      cases h
      exact access_pc he
    · cases h; exact .inl (by simp [State.finish])
  split at h
  · rename_i c _; exact invoke_pc (host := host) (c := c) (i := i) (by simpa using h)
  obtain ⟨_, _, h⟩ := Option.bind_eq_some_iff.mp h
  split at h
  · cases h; exact .inl (by simp [State.finish])
  obtain ⟨_, ht, h⟩ := Option.bind_eq_some_iff.mp h
  cases h
  exact control_pc ht

end Flurry.Neo.Schedule.Semantics
