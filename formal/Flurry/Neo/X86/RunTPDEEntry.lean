import Flurry.Neo.X86.RunTPDEStream
import Flurry.Neo.TPDE.Connect

namespace Flurry.Neo.X86.Tpde

theorem param_small (cfg : TPDE.Config) : ∀ r ∈ cfg.paramRegs, r < 16 := by
  unfold TPDE.Config.paramRegs
  cases cfg.arch <;> cases cfg.cc <;> decide

theorem deliver_args (cfg : TPDE.Config) (args : Nat → Nat) (ports : List Flow.Val)
    (k : Nat) (s : State) (f : Words) (agree : Agrees f s.bank.regs)
    (bound : k + ports.length ≤ cfg.paramRegs.length) :
    ∃ t, deliver s (cfg.paramRegs.drop k) (TPDE.actuals args (ports.zipIdx k)) = some t ∧
      t.pc = s.pc ∧ t.exit = s.exit ∧ t.mem = s.mem ∧
      Agrees ((List.range' k ports.length).foldl (TPDE.supply cfg (TPDE.concrete args)) f)
        t.bank.regs := by
  induction ports generalizing k s f with
  | nil => exact ⟨s, by cases cfg.paramRegs.drop k <;> rfl, rfl, rfl, rfl, agree⟩
  | cons p ports ih =>
    rw [List.length_cons] at bound
    have slot : k < cfg.paramRegs.length := by omega
    let r := cfg.paramRegs[k]
    have small : r < 16 := param_small cfg r (List.getElem_mem slot)
    have loc : cfg.incoming k = .reg r := by
      simp [TPDE.Config.incoming, List.getElem?_eq_getElem slot, r]
    let v := TPDE.word (args k)
    have fits : v < 2^64 := word_range _
    have arg : argWord (.bits 64 v) = some (v, none) :=
      ite_eq_left ⟨by decide, by decide, fits⟩
    have same : (regOf r).val = r := Nat.mod_eq_of_lt small
    have ok : Agrees (TPDE.supply cfg (TPDE.concrete args) f k)
        (s.write (regOf r) v).bank.regs := by
      simp only [TPDE.supply, loc]
      have fresh : Agrees (TPDE.put f (.reg (regOf r).val) (some v))
          (put s.bank.regs (regOf r) v) := by
        apply agree.update
        intro y hy
        cases hy
        exact ⟨rfl, fits⟩
      rw [same] at fresh
      exact fresh
    obtain ⟨t, run, pc, ex, mem, next⟩ := ih (k+1) _ _ ok (by omega)
    refine ⟨t, ?_, pc, ex, mem, next⟩
    rw [List.drop_eq_getElem_cons slot, List.zipIdx_cons]
    change deliver s (r :: _) (.bits 64 v :: TPDE.actuals args (ports.zipIdx (k+1))) = some t
    simp [deliver, guard, small, arg, run]

/-- All remaining registers are unconstrained by the abstract file. The
proof applies to every bank a caller might supply, including live values
in registers the generated code will not read. -/
theorem entry_args {cfg : TPDE.Config} {cc : ABI.Conv}
    (supported : cc = .x86Fast ∨ cc = .sysv64) (regs : cfg.paramRegs = cc.regs.gpArgs)
    (ports : List Flow.Val) (bound : ports.length ≤ cfg.paramRegs.length)
    (args : Nat → Nat) (m : Memory) (rs : Regs) :
    ∃ s, entry cc {args := TPDE.actuals args ports.zipIdx, mem := m} rs = some s ∧
      s.pc = 0 ∧ s.exit = none ∧ s.mem = m ∧
      Agrees (TPDE.entry cfg (TPDE.concrete args) ports.length) s.bank.regs := by
  let start : State := {bank := {regs := rs}, mem := m}
  obtain ⟨s, run, pc, ex, mem, valid⟩ :=
    deliver_args cfg args ports 0 start (fun _ => none)
      (by intro r v h; contradiction) (by simpa)
  refine ⟨s, ?_, pc, ex, mem, ?_⟩
  · simp only [entry, ← regs, guard, supported, ite_true, pure_bind]
    exact run
  · rw [TPDE.entry, List.range_eq_range']
    exact valid

end Flurry.Neo.X86.Tpde
