import Flurry.Neo.Mach.Pure

namespace Flurry.Neo.Mach

structure Flags where
  zero : Bool
  carry : Bool
  sign : Bool
  overflow : Bool
  parity : Bool
  deriving DecidableEq, Repr

/-- carry is CF on x86 and C on AArch64. These differ on subtraction. -/
def compareFlags (arch : TargetArch) (width a b : Nat) (isTest : Bool) : Flags :=
  let x := a % 2^width
  let y := b % 2^width
  let z := if isTest then x &&& y else (x + 2^width - y) % 2^width
  let neg := fun n : Nat => n.testBit (width - 1)
  { zero := z == 0
    carry := !isTest && (if arch == .aarch64 then decide (x ≥ y) else decide (x < y))
    sign := neg z
    overflow := !isTest && (neg x != neg y) && (neg x != neg z)
    parity := popCount 8 z % 2 == 0 }

def Flags.condition (f : Flags) (arch : TargetArch) (cc : Nat) : Option Bool :=
  let lt := f.sign != f.overflow
  let invert := fun x : Bool => some (if cc % 2 == 0 then x else !x)
  match arch, cc / 2 with
  | .x86_64, 0 => invert f.overflow
  | .x86_64, 1 => invert f.carry
  | .x86_64, 2 => invert f.zero
  | .x86_64, 3 => invert (f.carry || f.zero)
  | .x86_64, 4 => invert f.sign
  | .x86_64, 5 => invert f.parity
  | .x86_64, 6 => invert lt
  | .x86_64, 7 => invert (f.zero || lt)
  | .aarch64, 0 => invert f.zero
  | .aarch64, 1 => invert f.carry
  | .aarch64, 2 => invert f.sign
  | .aarch64, 3 => invert f.overflow
  | .aarch64, 4 => invert (f.carry && !f.zero)
  | .aarch64, 5 => invert (!lt)
  | .aarch64, 6 => invert (!f.zero && !lt)
  | .aarch64, 7 => if cc == 14 then some true else none
  | _, _ => none

theorem carry_duality (w x y : Nat) :
    (compareFlags .x86_64 w x y false).carry =
      !(compareFlags .aarch64 w x y false).carry := by
  change decide (x % 2^w < y % 2^w) = !(decide (y % 2^w ≤ x % 2^w))
  by_cases h : x % 2^w < y % 2^w
  · simp [h, Nat.not_le.mpr h]
  · simp [h, Nat.le_of_not_lt h]

structure State where
  block : Nat := 0
  pos : Nat := 0
  regs : RegFile := fun _ => none
  phys : PhysFile := fun _ => none
  origins : Nat → Option Ptr := fun _ => none
  flags : Option Flags := none
  mem : Memory := Memory.empty
  frame : List Memory.Frame := []
  args : List Value := []
  argIndex : Nat := 0
  exit : Option Exit := none

def fetch (f : Func) (s : State) : Option Inst := do
  let b ← f.blocks[s.block]?
  b.insts[s.pos]?

def bitsOf : Value → Option Nat
  | .bits w x => some (x % 2^w)
  | .ptr p => some p.addr
  | .symbol n => some n
  | _ => none

def originOf : Value → Option Ptr
  | .ptr p => some p
  | _ => none

def State.bindReg (s : State) (d x : Nat) (p : Option Ptr := none) : State :=
  { s with regs := writeReg s.regs d x
           origins := fun k => if k = d then p else s.origins k }

def State.value? (s : State) (v : Nat) (width : Nat := 64) : Option Value := do
  let x ← s.regs v
  match s.origins v with
  | some p =>
    guard (x = p.addr ∧ width = 64)
    return .ptr p
  | none => return .bits width (x % 2^width)

def State.advance (s : State) : State := { s with pos := s.pos + 1 }
def State.finish (s : State) (x : Exit) : State := { s with exit := some x }

def State.result (s : State) (i : Inst) (x : Nat) (p : Option Ptr := none) : Option State := do
  let [d] := i.defs | none
  return s.advance.bindReg d x p

def State.bindArgs : State → List Nat → List Value → Option State
  | s, [], [] => some s
  | s, d :: ds, x :: xs => do
    let bits ← bitsOf x
    bindArgs (s.bindReg d bits (originOf x)) ds xs
  | _, _, _ => none

/-- The source register file is never overwritten during this traversal.
    This is the abstract target of simultaneous edge copies, including cycles. -/
def parallel (src : State) : State → List Nat → List Nat → Option State
  | s, [], [] => some s
  | s, d :: ds, u :: us => do
    let v ← src.regs u
    parallel src (s.bindReg d v (src.origins u)) ds us
  | _, _, _ => none

theorem parallel_frame {src s t : State} {ds us : List Nat} {v : Nat}
    (ok : parallel src s ds us = some t) (live : v ∉ ds) :
    t.regs v = s.regs v ∧ t.origins v = s.origins v := by
  induction ds generalizing us s with
  | nil =>
    cases us <;> simp [parallel] at ok
    subst t
    exact ⟨rfl, rfl⟩
  | cons d ds ih =>
    cases us with
    | nil => simp [parallel] at ok
    | cons u us =>
      cases hu : src.regs u with
      | none => simp [parallel, hu] at ok
      | some x =>
        simp [parallel, hu] at ok
        have hd : v ≠ d := by intro e; apply live; simp [e]
        have hs : v ∉ ds := fun h => live (List.mem_cons_of_mem d h)
        simpa [State.bindReg, writeReg, hd] using ih ok hs

theorem parallel_swap (s : State) (a b x y : Nat) (ha : s.regs a = some x)
    (hb : s.regs b = some y) (hne : a ≠ b) :
    ∃ t, parallel s s [a,b] [b,a] = some t ∧ t.regs a = some y ∧ t.regs b = some x := by
  refine ⟨(s.bindReg a y (s.origins b)).bindReg b x (s.origins a), ?_, ?_, ?_⟩
  · simp [parallel, hb, ha]
  · simp [State.bindReg, writeReg, hne]
  · simp [State.bindReg, writeReg]

def Inst.targets (i : Inst) : List Nat :=
  (i.operands.filter (fun o => o.role == .block_target)).map Operand.payload

/-- Mirrors branch_successor in mach_ir/src/ir.fl. For a repeated
    successor count matching occurrences, not all earlier branches. -/
def Block.branchEdge (b : Block) (pos target : Nat) : Option Edge :=
  let es := b.succs.filter (fun e => e.target == target)
  let n := ((b.insts.take pos).flatMap Inst.targets).count target
  if es.length == 1 then es.head? else es[n]?

def jump (f : Func) (s : State) (target : Nat) : Option State := do
  let b ← f.blocks[s.block]?
  let edge ← b.branchEdge s.pos target
  let dst ← f.blocks[edge.target]?
  let t ← parallel s s dst.params edge.args
  return { t with block := edge.target, pos := 0 }

def propagatesOrigin : Opcode → Bool
  | .x86 .mov_rr64 | .x86 .lea_disp | .x86 .lea_sib | .x86 .add_ri32
  | .x86 .sub_ri32 | .x86 .add_rr64 | .x86 .sub_rr64
  | .arm .mov_rr64 | .arm .copy_to_fixed | .arm .copy_from_fixed
  | .arm .add_ri12 | .arm .sub_ri12 | .arm .add_rr64 | .arm .sub_rr64
  | .arm .ptr_elem | .arm .add_r_shift | .arm .sub_r_shift => true
  | _ => false

def derivedOrigin (s : State) (i : Inst) (r : RegFile) (d : Nat) : Option Ptr := do
  guard (propagatesOrigin i.op)
  let [p] := i.uses.filterMap s.origins | none
  let a ← r d
  guard (p.storage ≤ a ∧ a < Memory.addressLimit)
  return { p with offset := a - p.storage }

def pureNext (s : State) (i : Inst) (r : RegFile) : State :=
  { s.advance with regs := r
                   flags := if i.flags.defsFlags then none else s.flags
                   origins := fun k => if k ∈ i.defs then derivedOrigin s i r k else s.origins k }

end Flurry.Neo.Mach
