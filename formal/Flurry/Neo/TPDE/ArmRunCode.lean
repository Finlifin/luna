import Flurry.Neo.TPDE.ArmRunWide

namespace Flurry.Neo.TPDE.ArmRun

/-- The logical register file is partial. Some registers are not yet
defined by TPDE. Track the return address, heap, and absence of forged
pointer origins independently of symbolic data availability. -/
structure Match (m : Memory) (f : File Nat) (s : ARM.State) : Prop where
  live : s.done = none
  mem : s.mem = m
  link : s.regs 30 = ARM.retAddr
  pureReg : ∀ r, s.origin r = none
  known : ∀ r v, f (.reg r) = some v → s.regs r = v ∧ v < 2^64

variable {m : Memory} {f : File Nat} {s t : ARM.State} {d n k x : Nat}

theorem Match.store (h : Match m f s) {a : List ARM.Inst}
    (w : Writes a s t d x) (hd : d < 30) (y : Option Nat)
    (data : ∀ v, y = some v → x = v ∧ v < 2^64) :
    Match m (put f (.reg d) y) t := by
  refine ⟨w.live, w.mem.trans h.mem, (w.other 30 (by omega)).1.trans h.link, ?_, ?_⟩
  · intro r
    by_cases hr : r = d
    · subst r; exact w.origin
    · exact (w.other r hr).2.trans (h.pureReg r)
  · intro r v hv
    by_cases hr : r = d
    · subst r
      rw [put_here] at hv
      exact ⟨w.value.trans (data v hv).1, (data v hv).2⟩
    · rw [put_other _ _ _ _ (by simp [hr])] at hv
      exact ⟨(w.other r hr).1.trans (h.known r v hv).1, (h.known r v hv).2⟩

theorem Match.offset (h : Match m f s) (r : Nat) (off : Int) :
    s.atOffset r off = none := by simp [ARM.State.atOffset, h.pureReg]

theorem Match.noOrigin (h : Match m f s) (r : Nat) :
    s.originOf r = none := by simp [ARM.State.originOf, h.offset]

def selected (a : Alu) (d n k : Nat) : ARM.Inst :=
  match a with
  | .add => .reg .add .w64 d n k
  | .sub => .reg .sub .w64 d n k
  | .mul => .mulAcc false d n k 31
  | .bitAnd => .reg .andReg .w64 d n k
  | .bitOr => .reg .orr .w64 d n k
  | .bitXor => .reg .eor .w64 d n k

theorem rrr_select (total : Nat) (a : Alu) (hd : d < 30) (hn : n < 30) (hk : k < 30) :
    armTemplate total (.rrr a d n k) = some [selected a d n k] := by
  have dd : d < 31 := by omega
  have nn : n < 31 := by omega
  have kk : k < 31 := by omega
  cases a <;> simp [armTemplate, selected, Alu.op, ARM.tpdeInt, guard, dd, nn, kk]

def result (a : Alu) (x y : Nat) : Nat :=
  match a with
  | .add => ARM.regValue .add .w64 x y
  | .sub => ARM.regValue .sub .w64 x y
  | .mul => ARM.sumBits .w64 false 0 (x * y)
  | .bitAnd => ARM.regValue .andReg .w64 x y
  | .bitOr => ARM.regValue .orr .w64 x y
  | .bitXor => ARM.regValue .eor .w64 x y

theorem result_agrees (a : Alu) {u v : Nat} (hu : u < 2^64) (hv : v < 2^64) :
    result a u v % ARM.u64 = a.run u v := by
  cases a <;> simp [result, ARM.regValue, ARM.sumBits, ARM.modulus, ARM.Width.bits,
    ARM.u64, Alu.run, word, Nat.mod_eq_of_lt hu, Nat.mod_eq_of_lt hv]

theorem Match.rrr (h : Match m f s) (a : Alu) (hd : d < 30)
    (hn : n < 30) (hk : k < 30) :
    ∃ t, Writes [selected a d n k] s t d (result a (s.regs n) (s.regs k) % ARM.u64) := by
  have one : ARM.execute s (selected a d n k) =
      ([], s.next.write .w64 d (result a (s.regs n) (s.regs k))) := by
    have nn : n ≠ 31 := by omega
    have kk : k ≠ 31 := by omega
    have dd : d ≠ 31 := by omega
    cases a <;> simp only [selected, ARM.execute, ARM.regStep, ARM.State.zr, ite_eq_right nn,
      ite_eq_right kk, ite_true, h.offset, h.noOrigin, result, ARM.State.write, ite_eq_right dd]
    all_goals rfl
  exact ⟨_, writes_word h.live (by omega) one⟩

theorem Match.move (h : Match m f s) (hd : d < 30) (hn : n < 30) :
    ∃ t, Walk (ARM.move d n) s t ∧ Match m (put f (.reg d) (f (.reg n))) t := by
  unfold ARM.move
  split
  · rename_i eq
    subst n
    have id : put f (.reg d) (f (.reg d)) = f := by
      funext p
      by_cases he : p = .reg d <;> simp [he,put]
    rw [id]
    exact ⟨s, .nil _, h⟩
  · have one : ARM.execute s (.reg .orr .w64 d 31 n) =
        ([], s.next.write .w64 d (ARM.regValue .orr .w64 0 (s.regs n))) := by
      simp only [ARM.execute, ARM.regStep, ARM.State.zr, ite_eq_right (by omega : n ≠ 31),
        ite_true, h.noOrigin, ARM.State.write, ite_eq_right (by omega : d ≠ 31)]
      rfl
    have w := writes_word h.live (by omega) one
    refine ⟨_, w.walk, h.store w hd _ ?_⟩
    intro v hv
    obtain ⟨eq, bound⟩ := h.known n v hv
    refine ⟨?_,bound⟩
    simp [ARM.regValue, ARM.modulus, ARM.Width.bits, eq, ARM.u64,
      Nat.mod_eq_of_lt bound]

theorem allocable {r : Nat} (bound : r < 32) (bit : Nat.testBit 0x1ff8ffff r = true) :
    r < 30 := by
  by_cases ok : r < 30
  · exact ok
  have h : r = 30 ∨ r = 31 := by omega
  rcases h with rfl|rfl <;> contradiction


theorem Match.rrr_effect (h : Match m f s) (a : Alu) (hd : d < 30)
    (hn : n < 30) (hk : k < 30) (args : Nat → Nat) :
    ∃ t, Walk [selected a d n k] s t ∧
      Match m (Inst.exec (concrete args) f (.rrr a d n k)) t := by
  obtain ⟨t, w⟩ := h.rrr a hd hn hk
  refine ⟨t, w.walk, h.store w hd _ ?_⟩
  intro v hv
  change combine a.run (f (.reg n)) (f (.reg k)) = some v at hv
  cases left : f (.reg n) with
  | none => simp [left, combine] at hv
  | some l =>
    cases right : f (.reg k) with
    | none => simp [left, right, combine] at hv
    | some r =>
      simp only [left, right, combine, Option.some.injEq] at hv
      obtain ⟨el, bl⟩ := h.known n l left
      obtain ⟨er, br⟩ := h.known k r right
      rw [el, er]
      have final := (result_agrees a bl br).trans hv
      exact ⟨final, by rw [← final]; exact Nat.mod_lt _ (by decide : 0 < ARM.u64)⟩

theorem Match.constant (h : Match m f s) (v : Nat) (hd : d < 30)
    (args : Nat → Nat) :
    ∃ t, Walk (ARM.materialize d v) s t ∧
      Match m (Inst.exec (concrete args) f (.mov64 d v)) t := by
  obtain ⟨t,w⟩ := materialize s h.live d (by omega) v
  refine ⟨t,w.walk,h.store w hd _ ?_⟩
  intro y hy
  have eq : word v = y := Option.some.inj hy
  exact ⟨eq, by rw [← eq]; exact Nat.mod_lt _ (by decide)⟩

/-- The argument file is initialized in exactly the order in which the
entry machine consumes its words. No register not assigned by this
delivery is assumed to carry an argument. -/
theorem argument_register (c : Config) (arm : c.arch = .aarch64) :
    c.paramRegs = List.range c.paramRegs.length ∧ c.paramRegs.length ≤ 8 := by
  cases c with
  | mk arch cc lim =>
    change arch = _ at arm
    subst arch
    cases cc <;> exact ⟨rfl, by simp [Config.paramRegs]⟩

theorem transfer (c : Config) (arm : c.arch = .aarch64)
    (i : Nat) (bound : i < c.paramRegs.length) : c.incoming i = .reg i := by
  have onReg : c.paramRegs[i]? = some i := by
    rw [(argument_register c arm).1]
    simp [bound]
  simp [Config.incoming, onReg]

theorem Match.deliver (h : Match m f s) (i : Nat) (hi : i < 8) (v : Nat) :
    Match m (put f (.reg i) (some (word v))) (s.put i (word v)) := by
  have ne : 30 ≠ i := by omega
  refine ⟨h.live, h.mem, ?_, ?_, ?_⟩
  · simp [ARM.State.put, ne, h.link]
  · intro r; simp [ARM.State.put, h.pureReg]
  · intro r x hx
    by_cases eq : r = i
    · subst r
      rw [put_here] at hx
      cases hx
      exact ⟨by simp [ARM.State.put, word, ARM.u64], Nat.mod_lt _ (by decide)⟩
    · simp [put, eq] at hx
      simpa [ARM.State.put, eq] using h.known r x hx

end Flurry.Neo.TPDE.ArmRun
