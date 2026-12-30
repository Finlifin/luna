import Flurry.Neo.X86.RunTPDEEntry

/-! Callee-preservation is checked in the physical bank even though the
ordinary function outcome only projects the result word and memory. -/
namespace Flurry.Neo.X86.Tpde

def Protected (cfg : TPDE.Config) (r : Gpr) : Prop :=
  (cfg.masks .gp).allocable.testBit r.val = false ∨
  (cfg.masks .gp).callee.testBit r.val = true

variable {cfg : TPDE.Config} {n : Nat} {p : TPDE.Product} {r : Gpr}

theorem protected_inst (i : TPDE.Inst) (ok : i.legal cfg n p = true)
    (noSave : p.saves = []) (keep : Protected cfg r)
    (args : Nat → Nat) (f : Words) :
    i.exec (TPDE.concrete args) f (.reg r.val) = f (.reg r.val) := by
  have blocked (d : Nat) (writable : (cfg.masks .gp).allocable.testBit d = true ∧
      (cfg.masks .gp).callee.testBit d = false) : r.val ≠ d := by
    rintro rfl
    rcases keep with x | x <;> simp [x] at writable
  cases i <;>
    simp [TPDE.Inst.exec, TPDE.put] <;>
    simp only [TPDE.Inst.legal, noSave, List.contains_nil, Bool.or_false, Bool.and_eq_true,
      Bool.not_eq_true'] at ok <;>
    intro eq <;> exact (blocked _ (by grind) eq).elim

theorem protected_code (body : List TPDE.Inst)
    (legal : body.all (TPDE.Inst.legal cfg n p) = true)
    (noSave : p.saves = []) (keep : Protected cfg r)
    (args : Nat → Nat) (f : Words) :
    TPDE.execute (TPDE.concrete args) f body (.reg r.val) = f (.reg r.val) := by
  induction body generalizing f with
  | nil => rfl
  | cons i body ih =>
    simp only [List.all_cons, Bool.and_eq_true] at legal
    exact (ih legal.2 _).trans (protected_inst i legal.1 noSave keep args f)

/-- Protect all nonallocatable registers in addition to the ABI's
callee-saved ones. Seed the abstract file with just this one register.
The concrete path is independent of the choice of abstract file. -/
theorem protected_run (cc : ABI.Conv) {bytes : Bytes} {s t : State}
    (det : (machineFor cc (bytes ++ [0xc3])).Determinate)
    (reg : ∀ i ∈ p.code, NoStack i) (emit : emitTPDE p.code = some bytes)
    (legal : p.legal cfg n = true) (noSave : p.saves = []) (keep : Protected cfg r)
    (live : s.exit = none) (pc : s.pc = 0) (word : s.bank.regs r < 2^64)
    {tr : Trace} {e : Exit} {m : Memory}
    (path : (machineFor cc (bytes ++ [0xc3])).Path s tr t)
    (done : (machineFor cc (bytes ++ [0xc3])).final t e m) :
    t.bank.regs r = s.bank.regs r := by
  let f : Words := TPDE.put (fun _ => none) (.reg r.val) (some (s.bank.regs r))
  have initial : Agrees f s.bank.regs := by
    intro d x h
    by_cases eq : d = r
    · subst d
      have same : s.bank.regs r = x := by simpa [f] using h
      exact ⟨same, same ▸ word⟩
    · have ne : d.val ≠ r.val := fun e => eq (Fin.ext e)
      simp [f, TPDE.put, ne] at h
  obtain ⟨u, runPath, agrees, final⟩ := run cc (fun _ => 0) reg emit live pc initial
  obtain ⟨_, _, rest⟩ := det.residual runPath final path
  cases rest with
  | next first _ => exact (det.terminal done first).elim
  | nil =>
    have good : p.code.all (TPDE.Inst.legal cfg n p) = true :=
      (Bool.and_eq_true_iff.mp legal).2
    apply (agrees r _ _).1
    rw [protected_code p.code good noSave keep]
    exact TPDE.put_here ..

private theorem deliver_other {s t : State} {regs : List Nat} {vs : List Value}
    (absent : r.val ∉ regs) (ok : deliver s regs vs = some t) :
    t.bank.regs r = s.bank.regs r ∧ t.pc = s.pc ∧ t.exit = s.exit := by
  induction vs generalizing s regs with
  | nil => cases regs <;> cases ok <;> exact ⟨rfl,rfl,rfl⟩
  | cons v vs ih =>
    cases regs with
    | nil => contradiction
    | cons d ds =>
      simp only [List.mem_cons, not_or] at absent
      by_cases small : d < 16
      · cases arg : argWord v with
        | none => simp [deliver, guard, small, arg] at ok
        | some pair =>
          obtain ⟨x,tag⟩ := pair
          simp [deliver, guard, small, arg] at ok
          obtain ⟨regs, pc, live⟩ := ih absent.2 ok
          have ne : r ≠ regOf d := by
            intro he
            exact absent.1 ((congrArg Fin.val he).trans (Nat.mod_eq_of_lt small))
          exact ⟨regs.trans (put_other _ _ ne), pc, live⟩
      · simp [deliver, guard, small] at ok
        contradiction

/-- The ABI designates the callee saves. RSP is excluded from allocation,
and R11 is the TPDE-reserved scratch register. -/
def Kept (cc : ABI.Conv) (d : Gpr) : Prop :=
  cc.regs.gpPreserved.testBit d.val = true ∨ d = 4 ∨ d = 11

theorem kept_facts {cc : ABI.Conv} (supported : cc = .x86Fast ∨ cc = .sysv64)
    (arch : cfg.arch = .x86_64) (keep : Kept cc r) :
    r.val ∉ cc.regs.gpArgs ∧ Protected cfg r := by
  have all : ∀ (c : ABI.Conv) (call : TPDE.CallConv) (d : Gpr),
      (c = .x86Fast ∨ c = .sysv64) →
      (c.regs.gpPreserved.testBit d.val = true ∨ d = 4 ∨ d = 11) →
      d.val ∉ c.regs.gpArgs ∧
        ((TPDE.Config.masks ⟨.x86_64,call,none⟩ .gp).allocable.testBit d.val = false ∨
         (TPDE.Config.masks ⟨.x86_64,call,none⟩ .gp).callee.testBit d.val = true) := by
    intro c call
    cases c <;> cases call <;> decide
  cases cfg with
  | mk a call maxFrame =>
    cases arch
    exact all cc call r supported keep

theorem entry_other {cc : ABI.Conv} {s : State} {i : Input} {rs : Regs}
    (absent : r.val ∉ cc.regs.gpArgs) (ok : entry cc i rs = some s) :
    s.bank.regs r = rs r ∧ s.pc = 0 ∧ s.exit = none := by
  by_cases supp : cc = .x86Fast ∨ cc = .sysv64
  · by_cases empty : i.env.isEmpty = true
    · simp [entry, guard, supp, empty] at ok
      exact deliver_other absent ok
    · simp [entry, guard, supp, empty] at ok
      contradiction
  · simp [entry, guard, supp] at ok
    contradiction

end Flurry.Neo.X86.Tpde
