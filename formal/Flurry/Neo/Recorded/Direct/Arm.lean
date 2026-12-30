import Flurry.Neo.Recorded.Proof
import Flurry.Neo.Recorded.Direct.ARM64

namespace Flurry.Neo.Recorded.Direct
open Machine Pipeline
open Pipeline.Identity (Allowed Executes input output)

set_option maxRecDepth 8192
set_option maxHeartbeats 3000000

theorem arm_columns :
    ARM64.source = unit .aarch64 ∧ ARM64.lowered = columns .aarch64 false ∧
    ARM64.optimized = ARM64.lowered ∧ ARM64.path = .direct :=
  ⟨rfl,rfl,rfl,rfl⟩

theorem arm_code : ARM.assemble [.b false 4, .jump .ret 30] =
    some (Load.armBytes ARM64.code) := by decide

theorem arm : Executes (ARM.machine (Load.armBytes ARM64.code) 0) := by
  intro x m bound
  let cpu := ARM.machine (Load.armBytes ARM64.code) 0
  let s₀ : ARM.State := {pc := 0, mem := m}
  let s := (s₀.put 30 ARM.retAddr).put 0 x
  let t := s.branch 4
  let v := {t with done := some (.returned t.result)}
  have init : ARM.start 0 (input x m) = some s := by
    simp [ARM.start, ARM.argsAt, input, bound, s, s₀, guard]
  refine ⟨⟨s,init⟩, ?_⟩
  intro u entry
  have eq : s = u := Option.some.inj (init.symm.trans entry)
  subst u
  have jump : cpu.step s [] t := by
    change ARM.step _ s = some ([], t)
    rw [ARM.step_assembled (k := 0) (i := .b false 4) arm_code rfl rfl rfl]
    rfl
  have ret : cpu.step t [] v := by
    have link : t.zr 30 = ARM.retAddr := by
      change ARM.retAddr % ARM.u64 = ARM.retAddr
      decide
    change ARM.step _ t = some ([], v)
    rw [ARM.step_assembled (k := 1) (i := .jump .ret 30) arm_code rfl rfl rfl]
    simp only [ARM.execute, link, ite_true, v]
  refine ⟨v,.next jump (.single ret),?_,rfl⟩
  change some (Exit.returned (.bits 64 (x % 2^64))) = some (.returned (.bits 64 x))
  rw [Nat.mod_eq_of_lt bound]

theorem arm_refines :
    (start .aarch64).Refines ((ARM.machine (Load.armBytes ARM64.code) 0).onInputs Allowed) :=
  (lower_refines .aarch64).trans
    (RecordedMach.diagram (flow_runs .aarch64 false) arm (Witness.armDet _)).sound

theorem verified_arm :
    ∃ bs, Hydrate.ELFRead.fetch .aarch64 ARM64.image "identity" = some bs ∧
      (start .aarch64).Refines ((ARM.machine (Load.armBytes bs) 0).onInputs Allowed) :=
  ⟨_, ARM64.fetched, arm_refines⟩

end Flurry.Neo.Recorded.Direct
