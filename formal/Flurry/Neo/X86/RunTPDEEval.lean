import Flurry.Neo.X86.RunTPDEBytes

/-!
Only initialized TPDE registers are constrained. Untracked physical values
may be arbitrary. The relation compares complete 64-bit words, including
the upper half cleared by 32-bit definitions. No flag assumptions are needed.
-/
namespace Flurry.Neo.X86.Tpde

abbrev Words := TPDE.File Nat

def Agrees (f : Words) (rs : Regs) : Prop :=
  ∀ r : Gpr, ∀ x, f (.reg r.val) = some x → rs r = x ∧ x < 2 ^ 64

theorem Agrees.update {f : Words} {rs : Regs} (h : Agrees f rs)
    (d : Gpr) {val : Option Nat} {out : Nat}
    (written : ∀ x, val = some x → out = x ∧ x < 2 ^ 64) :
    Agrees (TPDE.put f (.reg d.val) val) (put rs d out) := by
  intro r x hx
  by_cases eq : r = d
  · subst r
    simp only [put_self]
    exact written x (by simpa using hx)
  · have ne : TPDE.Place.reg r.val ≠ .reg d.val :=
      fun e => eq (Fin.ext (TPDE.Place.reg.inj e))
    rw [put_other _ _ eq]
    rw [TPDE.put_other _ _ _ _ ne] at hx
    exact h r x hx

def Writes (s : State) (j : Insn) (d : Gpr) (x : Nat) : Prop :=
  ∃ t, s.eval j = some t ∧ t.pc = s.pc ∧ t.exit = s.exit ∧
    t.mem = s.mem ∧ t.bank.regs = put s.bank.regs d x

def Implements (i : TPDE.Inst) (j : Insn) : Prop :=
  Encoded j ∧ ∀ (args : Nat → Nat) (f : Words) (s : State), Agrees f s.bank.regs →
    ∃ t, s.eval j = some t ∧ t.pc = s.pc ∧ t.exit = s.exit ∧
      t.mem = s.mem ∧ Agrees (TPDE.Inst.exec (TPDE.concrete args) f i) t.bank.regs

theorem written {s : State} {j : Insn} {d : Gpr} {x : Nat} {f : Words}
    {v : Option Nat} (h : Agrees f s.bank.regs) (w : Writes s j d x)
    (ok : ∀ y, v = some y → x = y ∧ y < 2 ^ 64) :
    ∃ t, s.eval j = some t ∧ t.pc = s.pc ∧ t.exit = s.exit ∧
      t.mem = s.mem ∧ Agrees (TPDE.put f (.reg d.val) v) t.bank.regs := by
  obtain ⟨t, he, pc, ex, m, result⟩ := w
  exact ⟨t, he, pc, ex, m, result.symm ▸ h.update d ok⟩

theorem word_range (x : Nat) : TPDE.word x < 2^64 :=
  Nat.mod_lt _ (by decide)

theorem alu_range (a : TPDE.Alu) (x y : Nat) : a.run x y < 2^64 := by
  cases a <;> apply word_range

theorem mov (d r : Gpr) :
    Implements (.mov d.val r.val) (.rr ⟨.w64, .mov, d, r⟩) := by
  refine ⟨rr_encoded _, ?_⟩
  intro args f s h
  have w : Writes s (.rr ⟨.w64, .mov, d, r⟩) d (Size.w64.clip (s.bank.regs r)) := by
    simp [Writes, State.eval, RR.exec, alu, State.aluResult, opValue]
  apply written h w
  intro x hx
  obtain ⟨reg, bound⟩ := h r x hx
  exact ⟨by rw [reg]; exact Nat.mod_eq_of_lt bound, bound⟩

theorem zero32 (d : Gpr) :
    Implements (.zero32 d.val) (.rr ⟨.w32, .bxor, d, d⟩) := by
  refine ⟨rr_encoded _, ?_⟩
  intro args f s h
  have w : Writes s (.rr ⟨.w32, .bxor, d, d⟩) d 0 := by
    simp [Writes, State.eval, RR.exec, alu, State.aluResult, opValue, Size.clip]
  apply written h w
  intro x hx
  cases hx
  exact ⟨rfl, word_range 0⟩

theorem mov32 (d : Gpr) (x : Nat) :
    Implements (.mov32 d.val x) (.imm .w32 d (x % 2^32)) := by
  refine ⟨imm_encoded _ _ _, ?_⟩
  intro args f s h
  have w : Writes s (.imm .w32 d (x % 2^32)) d (x % 2^32) := by
    simp [Writes, State.eval, State.write, Size.clip, Size.modulus]
  apply written h w
  intro y hy
  cases hy
  exact ⟨(Nat.mod_eq_of_lt (show x % 2^32 < 2^64 by omega)).symm, word_range _⟩

theorem mov64 (d : Gpr) (x : Nat) :
    Implements (.mov64 d.val x) (.imm .w64 d (x % 2^64)) := by
  refine ⟨imm_encoded _ _ _, ?_⟩
  intro args f s h
  have w : Writes s (.imm .w64 d (x % 2^64)) d (x % 2^64) := by
    simp [Writes, State.eval, State.write, Size.clip, Size.modulus]
  apply written h w
  intro y hy
  cases hy
  exact ⟨rfl, word_range _⟩

theorem rr (a : TPDE.Alu) (d r : Gpr) :
    Implements (.rr a d.val r.val) ((fromAlu a).inst .w64 d r) := by
  constructor
  · cases a <;> first | apply imul_encoded | apply rr_encoded
  intro args f s h
  have w : Writes s ((fromAlu a).inst .w64 d r) d
      (a.run (s.bank.regs d) (s.bank.regs r)) := by
    cases a <;> simp [Writes, fromAlu, Binary.inst, Binary.op, State.eval, RR.exec, alu,
      State.aluResult, State.write, opValue, Size.clip, Size.modulus, TPDE.Alu.run, TPDE.word]
  apply written h w
  intro y hy
  cases hd : f (.reg d.val) with
  | none => simp [hd, TPDE.combine] at hy
  | some u =>
    cases hr : f (.reg r.val) with
    | none => simp [hr, hd, TPDE.combine] at hy
    | some v =>
      rw [hd, hr] at hy
      cases hy
      rw [(h d u hd).1, (h r v hr).1]
      exact ⟨rfl, alu_range a u v⟩

theorem sign_extend (lo : Nat) (bound : lo < 2^32) :
    (Rel.rel32.sign lo % (18446744073709551616 : Int)).toNat =
      TPDE.word (TPDE.signExtend32 lo) := by
  change (Rel.rel32.sign lo % (18446744073709551616 : Int)).toNat =
    TPDE.signExtend32 lo % 18446744073709551616
  unfold Rel.sign Rel.half TPDE.signExtend32
  by_cases hi : (lo : Int) ≥ 2147483648 <;> by_cases lt : lo < 2147483648 <;> simp only [hi, lt, ite_true, ite_false] <;> omega

theorem ri (a : TPDE.Alu) (op : Op) (code : (fromAlu a).op = some op)
    (d : Gpr) (lo : Nat) (bound : lo < 2^32) :
    Implements (.ri a d.val lo) (.ri .w64 op d (Rel.rel32.sign lo)) := by
  refine ⟨ri_encoded _ _ _ _, ?_⟩
  intro args f s h
  have w : Writes s (.ri .w64 op d (Rel.rel32.sign lo)) d
      (a.run (s.bank.regs d) (TPDE.word (TPDE.signExtend32 lo))) := by
    cases a <;> cases code <;>
      simp [Writes, State.eval, sign_extend lo bound, alu, State.aluResult, opValue,
        TPDE.Alu.run, TPDE.word, Size.clip, Size.modulus]
  apply written h w
  intro y hy
  cases hd : f (.reg d.val) with
  | none => simp [hd, TPDE.combine] at hy
  | some u =>
    rw [hd] at hy
    cases hy
    rw [(h d u hd).1]
    exact ⟨rfl, alu_range a u _⟩

theorem imul (d r : Gpr) (lo : Nat) (bound : lo < 2^32) :
    Implements (.imul d.val r.val lo) (.imulImm .w64 d r (Rel.rel32.sign lo)) := by
  refine ⟨imul_imm_encoded _ _ _ _, ?_⟩
  intro args f s h
  have w : Writes s (.imulImm .w64 d r (Rel.rel32.sign lo)) d
      (TPDE.Alu.mul.run (s.bank.regs r) (TPDE.word (TPDE.signExtend32 lo))) := by
    simp [Writes, State.eval, sign_extend lo bound, State.write, TPDE.Alu.run,
      TPDE.word, Size.clip, Size.modulus]
  apply written h w
  intro y hy
  cases hr : f (.reg r.val) with
  | none => simp [hr, TPDE.combine] at hy
  | some u =>
    rw [hr] at hy
    cases hy
    rw [(h r u hr).1]
    exact ⟨rfl, alu_range .mul u _⟩

end Flurry.Neo.X86.Tpde
