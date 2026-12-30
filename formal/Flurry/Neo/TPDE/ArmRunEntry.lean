import Flurry.Neo.TPDE.ArmRunCode
import Flurry.Neo.Pipeline.Preservation

namespace Flurry.Neo.TPDE.ArmRun

variable {m : Memory} {f : File Nat} {s : ARM.State}
  {c : Config} {n : Nat} {p : Product} {bs : List Nat}

theorem Match.loadArgs (h : Match m f s) (arm : c.arch = .aarch64)
    (ports : List Flow.Val) (args : Nat → Nat) (k : Nat)
    (bound : k + ports.length ≤ c.paramRegs.length) :
    ∃ t, ARM.argsAt (actuals args (ports.zipIdx k)) k s = some t ∧ t.pc = s.pc ∧
      Match m ((List.range' k ports.length).foldl (supply c (concrete args)) f) t := by
  induction ports generalizing s f k with
  | nil => exact ⟨s, rfl, rfl, h⟩
  | cons port ports ih =>
    have width := (argument_register c arm).2
    rw [List.length_cons] at bound
    have hi : k < 8 := by omega
    have step : k < c.paramRegs.length := by omega
    have size : word (args k) < 2^64 := Nat.mod_lt _ (by decide)
    obtain ⟨t, finish, pc, valid⟩ :=
      ih (h.deliver k hi (args k)) (k+1) (by omega)
    refine ⟨t, ?_,pc, ?_⟩
    · simp only [List.zipIdx_cons, actuals, List.map_cons, ARM.argsAt, guard, hi,
        ite_true, pure_bind, size]
      simpa [actuals, ARM.argsAt, guard, hi, size] using finish
    · rw [List.length_cons, List.range'_succ, List.foldl_cons]
      simp only [supply, transfer c arm k step] at valid ⊢
      exact valid

theorem entry_state (arm : c.arch = .aarch64) (ports : List Flow.Val)
    (bound : ports.length ≤ c.paramRegs.length) (args : Nat → Nat) (m : Memory) :
    ∃ s, ARM.start 0 {args := actuals args ports.zipIdx, mem := m} = some s ∧
      s.pc = 0 ∧ Match m (entry c (concrete args) ports.length) s := by
  let s₀ := ({pc := 0, mem := m} : ARM.State).put 30 ARM.retAddr
  have ok : Match m (fun _ => none) s₀ := by
    refine ⟨rfl,rfl,?_,?_,?_⟩
    · change ARM.retAddr % ARM.u64 = ARM.retAddr
      decide
    · intro r; simp [s₀, ARM.State.put]
    · intro r v hv; contradiction
  obtain ⟨s, run, pc, post⟩ := ok.loadArgs arm ports args 0 (by simpa)
  refine ⟨s,run,pc,?_⟩
  rw [entry, List.range_eq_range']
  exact post

theorem Match.instruction (h : Match m f s) (arm : c.arch = .aarch64)
    (args : Nat → Nat) (i : Inst)
    (legal : i.legal c n p = true) (register : Pipeline.registerOnly i = true)
    {chunk : List ARM.Inst} (emit : armTemplate p.frame.total i = some chunk) :
    ∃ t, Walk chunk s t ∧ Match m (i.exec (concrete args) f) t := by
  cases i <;> try contradiction
  case mov d r =>
    simp only [Inst.legal, Config.masks, arm, Bool.and_eq_true, decide_eq_true_eq] at legal
    cases emit
    exact h.move (allocable legal.1.1.1 legal.1.1.2) (allocable legal.2.1 legal.2.2)
  case mov64 d v =>
    simp only [Inst.legal, Config.masks, arm, Bool.and_eq_true, decide_eq_true_eq] at legal
    cases emit
    exact h.constant v (allocable legal.1.1.1 legal.1.1.2) args
  case rrr a d r k =>
    simp only [Inst.legal, Config.masks, arm, Bool.and_eq_true, decide_eq_true_eq] at legal
    have dd := allocable legal.1.1.2.1.1 legal.1.1.2.1.2
    have rr := allocable legal.1.2.1 legal.1.2.2
    have kk := allocable legal.2.1 legal.2.2
    rw [rrr_select _ a dd rr kk] at emit
    cases emit
    exact h.rrr_effect a dd rr kk args

theorem Match.code (h : Match m f s) (arm : c.arch = .aarch64)
    (args : Nat → Nat) (code : List Inst)
    (legal : code.all (Inst.legal c n p) = true)
    (register : code.all Pipeline.registerOnly = true)
    {chunks : List (List ARM.Inst)}
    (emit : code.mapM (armTemplate p.frame.total) = some chunks) :
    ∃ t, Walk chunks.flatten s t ∧ Match m (execute (concrete args) f code) t := by
  induction code generalizing s f chunks with
  | nil =>
    cases emit
    exact ⟨s,.nil _,h⟩
  | cons i rest ih =>
    simp only [List.all_cons, Bool.and_eq_true] at legal register
    rw [List.mapM_cons] at emit
    cases head : armTemplate p.frame.total i with
    | none => simp [head] at emit
    | some chunk =>
      cases tail : rest.mapM (armTemplate p.frame.total) with
      | none => simp [head, tail] at emit
      | some more =>
        simp [head, tail] at emit
        subst chunks
        obtain ⟨t,w,post⟩ := h.instruction arm args i legal.1 register.1 head
        obtain ⟨u,w',post'⟩ := ih post legal.2 register.2 tail
        exact ⟨u,w.join w',post'⟩

end Flurry.Neo.TPDE.ArmRun
