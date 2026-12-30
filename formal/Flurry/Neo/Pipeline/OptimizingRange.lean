import Flurry.Neo.Pipeline.OptimizingSemantics

namespace Flurry.Neo.Pipeline.Optimizing
open Machine Witness

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

/-- Delivery of two representable u64 words does not by itself imply
that a checked addition may be lowered to a wrapping instruction. -/
def Words (i : Input) : Prop :=
  ∃ x y m, i = input x y m ∧ x < 2^64 ∧ y < 2^64

theorem wrapping (a : Arch) (x y : Nat) (m : Memory) (hx : x < 2^64) (hy : y < 2^64) :
    (native a).Returns (input x y m) (output ((x+y) % 2^64) m) := by
  cases a with
  | aarch64 =>
    obtain ⟨bs, emit, run⟩ := ARM.addLeaf_returns x y hx hy m
    have eq := Option.some.inj (emit.symm.trans ARM.addLeaf_bytes)
    subst bs
    exact run
  | x86_64 =>
    let rs : X86.Regs := fun _ => 0
    let s := AMD64.entered x y m rs
    let step := fun q => (X86.step X86.Examples.image q).getD q
    let t := step s
    let u := step t
    let v := step u
    let cpu := X86.machine X86.Examples.image
    have start : X86.entry .x86Fast (input x y m) rs = some s := by
      have h₁ : X86.argWord (.bits 64 x) = some (x, none) :=
        ite_eq_left ⟨by decide, by decide, hx⟩
      have h₂ : X86.argWord (.bits 64 y) = some (y, none) :=
        ite_eq_left ⟨by decide, by decide, hy⟩
      simp only [X86.entry, input, ABI.Conv.regs, X86.deliver, h₁, h₂]
      <;> rfl
    have init : cpu.initial (input x y m) s := ⟨rs,fun _ => (by decide : 0 < 2^64),start⟩
    have first : cpu.step s [] t := ⟨rfl,rfl⟩
    have second : cpu.step t [] u := ⟨rfl,rfl⟩
    have third : cpu.step u [] v := ⟨rfl,rfl⟩
    have path : cpu.Path s [] v := .next first (.next second (.single third))
    have exit : v.exit = some (.returned (.bits 64 ((x+y) % 2^64))) := by
      change some (Exit.returned (.bits 64 ((((x % 2^64 + y % 2^64) % 2^64) % 2^64) % 2^64))) = _
      simp only [Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy, Nat.mod_mod]
    exact ⟨v,⟨s,init,path⟩,exit,rfl⟩

theorem source_traps (x y : Nat) (m : Memory) (hx : x < 2^64) (hy : y < 2^64)
    (bad : ¬x+y < 2^64) :
    (IIR.machine program).Returns (input x y m) (overflow m) := by
  have h := Lower.Function.preservation (op := .add) (s := false) lowered m x y
  have op := Lower.arithmetic .w64 .add false x y
  change IIR.Scalar.binary Lower.Arith.add.code 64 false x y =
    (if x % 2^64 + y % 2^64 < 2^64 then some (x % 2^64 + y % 2^64) else none) at op
  simp only [Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy, ite_eq_right bad] at op
  dsimp only at h
  rw [op] at h
  exact h.1

private theorem source_det (p : IIR.Program) : (IIR.machine p).Determinate where
  step l r := IIR.step_unique l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1), l.2.trans r.2.symm⟩
  terminal fin step := by
    have bad := (IIR.final_no_step fin).symm.trans step
    contradiction

/-- Within the two-word ABI domain, the sum bound is necessary and
sufficient for refinement, even if a caller selects inputs using memory. -/
theorem exact_range (a : Arch) (P : Input → Prop) (scope : ∀ i, P i → Words i) :
    ((IIR.machine program).onInputs P).Refines ((native a).onInputs P) ↔
      ∀ i, P i → InRange i := by
  constructor
  · intro ref i permitted
    obtain ⟨x,y,m,rfl,hx,hy⟩ := scope i permitted
    refine ⟨x,y,m,rfl,?_⟩
    apply Decidable.by_contra
    intro bad
    have target := (restricted_return P _ _).mpr ⟨permitted, wrapping a x y m hx hy⟩
    have src := ((restricted_return P _ _).mp (ref.termination _ _ target)).2
    obtain ⟨t,⟨s,init,run⟩,done⟩ := src
    obtain ⟨v,⟨u,entry,steps⟩,halt⟩ := source_traps x y m hx hy bad
    have same : s = u := init.trans entry.symm
    rw [← same] at steps
    have impossible := (source_det program).unique
      (x := output ((x+y) % 2^64) m) (y := overflow m) ⟨t,run,done⟩ ⟨v,steps,halt⟩
    cases impossible
  · intro narrow
    apply ((cpu_det a).restrict P).refine_of_complete
    · rintro i ⟨_, permitted, _⟩
      obtain ⟨x,y,m,rfl,h⟩ := narrow i permitted
      obtain ⟨s,init⟩ := (cpu_realizes a x y m h).1
      exact ⟨s,permitted,init⟩
    · rintro i s ⟨permitted,init⟩
      obtain ⟨x,y,m,rfl,h⟩ := narrow i permitted
      obtain ⟨v,steps,halt⟩ := (cpu_realizes a x y m h).2 s init
      exact ⟨output (x+y) m, (restricted_return P _ _).mpr
        ⟨permitted,(Witness.checked x y h m).1⟩, v, (restricted_path P).mpr steps, halt⟩

theorem missing_range (a : Arch) :
    ¬ ((IIR.machine program).onInputs Words).Refines ((native a).onInputs Words) := by
  intro ref
  have included := (exact_range a Words (fun _ h => h)).mp ref
  obtain ⟨x,y,m,eq,fits⟩ := included (input (2^64-1) 1 Memory.empty)
    ⟨_,_,_,rfl,by decide,by decide⟩
  have args := congrArg Input.args eq
  simp [input] at args
  omega

end Flurry.Neo.Pipeline.Optimizing
