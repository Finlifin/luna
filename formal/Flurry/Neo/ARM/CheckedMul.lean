import Flurry.Neo.ARM.CheckedMulValue
import Flurry.Neo.ARM.Determinism

namespace Flurry.Neo.ARM.CheckedMul

/-- Cmp and Cbz forms of the skip over the BRK instruction. -/
inductive Test where
  | eq | zero

def Test.branch : Test → Inst
  | .eq => .bcond 0 8
  | .zero => .cb false .w64 17 8

def Test.skip (q : Test) (s : State) : Prop :=
  match q with
  | .eq => s.flags.z = true
  | .zero => s.zr 17 % u64 = 0

theorem Test.pass {q : Test} {s : State} (h : q.skip s) :
    execute s q.branch = ([], s.branch 8) := by
  cases q
  · change s.flags.z = true at h
    simp only [branch, execute, Flags.holds, h, ite_true]
  · change s.zr 17 % u64 = 0 at h
    change s.zr 17 % modulus .w64 = 0 at h
    simp [branch, execute, h]

theorem Test.stop {q : Test} {s : State} (h : ¬q.skip s) :
    execute s q.branch = ([], s.next) := by
  cases q
  · change ¬s.flags.z = true at h
    simp only [branch, execute, Flags.holds, ite_eq_right h]
  · change s.zr 17 % modulus .w64 ≠ 0 at h
    simp [branch, execute, h]

inductive Linear : State → List Inst → State → Prop where
  | done (s : State) : Linear s [] s
  | cons {s t u : State} {i : Inst} {rest : List Inst}
      (live : s.done = none)
      (run : execute s i = ([], t))
      (advance : t.pc = s.pc + 4)
      (tail : Linear t rest u) :
      Linear s (i :: rest) u

theorem Linear.path {s t : State} {is : List Inst} (h : Linear s is t)
    {head tail : List Inst} {bs : List Nat}
    (built : assemble (head ++ is ++ tail) = some bs)
    (pc : s.pc = 4 * head.length) :
    (machine bs 0).Path s [] t ∧ t.pc = 4 * (head ++ is).length := by
  induction h generalizing head with
  | done => exact ⟨.nil _, by simpa using pc⟩
  | @cons s t u i rest live run advance _ ih =>
    have first : (machine bs 0).step s [] t := by
      have atK : (head ++ i :: rest ++ tail)[head.length]? = some i := by
        simp [List.append_assoc]
      exact (step_assembled built live pc atK).trans (congrArg some run)
    have restBuilt : assemble ((head ++ [i]) ++ rest ++ tail) = some bs := by
      simpa [List.append_assoc] using built
    obtain ⟨path, last⟩ := ih restBuilt (by simp [advance, pc]; omega)
    exact ⟨.next first path, by simpa [List.append_assoc] using last⟩

structure Free (d n m : Nat) : Prop where
  dst : d < 31
  left : n < 31
  right : m < 31
  d16 : d ≠ 16
  d17 : d ≠ 17
  n16 : n ≠ 16
  n17 : n ≠ 17
  m16 : m ≠ 16
  m17 : m ≠ 17

def extend (w : Lower.Width) (sg : Bool) (d n : Nat) : Inst :=
  if sg then .bitfield true d n 0 (w.bits-1) else .narrow d n w.bits

def plan (w : Lower.Width) (sg : Bool) (d n m : Nat) : List Inst × Test :=
  match w with
  | .w8 | .w16 =>
    ([extend w sg 16 n, extend w sg 17 m, .mulAcc false d 16 17 31,
      .cmpExt sg (if w.bits = 8 then 0 else 1) d d], .eq)
  | .w32 =>
    if sg then ([.mulLong true d n m, .cmpExt true 2 d d], .eq)
    else ([.mulLong false d n m, .bitfield false 17 d 32 63], .zero)
  | .w64 =>
    if sg then ([.highMul true 17 n m, .mulAcc false d n m 31, .cmpAsr 17 d 63], .eq)
    else ([.highMul false 17 n m, .mulAcc false d n m 31], .zero)

def code (w : Lower.Width) (sg : Bool) (d n m : Nat) : List Inst :=
  let (ops, test) := plan w sg d n m
  ops ++ [test.branch, .brk 1]

theorem planned {d n m : Nat} (h : Free d n m) (w : Lower.Width) (sg : Bool) :
    checkedMul w.bits sg d n m = some (code w sg d n m) := by
  unfold checkedMul
  rw [show (guard (d ≠ 16 ∧ d ≠ 17 ∧ n ≠ 16 ∧ n ≠ 17 ∧ m ≠ 16 ∧ m ≠ 17) :
    Option Unit) = some () from ite_eq_left ⟨h.d16,h.d17,h.n16,h.n17,h.m16,h.m17⟩]
  cases w <;> cases sg <;> rfl

theorem emitted {f : Mach.Func} {i : Mach.Inst} {d n m : Nat} (h : Free d n m)
    (w : Lower.Width) (sg : Bool) (op : i.op = .arm .muls_checked)
    (rd : regAt f i.operands 0 = some d) (rn : regAt f i.operands 1 = some n)
    (rm : regAt f i.operands 2 = some m) (bits : immAt i.operands 3 = some (aux w sg)) :
    emitInst f i = some (code w sg d n m) := by
  have div : aux w sg / 2 = w.bits := by cases w <;> cases sg <;> rfl
  have rem : (aux w sg % 2 == 1) = sg := by cases w <;> cases sg <;> rfl
  simp [emitInst, op, rd, rn, rm, bits, regOpOf, sizeOfMem, div, rem, planned h]

private theorem extended (s : State) {w : Lower.Width} (small : w = .w8 ∨ w = .w16)
    (sg : Bool) (d n : Nat) (hd : d ≠ 31) :
    execute s (extend w sg d n) =
      ([], s.next.put d (low (operand w sg (s.zr n)))) := by
  rcases small with rfl | rfl <;> cases sg <;>
    simp only [execute, extend, State.write, ite_eq_right hd, ite_true, Bool.false_eq_true,
      ite_false] <;> congr 2 <;>
    simp [fieldValue, signExtend, low, signedField, operand, Mach.signed,
      modulus, u64, Lower.Width.bits, Width.bits] <;> omega

private theorem product_low (x y : Nat) :
    low (product .w64 true x y) = x*y % u64 := by
  unfold product
  rw [← low_mul]
  have reduce (v : Nat) : low (operand .w64 true v) = v % u64 := by
    by_cases h : v % 2^64 < 2^63
    · simp [low, operand, Mach.signed, Lower.Width.bits, signedField, u64, h] <;> omega
    · simp [low, operand, Mach.signed, Lower.Width.bits, signedField, u64, h] <;> omega
  rw [reduce, reduce, ← Nat.mul_mod]

private theorem product_nat (w : Lower.Width) (x y : Nat) :
    low (product w false x y) = (x % 2^w.bits * (y % 2^w.bits)) % u64 := by
  change low ((↑(x % 2^w.bits) : Int) * ↑(y % 2^w.bits)) = _
  rw [← Int.natCast_mul, low_of_nat]

private theorem mull (s : State) {d : Nat} (hd : d ≠ 31) (n m : Nat) (sg : Bool) :
    execute s (.mulLong sg d n m) =
      ([], s.next.put d (low (product .w32 sg (s.zr n) (s.zr m)))) := by
  cases sg
  · rw [product_nat]
    simp only [execute, Bool.false_eq_true, ite_false, State.write, ite_eq_right hd, ite_true]
    rfl
  · simp only [execute, State.write, ite_eq_right hd, ite_true]
    change ([], s.next.put d (low (product .w32 true (s.zr n) (s.zr m)) % u64)) = _
    rw [Nat.mod_eq_of_lt (low_range _)]

private theorem mul (s : State) {d : Nat} (hd : d ≠ 31) (n m : Nat) {z : Int}
    (h : s.zr n * s.zr m % u64 = low z) :
    execute s (.mulAcc false d n m 31) = ([], s.next.put d (low z)) := by
  simp only [execute, State.write, ite_eq_right hd, ite_true]
  change ([], s.next.put d ((0 + s.zr n * s.zr m) % u64 % u64)) = _
  rw [Nat.zero_add, Nat.mod_mod, h]

structure Summary (w : Lower.Width) (sg : Bool) (d n m : Nat) (s t : State) : Prop where
  linear : Linear s (plan w sg d n m).1 t
  live : t.done = none
  memory : t.mem = s.mem
  reservation : t.reservation = s.reservation
  value : t.regs d = low (product w sg (s.zr n) (s.zr m))
  fresh : t.origin d = none
  frame : ∀ k, k ≠ d → k ≠ 16 → k ≠ 17 → t.regs k = s.regs k ∧ t.origin k = s.origin k
  test : (plan w sg d n m).2.skip t ↔ fits w sg (product w sg (s.zr n) (s.zr m))

theorem narrow (s : State) (live : s.done = none) {d n m : Nat} (h : Free d n m)
    {w : Lower.Width} (small : w = .w8 ∨ w = .w16) (sg : Bool) :
    ∃ t, Summary w sg d n m s t := by
  let a := operand w sg (s.zr n)
  let b := operand w sg (s.zr m)
  let z := product w sg (s.zr n) (s.zr m)
  let u := s.next.put 16 (low a)
  let v := u.next.put 17 (low b)
  let r := v.next.put d (low z)
  let t := {r.next with flags := sumFlags .w64 true (low z) (fieldValue sg (low z) 0 (w.bits-1))}
  have hd : d ≠ 31 := Nat.ne_of_lt h.dst
  have right : u.zr m = s.zr m := by simp [u, State.zr, State.put, State.next, h.m16]
  have mulEq : v.zr 16 * v.zr 17 % u64 = low z := by
    simp [v, u, State.zr, State.put, State.next, Nat.mod_eq_of_lt (low_range _)]
    exact low_mul a b
  have value : r.regs d = low z := by
    simp [r, State.put, Nat.mod_eq_of_lt (low_range _)]
  have tw : 8 * 2^(if w.bits = 8 then 0 else 1) = w.bits := by
    rcases small with rfl | rfl <;> rfl
  have cmp : execute r (.cmpExt sg (if w.bits = 8 then 0 else 1) d d) = ([], t) := by
    simp only [execute, State.zr, ite_eq_right hd, value, tw, t]
  refine ⟨t, ?_, live, rfl, rfl, value, ?_, ?_, ?_⟩
  · have pp : (plan w sg d n m).1 =
        [extend w sg 16 n, extend w sg 17 m, .mulAcc false d 16 17 31,
          .cmpExt sg (if w.bits = 8 then 0 else 1) d d] := by
      rcases small with rfl | rfl <;> rfl
    rw [pp]
    have second : execute u (extend w sg 17 m) = ([], v) := by
      rw [extended u small sg _ _ (by decide), right]
    exact .cons live (extended s small sg 16 n (by decide)) rfl
      (.cons live second rfl (.cons live (mul v hd 16 17 mulEq) rfl
        (.cons live cmp rfl (.done _))))
  · simp [t, r, State.next, State.put]
  · intro k hd h16 h17
    simp [t, r, v, u, State.next, State.put, hd, h16, h17]
  · have eq : (plan w sg d n m).2 = .eq := by rcases small with rfl | rfl <;> rfl
    rw [eq]
    exact extension_check w (by rcases small with rfl | rfl <;> decide) sg (s.zr n) (s.zr m)

theorem long (s : State) (live : s.done = none) {d n m : Nat} (h : Free d n m)
    (sg : Bool) : ∃ t, Summary .w32 sg d n m s t := by
  let z := product .w32 sg (s.zr n) (s.zr m)
  let u := s.next.put d (low z)
  have hd : d ≠ 31 := Nat.ne_of_lt h.dst
  have val : u.regs d = low z := by simp [u, State.put, Nat.mod_eq_of_lt (low_range _)]
  have zr : u.zr d = low z := by rw [State.zr, ite_eq_right hd, val]
  have first : execute s (.mulLong sg d n m) = ([], u) := mull s hd n m sg
  cases sg
  · let t := u.next.put 17 (fieldValue false (low z) 32 63)
    have shift : execute u (.bitfield false 17 d 32 63) = ([], t) := by
      rw [execute, zr]
      have hr : fieldValue false (low z) 32 63 < modulus .w64 := low_range _
      simp only [State.write, show (17 : Nat) ≠ 31 by decide, ite_false, ite_true,
        Nat.mod_eq_of_lt hr, t]
    refine ⟨t, .cons live first rfl (.cons live shift rfl (.done t)), live, rfl, rfl,
      ?_, ?_, ?_, ?_⟩
    · change t.regs d = low z
      simp only [t, State.put, ite_eq_right h.d17, State.next, val]
    · simp [t, u, State.next, State.put, h.d17]
    · intro k hk _ h17
      simp [t, u, State.next, State.put, hk, h17]
    · change t.zr 17 % u64 = 0 ↔ fits .w32 false z
      simp only [t, State.zr, show (17 : Nat) ≠ 31 by decide, ite_false,
        State.put, ite_true, Nat.mod_mod]
      exact unsigned_long_check (s.zr n) (s.zr m)
  · let t := { u.next with flags := sumFlags .w64 true (low z) (fieldValue true (low z) 0 31) }
    have cmp : execute u (.cmpExt true 2 d d) = ([], t) := by
      rw [execute, zr, val]
    refine ⟨t, .cons live first rfl (.cons live cmp rfl (.done t)), live, rfl, rfl,
      val, ?_, ?_, ?_⟩
    · simp [t, u, State.next, State.put]
    · intro k hk _ _
      simp [t, u, State.next, State.put, hk]
    · exact extension_check .w32 (by decide) true (s.zr n) (s.zr m)

theorem wide (s : State) (live : s.done = none) {d n m : Nat} (h : Free d n m)
    (sg : Bool) (hx : s.zr n < u64) (hy : s.zr m < u64) :
    ∃ t, Summary .w64 sg d n m s t := by
  let z := product .w64 sg (s.zr n) (s.zr m)
  let full := if sg then signedField (u64 * u64) z else s.zr n * s.zr m
  let top := full / u64 % u64
  let u := s.next.put 17 top
  let v := u.next.put d (low z)
  have hd : d ≠ 31 := Nat.ne_of_lt h.dst
  have val : v.regs d = low z := by simp [v, State.put, Nat.mod_eq_of_lt (low_range _)]
  have zr : v.zr d = low z := by rw [State.zr, ite_eq_right hd, val]
  have high : v.zr 17 = top := by
    simp [v, u, State.zr, State.put, State.next, Ne.symm h.d17, top]
  have first : execute s (.highMul sg 17 n m) = ([], u) := by
    cases sg <;> rfl
  have lowEq : u.zr n * u.zr m % u64 = low z := by
    have left : u.zr n = s.zr n := by simp [u, State.zr, State.put, State.next, h.n17]
    have right : u.zr m = s.zr m := by simp [u, State.zr, State.put, State.next, h.m17]
    rw [left, right]
    unfold z
    cases sg
    · rw [product_nat]
      exact Nat.mul_mod _ _ u64
    · exact (product_low _ _).symm
  have second : execute u (.mulAcc false d n m 31) = ([], v) := mul u hd n m lowEq
  have frame : ∀ k, k ≠ d → k ≠ 16 → k ≠ 17 → v.regs k = s.regs k ∧ v.origin k = s.origin k := by
    intro k hk _ h17
    simp [v, u, State.next, State.put, hk, h17]
  have fresh : v.origin d = none := by simp [v, State.put]
  cases sg
  · refine ⟨v, .cons live first rfl (.cons live second rfl (.done v)),
      live, rfl, rfl, val, fresh, frame, ?_⟩
    change v.zr 17 % u64 = 0 ↔ fits .w64 false z
    rw [high]
    simp only [top, full, Bool.false_eq_true, ite_false, Nat.mod_mod]
    exact unsigned_high_check _ _ hx hy
  · let t := { v.next with flags := sumFlags .w64 true top (signedField u64 (signed .w64 (low z) / 2^63)) }
    have cmp : execute v (.cmpAsr 17 d 63) = ([], t) := by
      rw [execute, zr, high]
    exact ⟨t, .cons live first rfl (.cons live second rfl (.cons live cmp rfl (.done t))),
      live, rfl, rfl, val, fresh, frame, signed_high_check (s.zr n) (s.zr m)⟩

theorem summary (s : State) (live : s.done = none) {d n m : Nat} (h : Free d n m)
    (w : Lower.Width) (sg : Bool) (hx : s.zr n < u64) (hy : s.zr m < u64) :
    ∃ t, Summary w sg d n m s t := by
  cases w with
  | w8 => exact narrow s live h (.inl rfl) sg
  | w16 => exact narrow s live h (.inr rfl) sg
  | w32 => exact long s live h sg
  | w64 => exact wide s live h sg hx hy

/-- The branch and the trap are decoded from their positions in the
assembled image. The caller can supply arbitrary code around this pair. -/
theorem branch_path {head tail : List Inst} {bs : List Nat} (q : Test)
    (built : assemble (head ++ [q.branch, .brk 1] ++ tail) = some bs)
    (s : State) (live : s.done = none) (pc : s.pc = 4 * head.length) :
    (q.skip s → (machine bs 0).Path s [] (s.branch 8)) ∧
    (¬q.skip s → (machine bs 0).Path s [] (s.next.fault .abort)) := by
  have atB : (head ++ [q.branch, .brk 1] ++ tail)[head.length]? = some q.branch := by
    simp [List.append_assoc]
  have atT : (head ++ [q.branch, .brk 1] ++ tail)[head.length + 1]? = some (.brk 1) := by
    simp [List.append_assoc]
  have run := step_assembled built live pc atB
  constructor
  · intro pass
    exact .single (run.trans (congrArg some (Test.pass pass)))
  · intro stop
    have pc' : s.next.pc = 4 * (head.length + 1) := by simp [State.next, pc]; omega
    have trap := step_assembled (s := s.next) built live pc' atT
    have atStop : (machine bs 0).step s [] s.next :=
      run.trans (congrArg some (Test.stop stop))
    have atTrap : (machine bs 0).step s.next [] (s.next.fault .abort) := trap
    exact .next atStop (.single atTrap)

/-- BRK #1 is shared with explicit runtime traps. The raw architectural
outcome is abort. The Mach overflow reason is determined by this site,
not by reclassifying BRK #1 globally. The success value is the physical
register value, including sign extension when required. -/
structure Result (w : Lower.Width) (sg : Bool) (d n m : Nat) (s t : State) : Prop where
  memory : t.mem = s.mem
  reservation : t.reservation = s.reservation
  frame : ∀ k, k ≠ d → k ≠ 16 → k ≠ 17 → t.regs k = s.regs k ∧ t.origin k = s.origin k
  result :
    (Mach.evalPure (.arm .muls_checked) [s.zr n, s.zr m, aux w sg] = some (t.regs d) ∧
      t.origin d = none ∧ t.done = none ∧ t.pc = s.pc + 4 * (code w sg d n m).length) ∨
    (Mach.exceptionalALU (.arm .muls_checked) [s.zr n, s.zr m, aux w sg] =
        some (.error .overflow) ∧
      t.done = some (.trapped .abort) ∧ t.pc + 4 = s.pc + 4 * (code w sg d n m).length)

theorem machine_path {head tail : List Inst} {bs : List Nat} (w : Lower.Width) (sg : Bool)
    {d n m : Nat} (h : Free d n m) (s : State) (live : s.done = none)
    (pc : s.pc = 4 * head.length) (space : s.pc + 4 * (code w sg d n m).length < u64)
    (hx : s.zr n < u64) (hy : s.zr m < u64)
    (built : assemble (head ++ code w sg d n m ++ tail) = some bs) :
    ∃ t, (machine bs 0).Path s [] t ∧ Result w sg d n m s t := by
  let p := (plan w sg d n m).1
  let q := (plan w sg d n m).2
  have c : code w sg d n m = p ++ [q.branch, .brk 1] := rfl
  have size : (code w sg d n m).length = p.length + 2 := by simp [c]
  obtain ⟨u, e⟩ := summary s live h w sg hx hy
  have bb : assemble (head ++ p ++ [q.branch, .brk 1] ++ tail) = some bs := by
    simpa only [c, List.append_assoc] using built
  have bp : assemble (head ++ p ++ ([q.branch, .brk 1] ++ tail)) = some bs := by
    simpa only [List.append_assoc] using bb
  obtain ⟨path, atB⟩ := e.linear.path bp pc
  obtain ⟨pass, stop⟩ := branch_path q bb u e.live atB
  have delta : u.pc + 8 = s.pc + 4 * (code w sg d n m).length := by
    change u.pc = 4 * (head ++ p).length at atB
    rw [List.length_append] at atB
    omega
  by_cases fitsZ : fits w sg (product w sg (s.zr n) (s.zr m))
  · refine ⟨u.branch 8, path.join (pass (e.test.mpr fitsZ)), e.memory, e.reservation,
      e.frame, .inl ⟨?_, e.fresh, e.live, ?_⟩⟩
    · rw [mach_pure, ite_eq_left fitsZ]
      exact congrArg some e.value.symm
    · change signedField u64 (↑u.pc + 8) = _
      rw [← delta]
      have room : u.pc + 8 < u64 := delta ▸ space
      unfold signedField
      rw [Int.emod_eq_of_lt (by omega) (by omega)]
      omega
  · refine ⟨u.next.fault .abort, path.join (stop (fun ok => fitsZ (e.test.mp ok))),
      e.memory, e.reservation, e.frame, .inr ⟨?_, rfl, ?_⟩⟩
    · rw [mach_result, ite_eq_right fitsZ]
    · change u.pc + 4 + 4 = _
      omega

theorem emit_correct {f : Mach.Func} {i : Mach.Inst} {d n m : Nat} (h : Free d n m)
    (w : Lower.Width) (sg : Bool) (op : i.op = .arm .muls_checked)
    (rd : regAt f i.operands 0 = some d) (rn : regAt f i.operands 1 = some n)
    (rm : regAt f i.operands 2 = some m) (bits : immAt i.operands 3 = some (aux w sg))
    {bs : List Nat} (assembled : (emitInst f i).bind assemble = some bs)
    (s : State) (live : s.done = none) (pc : s.pc = 0)
    (hx : s.zr n < u64) (hy : s.zr m < u64) :
    ∃ t, (machine bs 0).Path s [] t ∧ Result w sg d n m s t := by
  rw [emitted h w sg op rd rn rm bits] at assembled
  have size : (code w sg d n m).length ≤ 6 := by cases w <;> cases sg <;> simp [code, plan]
  have space : s.pc + 4 * (code w sg d n m).length < u64 := by unfold u64; omega
  apply machine_path (head := []) (tail := []) w sg h s live pc space hx hy
  simpa using assembled

/-- Two GP arguments, with v2 allocated to the same physical register
as v0. The flags are exactly those set in target_aarch64/src/isel.fl. -/
def op (w : Lower.Width) (sg : Bool) : Mach.Inst :=
  { op := .arm .muls_checked, flags := {hasSideEffect := true, defsFlags := true}
    operands := [{ role := .def_vreg, payload := 2 },
                 { role := .use_vreg, payload := 0 },
                 { role := .use_vreg, payload := 1 },
                 { role := .imm32, payload := aux w sg }] }

def leaf (w : Lower.Width) (sg : Bool) : Mach.Func :=
  { arch := .aarch64, assigned := [some (.reg 0), some (.reg 1), some (.reg 0)],
    classes := [.gpr64, .gpr64, .gpr64], defInst := [none, none, some 0],
    blocks := [{ params := [0,1], insts := [op w sg, retOp] }] }

/-- Instruction words before the common BRK and RET suffix. -/
def words : Lower.Width → Bool → List Nat
  | .w8, false => [0x53001c10,0x53001c31,0x9b117e00,0xeb20001f,0x54000040]
  | .w8, true => [0x93401c10,0x93401c31,0x9b117e00,0xeb20801f,0x54000040]
  | .w16, false => [0x53003c10,0x53003c31,0x9b117e00,0xeb20201f,0x54000040]
  | .w16, true => [0x93403c10,0x93403c31,0x9b117e00,0xeb20a01f,0x54000040]
  | .w32, false => [0x9ba17c00,0xd360fc11,0xb4000051]
  | .w32, true => [0x9b217c00,0xeb20c01f,0x54000040]
  | .w64, false => [0x9bc17c11,0x9b017c00,0xb4000051]
  | .w64, true => [0x9b417c11,0x9b017c00,0xeb80fe3f,0x54000040]

def bytes (w : Lower.Width) (sg : Bool) :=
  (words w sg ++ [0xd4200020, 0xd65f03c0]).flatMap le32

private theorem encode_cons {i : Inst} {is : List Inst} {w : Nat} {ws : List Nat}
    (hw : word i = w) (hb : w < 4294967296) (hd : decode w = some i)
    (t : assemble is = some (ws.flatMap le32)) :
    assemble (i :: is) = some ((w :: ws).flatMap le32) := by
  have h : encode i = some (le32 w) := by simp [encode, hw, hb, hd]
  simp [assemble, h, t]

set_option maxRecDepth 8192 in
theorem assembly (w : Lower.Width) (sg : Bool) :
    assemble (code w sg 0 0 1 ++ [.jump .ret 30]) = some (bytes w sg) := by
  cases w <;> cases sg <;>
    simp only [code, plan, words, bytes, List.cons_append, List.nil_append, ite_true,
      Bool.false_eq_true, ite_false, Test.branch, extend, Lower.Width.bits] <;>
    (repeat' refine encode_cons (by decide) (by decide) (by decide) ?_) <;> rfl

theorem emitted_leaf (w : Lower.Width) (sg : Bool) :
    emitLeaf (leaf w sg) = some (bytes w sg) := by
  let b : Mach.Block := {params := [0,1], insts := [op w sg, retOp]}
  have emittedBody : emitBody (leaf w sg) b = some (code w sg 0 0 1 ++ [.jump .ret 30]) := by
    cases w <;> cases sg <;> rfl
  change (emitBody (leaf w sg) b).bind assemble = _
  rw [emittedBody]
  exact assembly w sg

def input (x y : Nat) (m : Memory) : Input := {args := [.bits 64 x, .bits 64 y], mem := m}

def outcome (w : Lower.Width) (sg : Bool) (x y : Nat) (m : Memory) (trap : Fault) : Outcome :=
  let z := product w sg x y
  {exit := if fits w sg z then .returned (.bits 64 (low z)) else .trapped trap, mem := m}

theorem native (w : Lower.Width) (sg : Bool) (x y : Nat) (m : Memory)
    (hx : x < u64) (hy : y < u64) :
    (machine (bytes w sg) 0).Returns (input x y m) (outcome w sg x y m .abort) := by
  let s₀ : State := {pc := 0, mem := m}
  let s := ((s₀.put 30 retAddr).put 0 x).put 1 y
  have hx' : x < 2^64 := hx
  have hy' : y < 2^64 := hy
  have init : start 0 (input x y m) = some s := by
    simp [start, input, argsAt, guard, s, s₀, hx', hy']
  have left : s.zr 0 = x := Nat.mod_eq_of_lt hx
  have right : s.zr 1 = y := Nat.mod_eq_of_lt hy
  have free : Free 0 0 1 := by constructor <;> decide
  have space : s.pc + 4 * (code w sg 0 0 1).length < u64 := by
    change 0 + _ < _
    cases w <;> cases sg <;> decide
  obtain ⟨t, path, result⟩ := machine_path (head := []) (tail := [.jump .ret 30])
    w sg free s rfl rfl space (left ▸ hx) (right ▸ hy) (assembly w sg)
  have ret : t.zr 30 = retAddr := by
    change t.regs 30 = retAddr
    rw [(result.frame 30 (by decide) (by decide) (by decide)).1]
    change retAddr % u64 = retAddr
    decide
  rcases result.result with ⟨ok, origin, live, pc⟩ | ⟨bad, stop, _⟩
  · rw [left, right, mach_pure] at ok
    have next : t.pc = 4 * (code w sg 0 0 1).length := by simpa [s, s₀, State.put] using pc
    have run := step_assembled (i := .jump .ret 30) (assembly w sg) live next (by simp)
    let u := {t with done := some (.returned t.result)}
    have last : (machine (bytes w sg) 0).step t [] u := by
      simp only [execute, ret, ite_true] at run
      exact run
    refine ⟨u, ⟨s, init, path.join (.single last)⟩, ?_, result.memory⟩
    have val : t.result = .bits 64 (t.regs 0) := by
      simp [State.result, State.zr, State.originOf, State.atOffset, origin]
    change some (Exit.returned t.result) = _
    simp only [outcome]
    rw [val]
    split at ok
    · rename_i fitsZ
      rw [ite_eq_left fitsZ, Option.some.inj ok]
    · contradiction
  · rw [left, right, mach_result] at bad
    refine ⟨t, ⟨s, init, path⟩, ?_, result.memory⟩
    simp only [outcome]
    split at bad
    · cases bad
    · rename_i over
      rw [ite_eq_right over]
      exact stop

set_option maxRecDepth 8192 in
theorem allocated (w : Lower.Width) (sg : Bool) (x y : Nat) (m : Memory)
    (hx : x < u64) (hy : y < u64) :
    (Mach.machine (leaf w sg)).Returns (input x y m) (outcome w sg x y m .overflow) := by
  let f := leaf w sg
  let i := op w sg
  let a := Mach.machine f
  let init : Mach.State := {mem := m, args := [.bits 64 x, .bits 64 y]}
  let s := (init.bindReg 0 x).bindReg 1 y
  let args := [x,y,aux w sg]
  let z := product w sg x y
  have start : a.initial (input x y m) s := by
    change Mach.init f (input x y m) = some s
    change some ((init.bindReg 0 (x % u64)).bindReg 1 (y % u64)) = some s
    rw [Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy]
  have pureOp : Mach.runPure f i s.regs =
      if fits w sg z then some (Mach.writeReg s.regs 2 (low z)) else none := by
    change (Mach.evalPure (.arm .muls_checked) [x,y,aux w sg]).bind
      (fun v => some (Mach.writeReg s.regs 2 v)) = _
    rw [mach_pure]
    by_cases ok : fits w sg z
    · rw [ite_eq_left ok, ite_eq_left ok]
      rfl
    · rw [ite_eq_right ok, ite_eq_right ok]
      rfl
  by_cases fitsZ : fits w sg z
  · let r := Mach.writeReg s.regs 2 (low z)
    let t := Mach.pureNext s i r
    let u := t.finish (.returned (.bits 64 (low z % 2^64)))
    have first : a.step s [] t := by
      rw [ite_eq_left fitsZ] at pureOp
      exact Mach.step_pure (i := i) rfl rfl pureOp
    have second : a.step t [] u := ⟨rfl, retOp, rfl, rfl⟩
    refine ⟨u, ⟨s, start, .next first (.single second)⟩, ?_, Mach.Release.nil m⟩
    change some (Exit.returned (.bits 64 (low z % u64))) = _
    simp only [outcome, Nat.mod_eq_of_lt (low_range _)]
    rw [ite_eq_left fitsZ]
  · let t := s.finish (.trapped .overflow)
    have run : Mach.execute (fun _ => none) f s i = some ([],t) := by
      rw [ite_eq_right fitsZ] at pureOp
      unfold Mach.execute
      rw [pureOp]
      have fence : Mach.fenceEvent i = none := rfl
      have atomic : Mach.decodeAtomic s i = none := rfl
      have mem : Mach.memOp i.op = none := rfl
      have call : Mach.invocation s i = none := rfl
      have values : i.inputs.mapM (Mach.readInput f s.regs) = some args := rfl
      have fault : Mach.exceptionalALU i.op args = some (.error .overflow) := by
        change Mach.exceptionalALU (.arm .muls_checked) [x,y,aux w sg] = _
        rw [mach_result, ite_eq_right fitsZ]
      simp only [fence, atomic, mem, call, values, Option.bind_eq_bind,
        Option.bind_some, fault]
      rfl
    have first : a.step s [] t := ⟨rfl, i, rfl, run⟩
    refine ⟨t, ⟨s, start, .single first⟩, ?_, Mach.Release.nil m⟩
    simp only [outcome]
    rw [ite_eq_right fitsZ]
    rfl

/-- All eight encodings terminate, including overflow. The two distinct
trap names are present in the statement so this cannot imply equality of
raw outcomes when a source-level trap reason is observable. -/
theorem leaf_correct (w : Lower.Width) (sg : Bool) (x y : Nat) (m : Memory)
    (hx : x < u64) (hy : y < u64) :
    emitLeaf (leaf w sg) = some (bytes w sg) ∧
    (Mach.machine (leaf w sg)).Returns (input x y m) (outcome w sg x y m .overflow) ∧
    (machine (bytes w sg) 0).Returns (input x y m) (outcome w sg x y m .abort) :=
  ⟨emitted_leaf w sg, allocated w sg x y m hx hy, native w sg x y m hx hy⟩

/-- Raw bytes alone do not identify the overflow trap. An observational
refinement that distinguishes the reasons needs extra trap-site evidence. -/
theorem overflow_reason (w : Lower.Width) (sg : Bool) (x y : Nat) (m : Memory)
    (hx : x < u64) (hy : y < u64) (overflow : IIR.Scalar.binary 66 w.bits sg x y = none) :
    (Mach.machine (leaf w sg)).Returns (input x y m) {exit := .trapped .overflow, mem := m} ∧
    (machine (bytes w sg) 0).Returns (input x y m) {exit := .trapped .abort, mem := m} ∧
    ¬(machine (bytes w sg) 0).Returns (input x y m) {exit := .trapped .overflow, mem := m} := by
  obtain ⟨_, left, right⟩ := leaf_correct w sg x y m hx hy
  rw [iir_result, mach_pure] at overflow
  have h : ¬fits w sg (product w sg x y) := by
    intro ok
    rw [ite_eq_left ok] at overflow
    contradiction
  simp only [outcome, ite_eq_right h] at left right
  refine ⟨left, right, ?_⟩
  intro other
  cases returns_unique right other

end Flurry.Neo.ARM.CheckedMul
