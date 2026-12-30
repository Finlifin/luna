import Flurry.Neo.Select.Scalar
import Flurry.Neo.Flow.Pure

namespace Flurry.Neo.Select

theorem Bin.wrap (op : Bin) (x y : Nat) :
    Flow.evalInt op.flow .wrapping 64 false x y =
      some (op.result (x % modulus) (y % modulus)) := by
  cases op <;> rfl

private theorem mul_residue (a b : Nat) :
    Flow.residue 64 (Int.ofNat a * Int.ofNat b) = a * b % modulus := by
  unfold Flow.residue modulus
  change (((a*b : Nat) : Int) % ((2^64 : Nat) : Int)).toNat = _
  rw [← Int.natCast_emod, Int.toNat_natCast]

/-- The elision certificate matters only to the source. A successful
`elided_proven` computation has exactly the wrapping machine result. -/
theorem Bin.elided {x y z : Nat} (op : Bin)
    (h : Flow.evalInt op.flow .elided_proven 64 false x y = some z) :
    op.result (x % modulus) (y % modulus) = z := by
  cases op with
  | add =>
    change (if x % modulus + y % modulus < modulus
      then some (x % modulus + y % modulus) else none) = some z at h
    split at h
    · rename_i lt
      cases h
      exact Nat.mod_eq_of_lt lt
    · cases h
  | sub =>
    change (if y % modulus ≤ x % modulus
      then some (x % modulus - y % modulus) else none) = some z at h
    split at h
    · rename_i le
      cases h
      change (x % modulus + modulus - y % modulus) % modulus = x % modulus - y % modulus
      let a := x % modulus
      let b := y % modulus
      have diff : a + modulus - b = a - b + modulus := by omega
      have lt : a - b < modulus := Nat.lt_of_le_of_lt (Nat.sub_le a b) (Nat.mod_lt x (by decide))
      rw [diff, Nat.add_mod_right, Nat.mod_eq_of_lt lt]
    · cases h
  | mul =>
    change Flow.intResult .elided_proven 64 false
      (Int.ofNat (x % modulus) * Int.ofNat (y % modulus)) = some z at h
    let product := Int.ofNat (x % modulus) * Int.ofNat (y % modulus)
    change (if 0 ≤ product ∧ product ≤ (2^64 : Int) - 1
      then some (Flow.residue 64 product) else none) = some z at h
    split at h
    · cases h
      exact (mul_residue (x % modulus) (y % modulus)).symm
    · cases h
  | band | bor | bxor => exact Option.some.inj h

theorem Capture.result_eq (c : Capture) {x y z : Nat} (hx : x < modulus)
    (hy : y < modulus) (h : Flow.evalInt c.op.flow c.mode 64 false x y = some z) :
    c.op.result x y = z := by
  have eq : c.op.result (x % modulus) (y % modulus) = z := by
    unfold Capture.mode at h
    split at h
    · exact c.op.elided h
    · rw [Bin.wrap] at h
      exact Option.some.inj h
  rwa [Nat.mod_eq_of_lt hx, Nat.mod_eq_of_lt hy] at eq

/-- Pointwise relation on *all* Flow scalar values. Scratch registers
are outside its domain, and are allowed to retain dead copies. -/
def Agree (e : Flow.Env) (r : Mach.RegFile) : Prop :=
  ∀ v x, e v = some (.bits 64 x) → r (loc v) = some x ∧ x < modulus

theorem Agree.write {e : Flow.Env} {r : Mach.RegFile} (h : Agree e r)
    (v : Flow.Val) (z : Nat) (hz : z < modulus) :
    Agree (Flow.Env.bind e v (.bits 64 z)) (Mach.writeReg r (loc v) z) := by
  intro w x hw
  by_cases same : w = v
  · subst w
    rw [Flow.Env.bind_same] at hw
    cases hw
    exact ⟨ite_eq_left rfl, hz⟩
  · rw [Flow.Env.bind_other e v w _ same] at hw
    have neq : loc w ≠ loc v := fun eq => same (loc_inj eq)
    rw [Mach.writeReg, ite_eq_right neq]
    exact h w x hw

theorem Agree.scratch {e : Flow.Env} {r : Mach.RegFile} (h : Agree e r)
    (i x : Nat) : Agree e (Mach.writeReg r (Select.scratch i) x) := by
  intro v a hv
  rw [Mach.writeReg, ite_eq_right (loc_ne_scratch v i)]
  exact h v a hv

/-- List execution delegates every read, instruction and write to Mach IR. -/
def execute (f : Mach.Func) : List Mach.Inst → Mach.RegFile → Option Mach.RegFile
  | [], r => some r
  | i :: rest, r => (Mach.runPure f i r).bind (execute f rest)

theorem execute_append (f : Mach.Func) (left right : List Mach.Inst)
    (r : Mach.RegFile) :
    execute f (left ++ right) r = (execute f left r).bind (execute f right) := by
  induction left generalizing r with
  | nil => rfl
  | cons i rest ih =>
    simp only [List.cons_append, execute]
    cases Mach.runPure f i r with
    | none => rfl
    | some r' => exact ih r'

/-- Source execution records an input width check. This keeps untyped
carrier data, dead nodes and proof failures outside the translated domain. -/
inductive Executes (g : Flow.Graph) : List Nat → Flow.Env → Flow.Env → Prop where
  | nil (e) : Executes g [] e e
  | cons {i : Nat} {rest : List Nat} {e out : Flow.Env} {n : Flow.Node} {c : Capture} {a b z : Nat}
      (lookup : g.node? i = some n)
      (decoded : capture n = some c)
      (left : e c.x = some (.bits 64 a))
      (right : e c.y = some (.bits 64 b))
      (value : Flow.evalInt c.op.flow c.mode 64 false a b = some z)
      (tail : Executes g rest (Flow.Env.bind e (.out i) (.bits 64 z)) out) :
      Executes g (i :: rest) e out

def runFlow (g : Flow.Graph) : List Nat → Flow.Env → Except Fault Flow.Env
  | [], e => .ok e
  | i :: rest, e => do
    let some n := g.node? i | throw .invalidIR
    let next ← Flow.pureStep i n e
    runFlow g rest next

theorem eval_node {a b z : Nat} {n : Flow.Node} {c : Capture}
    (decoded : capture n = some c)
    (value : Flow.evalInt c.op.flow c.mode 64 false a b = some z) :
    Flow.evalPure n [.bits 64 a, .bits 64 b] = .ok (.bits 64 z) := by
  obtain ⟨op,ty,_,aux,_⟩ := capture_valid decoded
  unfold Flow.evalPure
  rw [op]
  change Flow.evalBinary n.ty n.aux [.bits 64 a, .bits 64 b] = _
  rw [ty, aux]
  have w : Flow.widthOf 22 = 64 := rfl
  have u : Flow.isSigned 22 = false := rfl
  simp [Flow.evalBinary, w, u, value] <;> rfl

theorem flow_step {e : Flow.Env} {i a b z : Nat} {n : Flow.Node} {c : Capture}
    (decoded : capture n = some c)
    (left : e c.x = some (.bits 64 a))
    (right : e c.y = some (.bits 64 b))
    (value : Flow.evalInt c.op.flow c.mode 64 false a b = some z) :
    Flow.pureStep i n e = .ok (Flow.Env.bind e (.out i) (.bits 64 z)) := by
  have inputs := (capture_valid decoded).2.2.1
  apply Flow.pureStep_bind (xs := [.bits 64 a, .bits 64 b])
  · simp [Flow.Env.read, inputs, left, right]
  · exact eval_node decoded value

theorem Executes.flow {g : Flow.Graph} {ids : List Nat} {e out : Flow.Env}
    (h : Executes g ids e out) : runFlow g ids e = .ok out := by
  induction h with
  | nil => rfl
  | @cons i rest e out n c a b z lookup decoded left right value _ ih =>
    rw [runFlow, lookup]
    have step := flow_step (i := i) decoded left right value
    simp [step]
    exact ih

private theorem run_def (f : Mach.Func) (i : Mach.Inst) (r : Mach.RegFile)
    (d : Nat) (xs : List Nat) (v : Nat) (hd : i.defs = [d])
    (hs : i.inputs.mapM (Mach.readInput f r) = some xs)
    (hv : Mach.evalPure i.op xs = some v) :
    Mach.runPure f i r = some (Mach.writeReg r d v) := by
  simp [Mach.runPure, hd, hs, hv]

theorem run_copy (f : Mach.Func) (r : Mach.RegFile) (id dst src a : Nat)
    (h : r src = some a) (lt : a < modulus) :
    Mach.runPure f (copyInst id dst src) r = some (Mach.writeReg r dst a) := by
  apply run_def _ _ _ _ [a] _ rfl
  · change [rd src].mapM (Mach.readInput f r) = some [a]
    have hr : Mach.readInput f r (rd src) = some a := h
    simp [hr]
  · change some (a % modulus) = some a
    rw [Nat.mod_eq_of_lt lt]

theorem eval_alu (target : Arch) (op : Bin) (a b : Nat) (lt : b < modulus) :
    Mach.evalPure (op.opcode target) [a,b] = some (op.result a b) := by
  have sub : some ((a + modulus - b % modulus) % modulus) =
      some (Bin.sub.result a b) := by
    rw [Nat.mod_eq_of_lt lt] <;> rfl
  cases target <;> cases op <;> first | rfl | exact sub

theorem run_alu (f : Mach.Func) (r : Mach.RegFile) (target : Arch) (op : Bin)
    (id dst l right a b : Nat) (ha : r l = some a) (hb : r right = some b)
    (lt : b < modulus) :
    Mach.runPure f (aluInst target op id dst l right) r =
      some (Mach.writeReg r dst (op.result a b)) := by
  apply run_def _ _ _ _ [a,b] _
  · cases target <;> rfl
  · have hr : Mach.readInput f r (rd right) = some b := hb
    cases target with
    | x86_64 =>
      change [tied l, rd right].mapM (Mach.readInput f r) = some [a,b]
      have hl : Mach.readInput f r (tied l) = some a := ha
      simp [hl, hr]
    | aarch64 =>
      change [rd l, rd right].mapM (Mach.readInput f r) = some [a,b]
      have hl : Mach.readInput f r (rd l) = some a := ha
      simp [hl, hr]
  · exact eval_alu target op a b lt

theorem emit_correct (f : Mach.Func) (target : Arch) (i : Nat)
    (c : Capture) (e : Flow.Env) (r : Mach.RegFile) {a b z : Nat}
    (same : Agree e r) (left : e c.x = some (.bits 64 a))
    (right : e c.y = some (.bits 64 b))
    (value : Flow.evalInt c.op.flow c.mode 64 false a b = some z) :
    ∃ r', execute f (emit target i c) r = some r' ∧
      Agree (Flow.Env.bind e (.out i) (.bits 64 z)) r' := by
  obtain ⟨ha, la⟩ := same _ _ left
  obtain ⟨hb, lb⟩ := same _ _ right
  have result := c.result_eq la lb value
  subst z
  cases target with
  | aarch64 =>
    refine ⟨_, ?_, same.write (.out i) _ (c.op.result_lt a b)⟩
    rw [emit, execute, run_alu _ _ _ _ _ _ _ _ a b ha hb lb] <;> rfl
  | x86_64 =>
    let tmp := Mach.writeReg r (scratch i) a
    have first : tmp (scratch i) = some a := Mach.writeReg_here _ _ _
    have second : tmp (loc c.y) = some b := by
      exact (Mach.writeReg_other (loc_ne_scratch c.y i)).trans hb
    refine ⟨_, ?_, (same.scratch i a).write (.out i) _ (c.op.result_lt a b)⟩
    rw [emit, execute, run_copy _ _ _ _ _ a ha la]
    change execute f [aluInst .x86_64 c.op (2*i+1) (loc (.out i)) (scratch i) (loc c.y)] tmp = _
    rw [execute, run_alu _ _ _ _ _ _ _ _ a b first second lb] <;> rfl

/-- The code is obtained by running selection on the given graph. There
is no target-side semantic hypothesis. The source evidence consists only
of well-shaped captures, defined 64-bit operands and successful evaluation.
Any number of later uses of either original operand is permitted. -/
theorem select_correct (target : Arch) (f : Mach.Func) {g : Flow.Graph}
    {ids : List Nat} {e out : Flow.Env} {r : Mach.RegFile}
    (source : Executes g ids e out) (same : Agree e r) :
    ∃ code r', select target g ids = some code ∧
      execute f code r = some r' ∧ Agree out r' := by
  induction source generalizing r with
  | nil => exact ⟨[], r, rfl, rfl, same⟩
  | @cons i rest e out n c a b z lookup decoded left right value _ ih =>
    obtain ⟨mid, hmid, related⟩ := emit_correct f target i c e r same left right value
    obtain ⟨tail, last, selected, run, ok⟩ := ih related
    refine ⟨emit target i c ++ tail, last, ?_, ?_, ok⟩
    · simp [select, lookup, decoded, selected]
    · rw [execute_append, hmid]
      exact run

theorem select_observes (target : Arch) (f : Mach.Func) {g : Flow.Graph}
    {ids : List Nat} {e out : Flow.Env} {r : Mach.RegFile}
    (source : Executes g ids e out) (same : Agree e r) :
    runFlow g ids e = .ok out ∧
    ∃ code r', select target g ids = some code ∧ execute f code r = some r' ∧
      ∀ v a, out v = some (.bits 64 a) → r' (loc v) = some a := by
  obtain ⟨code, r', hc, hr, equiv⟩ := select_correct target f source same
  exact ⟨source.flow, code, r', hc, hr, fun v a h => (equiv v a h).1⟩

end Flurry.Neo.Select
