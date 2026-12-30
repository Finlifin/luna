import Flurry.Neo.Recorded.Proof
import Flurry.Neo.Recorded.Direct.AMD64
import Flurry.Neo.X86.PrivateStack

namespace Flurry.Neo.Recorded.Direct
open Pipeline Machine X86.PrivateStack
open Pipeline.Identity (Allowed Executes input output)

set_option maxRecDepth 8192
set_option maxHeartbeats 3000000

theorem x86_columns :
    AMD64.source = unit .x86_64 ∧ AMD64.lowered = columns .x86_64 false ∧
    AMD64.optimized = AMD64.lowered ∧ AMD64.path = .direct :=
  ⟨rfl,rfl,rfl,rfl⟩

def body := Load.x86Bytes AMD64.code
def cpu := machine .x86Fast body
def first (rs : X86.Regs) (x : Nat) (m : Memory) : Frame :=
  {cpu := ({bank := {regs := rs}, mem := m} : X86.State).write 7 x}

theorem delivered (rs : X86.Regs) (x : Nat) (m : Memory) (bound : x < 2^64) :
    X86.entry .x86Fast (input x m) rs = some (first rs x m).cpu := by
  have arg : X86.argWord (.bits 64 x) = some (x, none) :=
    ite_eq_left ⟨by decide, by decide, bound⟩
  simp only [X86.entry, input, ABI.Conv.regs, X86.deliver, arg]
  <;> rfl

def advance (s : Frame) := (step body s).getD s

theorem to_epilogue (s : Frame) (pc : s.cpu.pc = 7) (run : s.cpu.exit = none) :
    step body s = some {s with cpu := {s.cpu with pc := 12}} := by
  have wire : X86.decode (body.drop 7) = some (.branch .jump .rel32 0,body.drop 12) := by decide
  simp only [X86.PrivateStack.step,run,pc,X86.PrivateStack.dispatch,X86.step,X86.dispatch,wire]
  have op : (body.drop 7).head? = some 0xe9 := by decide
  have len : body.length = 17 := by decide
  simp [op,List.length_drop,len,X86.State.eval,X86.State.branch,guard]
  rfl

theorem frame_run (rs : X86.Regs) (x : Nat) (m : Memory) (bound : x < 2^64)
    (legal : ∀ r, rs r < 2^64) (space : 8 ≤ rs 4) :
    ∃ v, cpu.Path (first rs x m) [] v ∧ cpu.final v (output x m).exit m ∧
      v.cpu.bank.regs 4 = rs 4 ∧ v.cpu.bank.regs 5 = rs 5 := by
  let s := first rs x m
  let s₁ : Frame :=
    ⟨{s.cpu.write 4 (rs 4-8) with pc := 1}, [⟨rs 4-8,rs 5,none⟩]⟩
  have pushBP : cpu.step s [] s₁ := by
    refine ⟨rfl, ?_⟩
    change push s 5 = some s₁
    unfold push
    have room : 8 ≤ s.cpu.bank.regs 4 := space
    rw [ite_eq_left room]
    rfl
  let s₂ : Frame := ⟨{s₁.cpu.write 5 (((rs 4-8) % 2^64) % 2^64) with pc := 4},s₁.saved⟩
  let s₃ : Frame := ⟨{s₂.cpu.write 0 ((x % 2^64) % 2^64) with pc := 7},s₁.saved⟩
  let s₄ : Frame := ⟨{s₃.cpu with pc := 12},s₁.saved⟩
  let s₅ : Frame := ⟨{s₄.cpu.write 4 (((((rs 4-8) % 2^64) % 2^64) % 2^64) % 2^64) with pc := 15},s₁.saved⟩
  have setBP : cpu.step s₁ [] s₂ := ⟨rfl,rfl⟩
  have move : cpu.step s₂ [] s₃ := ⟨rfl,rfl⟩
  have jump : cpu.step s₃ [] s₄ := ⟨rfl,to_epilogue s₃ rfl rfl⟩
  have reset : cpu.step s₄ [] s₅ := ⟨rfl,rfl⟩
  let s₆ : Frame := ⟨{(s₅.cpu.write 4 (rs 4-8+8)).write 5 (rs 5) with pc := 16}, []⟩
  have popBP : cpu.step s₅ [] s₆ := by
    have address : s₅.cpu.bank.regs 4 = rs 4-8 := by
      change (((((rs 4 - 8) % 2^64) % 2^64) % 2^64) % 2^64) = _
      rw [Nat.mod_mod,Nat.mod_mod,Nat.mod_mod,Nat.mod_eq_of_lt (Nat.lt_of_le_of_lt (Nat.sub_le _ _) (legal 4))]
    refine ⟨rfl, ?_⟩
    change pop s₅ 5 = some s₆
    rw [pop]
    change (if s₅.cpu.bank.regs 4 = rs 4-8 then some s₆ else none) = _
    rw [ite_eq_left address]
  let v := advance s₆
  have ret : cpu.step s₆ [] v := ⟨rfl,rfl⟩
  refine ⟨v,.next pushBP (.next setBP (.next move (.next jump
    (.next reset (.next popBP (.single ret)))))),⟨?_,rfl,rfl⟩,?_,rfl⟩
  · change some (Exit.returned (.bits 64 ((x % 2^64) % 2^64))) = some (.returned (.bits 64 x))
    rw [Nat.mod_mod,Nat.mod_eq_of_lt bound]
  · exact Nat.sub_add_cancel space

theorem x86_executes : Executes cpu := by
  intro x m bound
  refine ⟨⟨first (fun _ => 16) x m, fun _ => 16, fun _ => (by decide : 16 < 2^64),
    by decide, delivered _ _ _ bound, rfl⟩, ?_⟩
  rintro ⟨state,saved⟩ ⟨rs,legal,space,entry,empty⟩
  have eq : (first rs x m).cpu = state :=
    Option.some.inj ((delivered rs _ _ bound).symm.trans entry)
  change saved = [] at empty
  subst saved state
  obtain ⟨v,path,fin,_⟩ := frame_run rs x m bound legal space
  exact ⟨v,path,fin⟩

theorem verified_x86 :
    ∃ bs, Hydrate.ELFRead.fetch .x86_64 AMD64.image "identity" = some bs ∧
      (start .x86_64).Refines
        ((machine .x86Fast (Load.x86Bytes bs)).onInputs Allowed) :=
  ⟨_,AMD64.fetched,(lower_refines .x86_64).trans
    (RecordedMach.diagram (flow_runs .x86_64 false) x86_executes (determinate _ _)).sound⟩

theorem corrupt_frame :
    let s : Frame := ⟨{bank := {regs := fun _ => 16},mem := Memory.empty},[⟨8,0,none⟩]⟩
    step [0x5d,0xc3] s = none ∧ step [0xc3] s = none :=
  ⟨rfl,rfl⟩

end Flurry.Neo.Recorded.Direct
