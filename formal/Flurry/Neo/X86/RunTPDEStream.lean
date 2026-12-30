import Flurry.Neo.X86.RunTPDEEval
import Flurry.Neo.Pipeline.Finite

namespace Flurry.Neo.X86.Tpde

def NoStack : TPDE.Inst → Prop
  | .load .. | .store .. | .importWord .. => False
  | _ => True

private theorem gpr_val {d : Nat} {r : Gpr} (ok : gpr d = some r) : d = r.val := by
  unfold gpr at ok
  split at ok
  · cases ok; rfl
  · contradiction

theorem instruction {i : TPDE.Inst} {j : Insn} (reg : NoStack i)
    (plan : tpdeInsn i = some j) : Implements i j := by
  cases i with
  | mov d r =>
    simp [tpdeInsn, Option.bind_eq_some_iff] at plan
    obtain ⟨rd, hd, rs, hs, rfl⟩ := plan
    rw [gpr_val hd, gpr_val hs]
    exact mov rd rs
  | zero32 d =>
    simp [tpdeInsn, Option.bind_eq_some_iff] at plan
    obtain ⟨rd, hd, rfl⟩ := plan
    rw [gpr_val hd]
    exact zero32 rd
  | mov32 d x =>
    simp [tpdeInsn, Option.bind_eq_some_iff] at plan
    obtain ⟨rd, hd, rfl⟩ := plan
    rw [gpr_val hd]
    exact mov32 rd x
  | mov64 d x =>
    simp [tpdeInsn, Option.bind_eq_some_iff] at plan
    obtain ⟨rd, hd, rfl⟩ := plan
    rw [gpr_val hd]
    exact mov64 rd x
  | rr a d r =>
    simp [tpdeInsn, Option.bind_eq_some_iff] at plan
    obtain ⟨rd, hd, rs, hs, rfl⟩ := plan
    rw [gpr_val hd, gpr_val hs]
    exact rr a rd rs
  | ri a d lo =>
    by_cases bound : lo < 2^32
    · simp [tpdeInsn, guard, bound, Option.bind_eq_some_iff] at plan
      obtain ⟨op, hop, rd, hd, rfl⟩ := plan
      rw [gpr_val hd]
      exact ri a op hop rd lo bound
    · simp [tpdeInsn, guard, bound] at plan
      contradiction
  | imul d r lo =>
    by_cases bound : lo < 2^32
    · simp [tpdeInsn, guard, bound, Option.bind_eq_some_iff] at plan
      obtain ⟨rd, hd, rs, hs, rfl⟩ := plan
      rw [gpr_val hd, gpr_val hs]
      exact imul rd rs lo bound
    · simp [tpdeInsn, guard, bound] at plan
      contradiction
  | load | store | importWord => contradiction
  | rrr => contradiction

/-- The PC invariant is relative to the full loaded image, not a fresh
machine whose PC is reset at each instruction. -/
theorem advance {i : TPDE.Inst} {j : Insn} {bs tail code : Bytes} {s : State}
    {f : Words} (cc : ABI.Conv) (args : Nat → Nat)
    (h : Implements i j) (emit : j.emit = some bs) (live : s.exit = none)
    (fetch : code.drop s.pc = bs ++ tail) (agree : Agrees f s.bank.regs) :
    ∃ t, (machineFor cc code).step s [] t ∧ code.drop t.pc = tail ∧
      t.exit = none ∧ t.mem = s.mem ∧ Agrees (i.exec (TPDE.concrete args) f) t.bank.regs := by
  obtain ⟨pos, lim, decoded⟩ := h.1 bs emit
  obtain ⟨t, evaluated, pc, ex, mem, ok⟩ :=
    h.2 args f {s with pc := s.pc + bs.length} agree
  change t.pc = s.pc + bs.length at pc
  refine ⟨t, ⟨rfl, ?_⟩, ?_, ex.trans live, mem, ok⟩
  · rw [step, live]
    simp only [fetch, dispatch, decoded, List.length_append]
    have short : tail.length < bs.length + tail.length := by omega
    have len : bs.length + tail.length ≤ tail.length + 15 := by omega
    simp only [short, len, and_self, ite_true, Nat.add_sub_cancel, evaluated]
    rfl
  · rw [pc, ← List.drop_drop, fetch, List.drop_left]

theorem finish (cc : ABI.Conv) (code : Bytes) (s : State)
    (live : s.exit = none) (fetch : code.drop s.pc = [0xc3]) :
    ∃ t, (machineFor cc code).Path s [] t ∧ t.bank.regs = s.bank.regs ∧
      (machineFor cc code).final t (.returned (.bits 64 (s.bank.regs 0))) s.mem := by
  let t := {s with pc := s.pc + 1, exit := some (.returned (.bits 64 (s.bank.regs 0)))}
  have e : (machineFor cc code).step s [] t := by
    refine ⟨rfl, ?_⟩
    simp only [step, live, fetch]
    rfl
  exact ⟨t, .single e, rfl, rfl, rfl⟩

theorem stream (cc : ABI.Conv) (code : Bytes) (args : Nat → Nat)
    {s : State} {f : Words} {body : List TPDE.Inst} {plan : List Insn} {bytes : Bytes}
    (reg : ∀ i ∈ body, NoStack i)
    (translate : body.mapM tpdeInsn = some plan) (emit : emitAll plan = some bytes)
    (live : s.exit = none) (fetch : code.drop s.pc = bytes ++ [0xc3])
    (agree : Agrees f s.bank.regs) :
    ∃ t, (machineFor cc code).Path s [] t ∧
      Agrees (TPDE.execute (TPDE.concrete args) f body) t.bank.regs ∧
      (machineFor cc code).final t (.returned (.bits 64 (t.bank.regs 0))) s.mem := by
  induction body generalizing s f plan bytes with
  | nil =>
    cases translate
    cases emit
    obtain ⟨t, path, regs, done⟩ := finish cc code s live fetch
    refine ⟨t, path, ?_, ?_⟩
    · rw [regs]; exact agree
    · rw [regs]; exact done
  | cons i is ih =>
    simp [List.mapM_cons, Option.bind_eq_some_iff] at translate
    obtain ⟨j, hj, js, hjt, rfl⟩ := translate
    simp [emitAll, Option.bind_eq_some_iff] at emit
    obtain ⟨bs, hb, more, hm, rfl⟩ := emit
    rw [List.append_assoc] at fetch
    obtain ⟨t, step, next, runs, mem, eq⟩ :=
      advance cc args (instruction (reg i List.mem_cons_self) hj) hb live fetch agree
    obtain ⟨u, tail, agrees, final⟩ :=
      ih (fun k hk => reg k (List.mem_cons_of_mem _ hk)) hjt hm runs next eq
    exact ⟨u, .next step tail, agrees, final.1, final.2.trans mem⟩

theorem run (cc : ABI.Conv) (args : Nat → Nat)
    {s : State} {f : Words} {body : List TPDE.Inst} {bytes : Bytes}
    (reg : ∀ i ∈ body, NoStack i)
    (emit : emitTPDE body = some bytes)
    (live : s.exit = none) (pc : s.pc = 0) (agree : Agrees f s.bank.regs) :
    ∃ t, (machineFor cc (bytes ++ [0xc3])).Path s [] t ∧
      Agrees (TPDE.execute (TPDE.concrete args) f body) t.bank.regs ∧
      (machineFor cc (bytes ++ [0xc3])).final t (.returned (.bits 64 (t.bank.regs 0))) s.mem := by
  obtain ⟨plan, trans, _⟩ := emitTPDE_sound emit
  cases enc : emitAll plan with
  | none => simp [emitTPDE, trans, checkedEmit, enc] at emit
  | some bs =>
    have he : bs = bytes := by
      by_cases ok : audit plan bs [] = true
      · simpa [emitTPDE, trans, checkedEmit, enc, ok] using emit
      · simp [emitTPDE, trans, checkedEmit, enc, ok] at emit
    subst bs
    exact stream cc _ args reg trans enc live (by rw [pc, List.drop_zero]) agree

theorem execute (cc : ABI.Conv) (args : Nat → Nat) (v : Nat)
    {s : State} {f : Words} {body : List TPDE.Inst} {bytes : Bytes}
    (reg : ∀ i ∈ body, NoStack i)
    (emit : emitTPDE body = some bytes)
    (live : s.exit = none) (pc : s.pc = 0) (agree : Agrees f s.bank.regs)
    (result : TPDE.execute (TPDE.concrete args) f body (.reg 0) = some v) :
    (machineFor cc (bytes ++ [0xc3])).Complete s
      {exit := .returned (.bits 64 v), mem := s.mem} := by
  obtain ⟨t, path, post, done⟩ := run cc args reg emit live pc agree
  have ret : t.bank.regs 0 = v := (post 0 v result).1
  rw [← ret]
  exact ⟨t,path,done⟩

end Flurry.Neo.X86.Tpde
