import Flurry.Neo.Recorded.Sum.Source

namespace Flurry.Neo.Recorded.Sum
open Machine
open Witness (input output overflow)
set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

def fault : Arch → Fault
  | .aarch64 => .abort
  | .x86_64 => .unreachable

def observed (a : Arch) (x y : Nat) (m : Memory) : Outcome :=
  if x+y < 2^64 then output (x+y) m else {exit := .trapped (fault a),mem := m}

def Runs {S : Type} (cpu : Machine S) (a : Arch) :=
  ∀ x y m, x < 2^64 → y < 2^64 →
    cpu.Starts (input x y m) ∧
      ∀ s, cpu.initial (input x y m) s → cpu.Complete s (observed a x y m)

/-- Record the terminal PC on the overflow path in addition to the raw
outcome. The x86 decoder advances first, whereas BRK retains its PC. -/
def LocatedRuns {S : Type} (cpu : Machine S) (a : Arch) (pc : S → Nat) (stop : Nat) :=
  ∀ x y m, x < 2^64 → y < 2^64 →
    cpu.Starts (input x y m) ∧ ∀ s, cpu.initial (input x y m) s →
      ∃ t, cpu.Path s (observed a x y m).trace t ∧ cpu.final t (observed a x y m).exit m ∧
        (¬ x+y < 2^64 → pc t = stop)

theorem LocatedRuns.raw {S : Type} {cpu : Machine S} {a : Arch} {pc : S → Nat} {stop : Nat}
    (run : LocatedRuns cpu a pc stop) : Runs cpu a := by
  intro x y m hx hy
  obtain ⟨starts,steps⟩ := run x y m hx hy
  refine ⟨starts,?_⟩
  intro s entry
  obtain ⟨t,path,fin,_⟩ := steps s entry
  have mem : (observed a x y m).mem = m := by unfold observed; split <;> rfl
  exact ⟨t,path,by rw [mem]; exact fin⟩

def armBytes := Load.armBytes ARM64.code

theorem arm_wire :
    ARM.assemble [.reg .adds .w64 0 0 1,.bcond 3 8,.brk 1,.jump .ret 30] =
      some armBytes := by decide

theorem arm_located : LocatedRuns (ARM.machine armBytes 0) .aarch64 ARM.State.pc 8 := by
  intro x y m hx hy
  let cpu := ARM.machine armBytes 0
  let s₀ : ARM.State := {pc := 0, mem := m}
  let s := ((s₀.put 30 ARM.retAddr).put 0 x).put 1 y
  let t := ARM.regStep s .adds .w64 0 0 1
  have init : ARM.start 0 (input x y m) = some s := by
    simp [ARM.start,ARM.argsAt,input,hx,hy,s,s₀,guard]
  refine ⟨⟨s,init⟩,?_⟩
  intro u entry
  have same : s = u := Option.some.inj (init.symm.trans entry)
  subst u
  have add : cpu.step s [] t :=
    ARM.step_assembled (s := s) (k := 0) (i := .reg .adds .w64 0 0 1) arm_wire rfl rfl rfl
  have carry : t.flags.c = decide (2^64 ≤ x+y) := by
    change decide (2^64 ≤ x % 2^64 % 2^64 + y % 2^64 % 2^64) = _
    simp only [Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy]
  have cond := ARM.step_assembled (s := t) (k := 1) (i := .bcond 3 8) arm_wire rfl rfl rfl
  unfold observed
  split
  · rename_i fits
    let b := t.branch 8
    let v := {b with done := some (.returned b.result)}
    have jump : cpu.step t [] b := by
      simp [ARM.execute,ARM.Flags.holds,carry,Nat.not_le.mpr fits] at cond
      exact cond
    have ret : cpu.step b [] v := by
      have link : b.zr 30 = ARM.retAddr := by
        change ARM.retAddr % ARM.u64 = ARM.retAddr
        decide
      change ARM.step _ b = some ([],v)
      rw [ARM.step_assembled (s := b) (k := 3) (i := .jump .ret 30) arm_wire rfl rfl rfl]
      simp only [ARM.execute,link,ite_true,v]
    refine ⟨v,.next add (.next jump (.single ret)),⟨?_,rfl⟩,fun h => False.elim (h fits)⟩
    change some (Exit.returned (.bits 64 ((((x % 2^64 + y % 2^64) % 2^64) % 2^64) % 2^64))) =
      some (.returned (.bits 64 (x+y)))
    simp only [Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy,Nat.mod_eq_of_lt fits]
  · rename_i high
    have fall : cpu.step t [] t.next := by
      simp [ARM.execute,ARM.Flags.holds,carry,Nat.le_of_not_lt high] at cond
      exact cond
    have trap : cpu.step t.next [] (t.next.fault .abort) :=
      ARM.step_assembled (s := t.next) (k := 2) (i := .brk 1) arm_wire rfl rfl rfl
    exact ⟨_,.next add (.next fall (.single trap)),⟨rfl,rfl⟩,fun _ => rfl⟩

def amdBytes := Load.x86Bytes AMD64.code

theorem conditional (s : X86.State) (pc : s.pc = 6) (live : s.exit = none)
    (carry : Bool) (cf : s.bank.flags.cf = some carry) :
    X86.step amdBytes s = some {s with pc := if carry then 9 else 8} := by
  have wire : X86.decode (amdBytes.drop 6) =
      some (.branch (.conditional 2) .rel8 1,amdBytes.drop 8) := by decide
  have len : amdBytes.length = 11 := by decide
  have flag : s.bank.flags.test 2 = some carry := cf
  simp only [X86.step,live,pc,X86.dispatch,wire]
  cases carry <;> simp [len,X86.State.eval,X86.State.branch,flag,guard]

theorem amd_located : LocatedRuns (X86.machine amdBytes) .x86_64 X86.State.pc 11 := by
  intro x y m hx hy
  let cpu := X86.machine amdBytes
  let begin := fun rs : X86.Regs =>
    (({bank := {regs := rs}, mem := m} : X86.State).write 7 x).write 6 y
  have init (rs : X86.Regs) : X86.entry .x86Fast (input x y m) rs = some (begin rs) := by
    have arg₁ : X86.argWord (.bits 64 x) = some (x,none) :=
      ite_eq_left ⟨by decide,by decide,hx⟩
    have arg₂ : X86.argWord (.bits 64 y) = some (y,none) :=
      ite_eq_left ⟨by decide,by decide,hy⟩
    simp only [X86.entry,input,ABI.Conv.regs,X86.deliver,arg₁,arg₂]
    <;> rfl
  refine ⟨⟨begin (fun _ => 0), fun _ => 0, fun _ => (by decide : 0 < 2^64), init _⟩,?_⟩
  rintro st ⟨rs,_,entry⟩
  have eq : begin rs = st := Option.some.inj ((init rs).symm.trans entry)
  subst st
  let s := begin rs
  let t := {s.write 0 (x % 2^64 % 2^64) with pc := 3}
  let u := (X86.step amdBytes t).getD t
  have mov : cpu.step s [] t := ⟨rfl,rfl⟩
  have add : cpu.step t [] u := ⟨rfl,rfl⟩
  have cf : u.bank.flags.cf = some (decide (2^64 ≤ x+y)) := by
    change some (decide (2^64 ≤ (x % 2^64 % 2^64 % 2^64) + (y % 2^64) + 0)) = _
    simp only [Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy,Nat.add_zero]
  have cond := conditional u rfl rfl _ cf
  unfold observed
  split
  · rename_i fits
    have fall : cpu.step u [] {u with pc := 8} :=
      ⟨rfl,by simpa [Nat.not_le.mpr fits] using cond⟩
    let v := {u with pc := 9,exit := some (.returned (.bits 64 (u.bank.regs 0)))}
    have ret : cpu.step {u with pc := 8} [] v := ⟨rfl,rfl⟩
    refine ⟨v,.next mov (.next add (.next fall (.single ret))),⟨?_,rfl⟩,fun h => False.elim (h fits)⟩
    change some (Exit.returned (.bits 64 ((x % 2^64 % 2^64 % 2^64 + y % 2^64 + 0) % 2^64))) =
      some (.returned (.bits 64 (x+y)))
    simp only [Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy,Nat.add_zero,Nat.mod_eq_of_lt fits]
  · rename_i high
    have jump : cpu.step u [] {u with pc := 9} :=
      ⟨rfl,by simpa [Nat.le_of_not_lt high] using cond⟩
    let v := {u with pc := 11,exit := some (.trapped .unreachable)}
    have trap : cpu.step {u with pc := 9} [] v := ⟨rfl,rfl⟩
    exact ⟨v,.next mov (.next add (.next jump (.single trap))),⟨rfl,rfl⟩,fun _ => rfl⟩

theorem arm_runs : Runs (ARM.machine armBytes 0) .aarch64 := arm_located.raw
theorem amd_runs : Runs (X86.machine amdBytes) .x86_64 := amd_located.raw

end Flurry.Neo.Recorded.Sum
