import Flurry.Neo.ARM.Proofs
import Flurry.Neo.Pipeline.Behavior
import Flurry.Neo.Mach.Machine

namespace Flurry.Neo.ARM

/-- Fetch directly from a sequence of target instructions. Address units
are bytes on both sides of assembly, including on branch and fault paths. -/
def indexed (code : List Inst) (pc : Nat) : Option Inst :=
  if pc % 4 = 0 then code[pc / 4]? else none

def instructionStep (code : List Inst) (s : State) : Option (Trace × State) :=
  match s.done with
  | some _ => none
  | none => some (match indexed code s.pc with
    | none => ([], s.fault .invalidIR)
    | some i => execute s i)

def instructions (code : List Inst) (entry : Nat) : Machine State where
  initial input s := start entry input = some s
  step s tr t := instructionStep code s = some (tr, t)
  final s e m := s.done = some e ∧ s.mem = m

theorem fetch_all {code : List Inst} {bs : List Nat} (h : assemble code = some bs) :
    fetch bs = indexed code := by
  funext pc
  by_cases align : pc % 4 = 0
  · have hd := fetch_index h (pc / 4)
    rw [show 4 * (pc / 4) = pc by omega] at hd
    simpa only [indexed, ite_eq_left align] using hd
  · simp [fetch, indexed, align]

theorem machine_eq {code : List Inst} {bs : List Nat} (h : assemble code = some bs)
    (entry : Nat) : machine bs entry = instructions code entry := by
  have steps : step bs = instructionStep code := by
    funext s
    unfold step instructionStep
    rw [fetch_all h]
    cases s.done <;> cases indexed code s.pc <;> rfl
  unfold machine instructions
  rw [steps]

/-- Byte-level execution and instruction-level execution have the same
finite and infinite behaviors. No assumption about termination, the set of
reachable PCs or a fixed bound on the number of jumps is necessary. -/
theorem assembly_refines {code : List Inst} {bs : List Nat}
    (h : assemble code = some bs) (entry : Nat) :
    (instructions code entry).Refines (machine bs entry) ∧
      (machine bs entry).Refines (instructions code entry) := by
  rw [machine_eq h]
  exact ⟨Machine.Refines.refl _, Machine.Refines.refl _⟩

theorem block_refines {f : Mach.Func} {block : Mach.Block} {bs : List Nat}
    (h : emitBlock f block = some bs) (entry : Nat) :
    ∃ code, emitBody f block = some code ∧
      (instructions code entry).Refines (machine bs entry) := by
  cases body : emitBody f block with
  | none => simp [emitBlock, body] at h
  | some code =>
    have ha : assemble code = some bs := by simpa [emitBlock, body] using h
    exact ⟨code, rfl, (assembly_refines ha entry).1⟩

def addCode : List Inst := [.reg .add .w64 0 0 1, .jump .ret 30]

def addBytes : List Nat := [0x00,0x00,0x01,0x8b,0xc0,0x03,0x5f,0xd6]

theorem addCode_bytes : assemble addCode = some addBytes := by decide

/-- A complete allocated leaf example. Its inputs are arbitrary in-range
words and an arbitrary heap, including the modular overflow case. -/
theorem addLeaf_returns (x y : Nat) (hx : x < 2^64) (hy : y < 2^64) (mem : Memory) :
    ∃ bs, emitLeaf addLeaf = some bs ∧ (machine bs 0).Returns
      { args := [.bits 64 x, .bits 64 y], mem := mem }
      { exit := .returned (.bits 64 ((x + y) % 2^64)), mem := mem } := by
  refine ⟨addBytes, addLeaf_bytes, ?_⟩
  rw [machine_eq addCode_bytes]
  let s₀ : State := { pc := 0, mem := mem }
  let s := ((s₀.put 30 retAddr).put 0 x).put 1 y
  let t := regStep s .add .w64 0 0 1
  let u := { t with done := some (.returned t.result) }
  let a := instructions addCode 0
  have init : a.initial { args := [.bits 64 x, .bits 64 y], mem := mem } s := by
    change start 0 _ = some s
    simp [start, argsAt, hx, hy, s, s₀, guard]
  have first : a.step s [] t := by
    change instructionStep addCode s = some ([], t)
    have hi : indexed addCode s.pc = some (.reg .add .w64 0 0 1) := by
      change indexed addCode 0 = _
      decide
    simp only [instructionStep, show s.done = none from rfl, hi, execute, t]
  have second : a.step t [] u := by
    change instructionStep addCode t = some ([], u)
    have hi : indexed addCode t.pc = some (.jump .ret 30) := by
      change indexed addCode 4 = _
      decide
    have link : t.zr 30 = retAddr := by
      change retAddr % u64 = retAddr
      decide
    simp only [instructionStep, show t.done = none from rfl, hi, execute, link, ite_true, u]
  have result : t.regs 0 = (x + y) % 2^64 := by
    unfold t
    rw [regStep_value _ _ _ _ _ _ (by decide)]
    change ((x % 2^64 + y % 2^64) % 2^64) % 2^64 = _
    omega
  have output : t.result = .bits 64 ((x + y) % 2^64) := by
    change Value.bits 64 (t.regs 0) = _
    rw [result]
  have path : a.Path s [] u :=
    Machine.Path.next first (Machine.Path.single second)
  refine ⟨u, ⟨s, init, path⟩, ?_, rfl⟩
  change some (Exit.returned t.result) = _
  rw [output]

set_option maxRecDepth 8192 in
/-- The same leaf run in the pre-emission Mach evaluator. Simultaneous
argument binding initializes v0 and v1, and RET consumes the fixed use
of v2. The empty stack frame has to be released before the return. -/
theorem addLeaf_mach_returns (x y : Nat) (mem : Memory) :
    (Mach.machine addLeaf).Returns
      { args := [.bits 64 x, .bits 64 y], mem := mem }
      { exit := .returned (.bits 64 ((x + y) % 2^64)), mem := mem } := by
  let a := Mach.machine addLeaf
  let s₀ : Mach.State := { mem := mem, args := [.bits 64 x, .bits 64 y] }
  let s := (s₀.bindReg 0 (x % 2^64)).bindReg 1 (y % 2^64)
  let z := (x % 2^64 + y % 2^64) % 2^64
  let r := Mach.writeReg s.regs 2 z
  let t := Mach.pureNext s addOp r
  let u := t.finish (.returned (.bits 64 (z % 2^64)))
  have first : a.step s [] t := by
    exact Mach.step_pure (f := addLeaf) (s := s) (i := addOp) (r := r) rfl rfl rfl
  have second : a.step t [] u := by
    exact ⟨rfl, retOp, rfl, rfl⟩
  have path : a.Path s [] u := Machine.Path.next first (Machine.Path.single second)
  refine ⟨u, ⟨s, rfl, path⟩, ?_, Mach.Release.nil mem⟩
  change some (Exit.returned (.bits 64 (z % 2^64))) = _
  rw [show z % 2^64 = (x + y) % 2^64 by unfold z; omega]

/-- A common outcome witness across the allocated Mach model and code
loaded from the checked byte emitter. -/
theorem addLeaf_both (x y : Nat) (hx : x < 2^64) (hy : y < 2^64) (mem : Memory) :
    let input : Input := { args := [.bits 64 x, .bits 64 y], mem := mem }
    let out : Outcome := { exit := .returned (.bits 64 ((x + y) % 2^64)), mem := mem }
    (Mach.machine addLeaf).Returns input out ∧
      ∃ bs, emitLeaf addLeaf = some bs ∧ (machine bs 0).Returns input out :=
  ⟨addLeaf_mach_returns x y mem, addLeaf_returns x y hx hy mem⟩

end Flurry.Neo.ARM
