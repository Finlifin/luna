import Flurry.Neo.TPDE.Decode

namespace Flurry.Neo.TPDE

/- Normalized GP part of TpdeValueSlot. A clean nonresident slot needs
   either a home or a rematerializable definition. The validator refuses
   missing sources even where the production helper emits a default zero. -/
structure Slot where
  reg : Option Nat := none
  dirty : Bool := false
  fixed : Bool := false
  refs : Nat := 0
  home : Option Int := none
  imm : Option Nat := none
  deriving DecidableEq, Repr

structure Context where
  base : Nat
  frame : Frame
  bank : Bank
  slots : Nat → Slot
  depth : Nat := 0
  codeRev : List Inst := []

def Context.init (c : Config) (base : Nat) (a : Analysis) : Context :=
  { base, frame := a.frame, bank := { masks := c.masks .gp },
    slots := fun i => { refs := a.refs i, imm := a.constants i } }

def Context.code (s : Context) := s.codeRev.reverse

def Context.emit (s : Context) (inst : Inst) : Context :=
  { s with codeRev := inst :: s.codeRev }

def Context.emitAll (s : Context) (is : List Inst) : Context :=
  { s with codeRev := is.reverse ++ s.codeRev }

theorem Context.emitAll_code (s : Context) (is : List Inst) :
    (s.emitAll is).code = s.code ++ is := by simp [code, emitAll]

def Context.setSlot (s : Context) (i : Nat) (sl : Slot) : Context :=
  { s with slots := put s.slots i sl }

def Context.bind (s : Context) (i r : Nat) (dirty : Bool) (pin : Bool := false) : Context :=
  let sl := { s.slots i with reg := some r, dirty, fixed := pin }
  { s.setSlot i sl with bank := s.bank.bind r i pin }

def Context.clear (s : Context) (r i : Nat) : Context :=
  let sl := { s.slots i with reg := none, dirty := false, fixed := false }
  { s.setSlot i sl with bank := s.bank.unbind r }

def Context.ensureHome (s : Context) (i : Nat) : Option (Context × Int) := do
  if let some off := (s.slots i).home then return (s, off)
  let (frame, off) ← s.frame.reserve 8 8
  let sl := { s.slots i with home := some off }
  return ({ s.setSlot i sl with frame }, off)

def Context.spill (s : Context) (r : Nat) : Option Context := do
  let some i := s.bank.owner r | return s
  let sl := s.slots i
  guard (sl.reg = some r)
  if sl.dirty && sl.imm.isNone then
    let (s', off) ← s.ensureHome i
    let frame := { s'.frame with spills := s'.frame.spills + 1 }
    return { (s'.emit (.store off r)).clear r i with frame }
  return s.clear r i

def Context.acquire (s : Context) : Option (Context × Nat) := do
  let r ← s.bank.select
  let advanced := { s with bank := s.bank.advance r }
  let next ← advanced.spill r
  return (next, r)

def Context.atCall (s : Context) : Option Context :=
  s.bank.callerSpill.foldlM Context.spill s

def Context.atBoundary (s : Context) : Option Context :=
  s.bank.boundarySpill.foldlM Context.spill s

def materializeConst (arch : Arch) (dst value : Nat) : Inst :=
  match arch with
  | .x86_64 =>
    if value = 0 then .zero32 dst
    else if value < 2^32 then .mov32 dst value else .mov64 dst value
  | .aarch64 => .mov64 dst value

theorem materializeConst_correct {α : Type} (d : Domain α) (m : File α) (arch : Arch)
    (r v : Nat) : Inst.exec d m (materializeConst arch r v) (.reg r) = some (d.lit v) := by
  cases arch with
  | aarch64 => simp [materializeConst, Inst.exec]
  | x86_64 =>
    simp only [materializeConst]
    split
    · subst v; simp [Inst.exec]
    · split
      next h => simp [Inst.exec, Nat.mod_eq_of_lt h]
      next => simp [Inst.exec]

def Context.move (s : Context) (dst src : Nat) : Context :=
  if dst = src then s else s.emit (.mov dst src)

def Context.materialize (s : Context) (i r : Nat) : Option Context := do
  let sl := s.slots i
  if let some hw := sl.reg then
    guard (s.bank.owner hw = some i)
    return s.move r hw
  if let some v := sl.imm then
    return s.emit (materializeConst s.frame.arch r v)
  let off ← sl.home
  return s.emit (.load r off)

structure Lock where
  slot : Nat
  reg : Nat
  deriving DecidableEq, Repr

def Context.lock (s : Context) (r : Nat) : Context := { s with bank := s.bank.lock r }

def Context.load (s : Context) (i : Nat) : Option (Context × Lock) := do
  if let some hw := (s.slots i).reg then
    guard (s.bank.owner hw = some i)
    return (s.lock hw, ⟨i, hw⟩)
  let (s', hw) ← s.acquire
  let loaded ← s'.materialize i hw
  -- AArch64 deliberately avoids caching rematerializable constants.
  let cache := if s.frame.arch = .aarch64 ∧ (s.slots i).imm.isSome then loaded
               else loaded.bind i hw false
  return (cache.lock hw, ⟨i, hw⟩)

def Context.release (s : Context) (l : Lock) : Context :=
  let bank := s.bank.unlock l.reg
  let sl := s.slots l.slot
  let sl' := { sl with refs := sl.refs - 1 }
  if s.depth = 0 ∧ sl'.refs = 0 ∧ sl'.fixed = false then
    { s.setSlot l.slot { sl' with reg := none } with bank := bank.releaseIfOwner l.reg l.slot }
  else { s.setSlot l.slot sl' with bank }

theorem Context.loop_keeps_resident (s : Context) (l : Lock) (h : s.depth ≠ 0) :
    ((s.release l).slots l.slot).reg = (s.slots l.slot).reg ∧
    (s.release l).bank.owner = s.bank.owner := by
  simp [release, h, setSlot, Bank.unlock]

theorem Context.bound_pair (s : Context) (i r : Nat) (d f : Bool) :
    ((s.bind i r d f).slots i).reg = some r ∧
    (s.bind i r d f).bank.owner r = some i := by
  simp [bind, setSlot, Bank.bind]

def Context.emitOp (s : Context) (id : Nat) (a : Alu) (x y : Flow.Val) : Option Context := do
  let lhs := slot s.base x
  let rhs := slot s.base y
  let (s₁, l) ← s.load lhs
  if s.frame.arch = .x86_64 then
    if let some lo := (s.slots rhs).imm.bind foldImm then
      let (s₂, dst) ← s₁.acquire
      let s₃ := s₂.emitAll (immForm a dst l.reg lo)
      return (s₃.release l).bind id dst true
  let (s₂, r) ← s₁.load rhs
  let (s₃, dst) ← s₂.acquire
  let s₄ := s₃.emitAll (regForm s.frame.arch a dst l.reg r.reg)
  return ((s₄.release r).release l).bind id dst true

def Context.definition (s : Context) : Definition → Option Context
  | .literal i v => if (s.slots i).imm = some v then some s else none
  | .binary i a x y => s.emitOp i a x y

def Context.finishReturn (s : Context) (v : Flow.Val) : Option Context := do
  let i := slot s.base v
  if s.frame.arch = .aarch64 then return ← s.materialize i 0
  let (s', l) ← s.load i
  return (s'.move 0 l.reg).release l

def Config.incoming (cfg : Config) (i : Nat) : Place :=
  if let some hw := cfg.paramRegs[i]? then .reg hw
  else
    let j := i - cfg.paramRegs.length
    match cfg.arch with
    | .x86_64 => .frame (Int.ofNat (16 + 8*j))
    | .aarch64 => .incoming j

def bindParam (cfg : Config) (s : Context) (p : Flow.Val × Nat) : Option Context := do
  let i := slot s.base p.1
  match cfg.incoming p.2 with
  | .reg r =>
    guard ((s.bank.owner r).isNone)
    return s.bind i r true
  | .frame off => return s.setSlot i { s.slots i with home := some off }
  | .incoming j =>
    let (s', off) ← s.ensureHome i
    return s'.emit (.importWord off j)

structure Product where
  code : List Inst
  saves : List Nat
  spills : Nat
  frame : FinalFrame
  deriving DecidableEq, Repr

def emitBody (cfg : Config) (g : Flow.Graph) (b : Body) : Option Product := do
  guard (cfg.cc ≠ .cold)
  guard (g.nodes.length < 0x40000000)
  let a ← analyze cfg.arch g
  let init := Context.init cfg g.nodes.length a
  let enter ← b.args.zipIdx.foldlM (bindParam cfg) init
  let endBody ← b.defs.foldlM Context.definition enter
  let s ← endBody.finishReturn b.result
  let saves := s.bank.saved
  let stack := decide (cfg.paramRegs.length < b.args.length)
  let frame := s.frame.finish saves.length 0 (decide (cfg.arch = .x86_64)) stack
  guard (frame.accepts cfg.maxFrame)
  return ⟨s.code, saves, s.frame.spills, frame⟩

def compile (cfg : Config) (g : Flow.Graph) : Option Product := do
  let b ← project g
  emitBody cfg g b

end Flurry.Neo.TPDE
