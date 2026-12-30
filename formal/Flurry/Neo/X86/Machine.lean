import Flurry.Neo.Core
import Flurry.Neo.X86.Instruction
import Flurry.Neo.ABI.Registers

/-! Scalar leaf-body contract. The decoder consumes the actual bytes at
RIP. A near RET exits the leaf, with the caller's return slot abstracted.
A CALL or reading an undefined flag makes execution undefined in this
contract. The simulator does not invent external results. -/
namespace Flurry.Neo.X86

structure State where
  bank : Bank
  mem : Memory
  tags : Tags := fun _ => none
  staticRegion : Option Ptr := none
  pc : Nat := 0
  exit : Option Exit := none

def State.write (s : State) (d : Gpr) (n : Nat) (tag : Option Ptr := none) : State :=
  { s with bank := { s.bank with regs := put s.bank.regs d n }
           tags := fun r => if r = d then tag else s.tags r }

def State.aluResult (s : State) (b : Bank) (d : Gpr) (op : Op)
    (tag : Option Ptr := none) : State :=
  if op = .cmp ∨ op = .test then { s with bank := b }
  else { s with bank := b, tags := fun r => if r = d then tag else s.tags r }

def State.memory (s : State) (w : Size) (op : MemOp) (r : Gpr) (a : Addr) : Option State := do
  let ptr := a.pointer s.pc s.bank.regs s.tags s.staticRegion
  match op with
  | .lea =>
    return s.write r (w.clip (a.word s.pc s.bank.regs)) (if w = .w64 then ptr else none)
  | .load =>
    let p ← ptr
    let value ← s.mem.read p w.bytes 1
    return s.write r value
  | .store =>
    let p ← ptr
    let m ← s.mem.write p w.bytes 1 (w.clip (s.bank.regs r))
    return { s with mem := m }

def State.branch (s : State) (b : Branch) (d : Int) : Option State := do
  let taken ← match b with
    | .jump => some true
    | .call => none
    | .conditional cc => s.bank.flags.test cc
  if !taken then return s
  let dst := (s.pc : Int) + d
  guard (0 ≤ dst ∧ dst < 18446744073709551616)
  return { s with pc := dst.toNat }

def State.eval (s : State) : Insn → Option State
  | .rr i => do
    let b ← i.exec s.bank
    let tag := if i.op = .mov ∧ i.size = .w64 then s.tags i.src else none
    return s.aluResult b i.dst i.op tag
  | .imm w r x => some (s.write r (w.clip x))
  | .ri w op r imm => do
    let b ← alu s.bank w op r ((imm % w.modulus).toNat)
    return s.aluResult b r op
  | .mem w op r a => s.memory w op r a
  | .neg w r =>
    let x := w.clip (s.bank.regs r)
    let out := w.clip (w.modulus - x)
    let t := s.write r out
    let flags := resultFlags w out (x != 0) (x == w.modulus / 2)
    some { t with bank := { t.bank with flags := flags } }
  | .complement w r => some (s.write r (w.modulus - 1 - w.clip (s.bank.regs r)))
  | .imul w d r =>
    let x := w.clip (s.bank.regs d)
    let y := w.clip (s.bank.regs r)
    let out := w.clip (x * y)
    let overflow := signed w out != signed w x * signed w y
    let t := s.write d out
    let flags : Flags := { cf := some overflow, ofl := some overflow }
    some { t with bank := { t.bank with flags := flags } }
  | .imulImm w d r imm =>
    let x := w.clip (s.bank.regs r)
    let y := (imm % w.modulus).toNat
    let out := w.clip (x * y)
    let overflow := signed w out != signed w x * signed w y
    let t := s.write d out
    let flags : Flags := { cf := some overflow, ofl := some overflow }
    some { t with bank := { t.bank with flags := flags } }
  | .cmov w cc d r => do
    let taken ← s.bank.flags.test cc
    let src := if taken then r else d
    return s.write d (w.clip (s.bank.regs src)) (if w = .w64 then s.tags src else none)
  | .nop => some s
  | .branch b _ d => s.branch b d
  | .ud2 => some { s with exit := some (.trapped .unreachable) }
  | .ret => some { s with exit := some (.returned (.bits 64 (s.bank.regs 0))) }

/-- Execute one decoded instruction. `pc` for an RIP-relative operand
already points beyond the entire instruction, including displacement. -/
def dispatch (s : State) (bs : Bytes) : Option (State × Bytes) :=
  match decode bs with
  | none => none
  | some (i, rest) =>
    if rest.length < bs.length ∧ bs.length ≤ rest.length + 15 then
      (State.eval { s with pc := s.pc + (bs.length - rest.length) } i).map (fun t => (t, rest))
    else none

def step (code : Bytes) (s : State) : Option State :=
  match s.exit with
  | some _ => none
  | none => (dispatch s (code.drop s.pc)).map Prod.fst

def argWord : Value → Option (Nat × Option Ptr)
  | .bits w x => if 0 < w ∧ w ≤ 64 ∧ x < 2^w then some (x, none) else none
  | .ptr p => if p.addr < 2^64 then some (p.addr, some p) else none
  | _ => none

def deliver : State → List Nat → List Value → Option State
  | s, _, [] => some s
  | _, [], _ :: _ => none
  | s, d :: ds, v :: vs => do
    guard (d < 16)
    let (x, p) ← argWord v
    deliver (s.write (regOf d) x p) ds vs

/-- Other registers have arbitrary in-range initial contents. In
particular the compiler cannot rely on any register starting at zero. -/
def entry (cc : ABI.Conv) (input : Input) (rs : Regs) : Option State := do
  guard (cc = .x86Fast ∨ cc = .sysv64)
  guard input.env.isEmpty
  let start : State := { bank := { regs := rs }, mem := input.mem }
  deliver start cc.regs.gpArgs input.args

def machineFor (cc : ABI.Conv) (code : Bytes) : Machine State where
  initial := fun input s => ∃ rs : Regs, (∀ r, rs r < 2^64) ∧ entry cc input rs = some s
  step := fun s trace t => trace = [] ∧ step code s = some t
  final := fun s e m => s.exit = some e ∧ s.mem = m

def machine (code : Bytes) : Machine State := machineFor .x86Fast code

theorem step_terminal {s : State} {e : Exit} (halted : s.exit = some e) (code : Bytes) :
    step code s = none := by simp [step, halted]

theorem step_unique (s : State) {a b : State} {x y : Trace} {code : Bytes}
    (l : (machine code).step s x a) (r : (machine code).step s y b) :
    x = y ∧ a = b :=
  ⟨l.1.trans r.1.symm, Option.some.inj (l.2.symm.trans r.2)⟩

/-- The validator justifies one step in the byte machine, for *any*
starting state and suffix. Branches may change the next PC, so the
tail is not automatically assumed to be the next executed instruction. -/
theorem dispatch_checked {bs tail : Bytes} {i : Insn} {is : List Insn}
    (good : Decodes (i :: is) bs tail) (s : State) :
    ∃ more, Decodes is more tail ∧
      dispatch s bs =
      (State.eval { s with pc := s.pc + (bs.length - more.length) } i).map
        (fun t => (t, more)) := by
  cases good with
  | @cons _ _ _ mid _ head shorter bound rest =>
    refine ⟨mid, rest, ?_⟩
    simp [dispatch, head, shorter, bound]

theorem dispatch_rr (s : State) (i : RR) (tail : Bytes) :
    dispatch s (i.emit ++ tail) =
      (State.eval { s with pc := s.pc + i.emit.length } (.rr i)).map (fun t => (t, tail)) := by
  have hb : 0 < i.emit.length ∧ i.emit.length ≤ 15 := by
    simp only [RR.emit, emitRex]
    split <;> simp
  have smaller : tail.length < (i.emit ++ tail).length := by
    rw [List.length_append]; omega
  have bound : (i.emit ++ tail).length ≤ tail.length + 15 := by
    rw [List.length_append]; omega
  unfold dispatch
  rw [decode_rr]
  have len : (i.emit ++ tail).length - tail.length = i.emit.length := by
    simp
  simp only [smaller, bound, len, and_self, ite_true]

end Flurry.Neo.X86
