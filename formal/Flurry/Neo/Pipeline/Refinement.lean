import Flurry.Neo.Pipeline.Witness
import Flurry.Neo.Pipeline.Finite

namespace Flurry.Neo.Witness
open Machine

/-- Bound inferred outside this leaf. An unchecked add does not implement
the source expression for arbitrary input. -/
def InRange (i : Input) : Prop :=
  ∃ x y m, i = input x y m ∧ x+y < 2^64

def source := (IIR.machine program).onInputs InRange
def flow := (Flow.machine graph).onInputs InRange

theorem armDet (code : List Nat) : (ARM.machine code 0).Determinate where
  step l r := ARM.step_unique l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1), l.2.symm.trans r.2⟩
  terminal fin step := ARM.cannot_step_after_exit (by rw [fin.1]; simp) step

theorem x86Det (code : X86.Bytes) : (X86.machine code).Determinate where
  step l r := X86.step_unique _ l r
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1), l.2.symm.trans r.2⟩
  terminal fin step := by
    have h := (X86.step_terminal fin.1 code).symm.trans step.2
    contradiction

theorem flowDet : (Flow.machine graph).Determinate where
  step l r := Flow.deterministic l r
  exit l r := Prod.mk.inj (Option.some.inj (l.symm.trans r))
  terminal fin step := by
    have h := (Flow.halted_no_step fin).symm.trans step
    contradiction

/-- Quantify over the *actual* initial states. This includes arbitrary
values in every x86 caller register left untouched by argument delivery. -/
def Realizes {S : Type} (target : Machine S) : Prop :=
  ∀ x y m, x+y < 2^64 →
    target.Starts (input x y m) ∧
    ∀ s, target.initial (input x y m) s → target.Complete s (output (x+y) m)

theorem implements {S T : Type} {src : Machine S} {dst : Machine T}
    (sourceRun : ∀ x y m, x+y < 2^64 → src.Returns (input x y m) (output (x+y) m))
    (det : dst.Determinate) (runs : Realizes dst) :
    (src.onInputs InRange).Refines (dst.onInputs InRange) := by
  apply (det.restrict InRange).refine_of_complete
  · rintro _ ⟨_, ⟨x, y, m, rfl, h⟩, _⟩
    obtain ⟨s, init⟩ := (runs x y m h).1
    exact ⟨s, ⟨x, y, m, rfl, h⟩, init⟩
  · rintro _ s ⟨⟨x, y, m, rfl, h⟩, init⟩
    obtain ⟨t, path, done⟩ := (runs x y m h).2 s init
    exact ⟨output (x+y) m,
      (restricted_return _ _ _).mpr ⟨⟨x, y, m, rfl, h⟩, sourceRun x y m h⟩,
      t, (restricted_path _).mpr path, done⟩

theorem lowered_refines : source.Refines flow := by
  apply implements (src := IIR.machine program) (fun x y m h => (checked x y h m).1) flowDet
  intro x y m h
  obtain ⟨t, ⟨s, init, path⟩, done⟩ := (checked x y h m).2
  refine ⟨⟨s, init⟩, ?_⟩
  intro u start
  have eq : s = u := init.2.symm.trans start.2
  subst u
  exact ⟨t, path, done⟩

theorem armRealizes : Realizes (ARM.machine ARM.addBytes 0) := by
  intro x y mem h
  obtain ⟨bs, he, t, ⟨s, init, path⟩, done⟩ :=
    ARM.addLeaf_returns x y (by omega) (by omega) mem
  have eq : bs = ARM.addBytes := Option.some.inj (he.symm.trans ARM.addLeaf_bytes)
  subst bs
  rw [Nat.mod_eq_of_lt h] at done
  refine ⟨⟨s, init⟩, ?_⟩
  intro u start
  have same : s = u := Option.some.inj (init.symm.trans start)
  subst u
  exact ⟨t, path, done⟩

namespace AMD64
open X86

def entered (x y : Nat) (m : Memory) (rs : Regs) : State :=
  let s : State := { bank := { regs := rs }, mem := m }
  (s.write 7 x).write 6 y

theorem entry_eq (x y : Nat) (m : Memory) (rs : Regs) (fits : x+y < 2^64) :
    entry .x86Fast (input x y m) rs = some (entered x y m rs) := by
  have hx : argWord (.bits 64 x) = some (x, none) := ite_eq_left ⟨by decide, by decide, by omega⟩
  have hy : argWord (.bits 64 y) = some (y, none) := ite_eq_left ⟨by decide, by decide, by omega⟩
  simp only [entry, input, ABI.Conv.regs, deliver, hx, hy]
  <;> rfl

set_option maxRecDepth 8192 in
theorem completes (x y : Nat) (m : Memory) (rs : Regs) (fits : x+y < 2^64) :
    (machine Examples.image).Complete (entered x y m rs) (output (x+y) m) := by
  let s := entered x y m rs
  let stepOrSame := fun q => (X86.step Examples.image q).getD q
  let t := stepOrSame s
  let u := stepOrSame t
  let v := stepOrSame u
  let cpu := machine Examples.image
  have first : cpu.step s [] t := ⟨rfl, rfl⟩
  have second : cpu.step t [] u := ⟨rfl, rfl⟩
  have third : cpu.step u [] v := ⟨rfl, rfl⟩
  have result : v.exit = some (.returned (.bits 64 (x+y))) := by
    have hx : x < 2^64 := by omega
    have hy : y < 2^64 := by omega
    change some (Exit.returned (.bits 64 ((((x % 2^64 + y % 2^64) % 2^64) % 2^64) % 2^64))) = _
    simp only [Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy, Nat.mod_eq_of_lt fits]
  have path : cpu.Path s [] v := .next first (.next second (.single third))
  exact ⟨v, path, result, rfl⟩

theorem realizes : Realizes (machine Examples.image) := by
  intro x y mem fits
  refine ⟨⟨entered x y mem (fun _ => 0), (fun _ => 0), fun _ => (by decide : 0 < 2^64),
    entry_eq x y mem _ fits⟩, ?_⟩
  rintro u ⟨rs, _, h⟩
  have eq : entered x y mem rs = u := Option.some.inj ((entry_eq x y mem rs fits).symm.trans h)
  subst u
  exact completes x y mem rs fits

end AMD64

def leaf : Arch → Mach.Func
  | .x86_64 => X86.Examples.addLeaf
  | .aarch64 => ARM.addLeaf

def config (arch : Arch) : Hydrate.Config := { arch }
def linked (arch : Arch) := Load.linkLeaf (config arch) (leaf arch)
def target (arch : Arch) (bytes : Hydrate.Bytes) :=
  (Load.native arch (if arch == .x86_64 then .x86Fast else .armFast) bytes).onInputs InRange

theorem host_refines (arch : Arch) :
    ∃ bs, linked arch = some bs ∧ source.Refines (target arch bs) := by
  have flowRuns : ∀ x y m, x+y < 2^64 →
      (Flow.machine graph).Returns (input x y m) (output (x+y) m) :=
    fun x y m h => (checked x y h m).2
  cases arch with
  | aarch64 =>
    have image : (linked .aarch64).map Load.armBytes = some ARM.addBytes := Load.arm_add_image
    obtain ⟨bs, h, he⟩ := Option.map_eq_some_iff.mp image
    refine ⟨bs, h, lowered_refines.trans ?_⟩
    change flow.Refines ((ARM.machine (Load.armBytes bs) 0).onInputs InRange)
    rw [he]
    exact implements flowRuns (armDet _) armRealizes
  | x86_64 =>
    have image : (linked .x86_64).map Load.x86Bytes = some X86.Examples.image := Load.x86_add_image
    obtain ⟨bs, h, he⟩ := Option.map_eq_some_iff.mp image
    refine ⟨bs, h, lowered_refines.trans ?_⟩
    change flow.Refines ((X86.machine (Load.x86Bytes bs)).onInputs InRange)
    rw [he]
    exact implements flowRuns (x86Det _) AMD64.realizes

end Flurry.Neo.Witness
