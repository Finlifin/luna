import Flurry.Neo.ABI.Layout

/-!
Physical register numbers from the two `target_*/src/{abi,regs}.fl` files.
List length is the effective count. The padding entries in Neo's fixed-size
register arrays are inaccessible. A logical argument slot is not a PReg.
-/
namespace Flurry.Neo.ABI

inductive Platform where
  | sysv64
  | aapcs64
  | darwin
  deriving Repr, DecidableEq

inductive LinkConv where
  | flurryFast | cAbi | systemAbi | stdcall | win64 | sysv64 | cold
  deriving Repr, DecidableEq

inductive CallSite where
  | inherited | flurryFast | platform | cold
  deriving Repr, DecidableEq

inductive Conv where
  | sysv64 | x86Fast | x86Cold | aapcs64 | darwin | armFast | armCold | armOsdc
  deriving Repr, DecidableEq

/-- The fallthrough in native_pipeline_codegen.fl currently includes
system, stdcall and win64. This dispatch alone does not implement these ABIs. -/
def Platform.resolve (p : Platform) : LinkConv → Conv
  | .cAbi | .sysv64 => match p with
    | .sysv64 => .sysv64
    | .aapcs64 => .aapcs64
    | .darwin => .darwin
  | .cold => if p = .sysv64 then .x86Cold else .armCold
  | _ => if p = .sysv64 then .x86Fast else .armFast

def forCall (p : Platform) (ambient : Conv) : CallSite → Conv
  | .inherited => ambient
  | .flurryFast => p.resolve .flurryFast
  | .platform => p.resolve .cAbi
  | .cold => p.resolve .cold

structure VaList where
  size : Nat
  align : Nat
  isPointer : Bool
  stackOnly : Bool
  gpSave : Nat
  fpSave : Nat
  deriving Repr, DecidableEq

def Platform.vaList : Platform → VaList
  | .sysv64 => ⟨24, 8, false, false, 48, 128⟩
  | .aapcs64 => ⟨32, 8, false, false, 64, 128⟩
  | .darwin => ⟨8, 8, true, true, 0, 0⟩

structure RegSpec where
  gpArgs : List Nat
  gpRets : List Nat
  fpArgs : Nat
  fpRets : Nat
  gpAlloc : Nat
  gpPreserved : Nat
  gpClobbered : Nat
  fpPreserved : Nat
  fpClobbered : Nat
  fpSaveBytes : Nat
  ipra : Bool
  redZone : Nat
  stackAlignment : Nat := 16
  packedSubword : Bool := false
  unnamedOnStack : Bool := false
  deriving Repr, DecidableEq

def sysvRegs : RegSpec := {
  gpArgs := [7, 6, 2, 1, 8, 9], gpRets := [0, 2], fpArgs := 8, fpRets := 2
  gpAlloc := 0xffcf, gpPreserved := 0xf028, gpClobbered := 0x0fc7
  fpPreserved := 0, fpClobbered := 0xffff, fpSaveBytes := 0
  ipra := false, redZone := 128 }

def aapcsRegs : RegSpec := {
  gpArgs := [0, 1, 2, 3, 4, 5, 6, 7], gpRets := [0, 1], fpArgs := 8, fpRets := 4
  gpAlloc := 0x1ff8ffff, gpPreserved := 0x1ff80000, gpClobbered := 0x0003ffff
  fpPreserved := 0x0000ff00, fpClobbered := 0xffff00ff, fpSaveBytes := 8
  ipra := false, redZone := 0 }

def Conv.regs : Conv → RegSpec
  | .sysv64 => sysvRegs
  | .x86Fast => {sysvRegs with
      gpArgs := [7, 6, 2, 1, 8, 9, 10, 0], gpRets := [0, 2, 1, 6]
      fpRets := 4, ipra := true, redZone := 0}
  | .x86Cold => {sysvRegs with
      gpArgs := [7, 6, 2], gpRets := [], fpArgs := 0, fpRets := 0
      gpClobbered := 0x0800, gpPreserved := 0xf7ef, fpClobbered := 0
      ipra := true, redZone := 0}
  | .aapcs64 => aapcsRegs
  | .darwin => {aapcsRegs with redZone := 128, packedSubword := true, unnamedOnStack := true}
  | .armFast | .armOsdc => {aapcsRegs with gpRets := [0, 1, 2, 3], ipra := true}
  | .armCold => {aapcsRegs with
      gpArgs := [0, 1, 2, 3], gpRets := [], fpArgs := 0, fpRets := 0
      gpPreserved := 0x1ff8ffff, gpClobbered := 0x30000
      fpPreserved := 0x3fffffff, fpClobbered := 0, ipra := true}

def Platform.regs (p : Platform) : RegSpec := (p.resolve .cAbi).regs

def Platform.sret : Platform → Nat
  | .sysv64 => 7
  | .aapcs64 | .darwin => 8

def Platform.shiftsGP (p : Platform) : Bool := decide (p = .sysv64)
def Platform.echoSret (p : Platform) : Bool := decide (p = .sysv64)

theorem Conv.saved_disjoint (cc : Conv) :
    (cc.regs.gpPreserved &&& cc.regs.gpClobbered) = 0 ∧
    (cc.regs.fpPreserved &&& cc.regs.fpClobbered) = 0 := by
  cases cc <;> decide

theorem Conv.distinct_gp (cc : Conv) :
    cc.regs.gpArgs.Nodup ∧ cc.regs.gpRets.Nodup := by
  cases cc <;> decide

theorem Platform.hidden_reserved (p : Platform) :
    p.sret ∉ p.regs.gpArgs.drop (if p.shiftsGP then 1 else 0) := by
  cases p <;> decide

theorem Platform.va_area (p : Platform) :
    p.vaList.gpSave = (if p.regs.unnamedOnStack then 0 else p.regs.gpArgs.length * 8) ∧
    p.vaList.fpSave = (if p.regs.unnamedOnStack then 0 else p.regs.fpArgs * 16) := by
  cases p <;> decide

inductive Location where
  | gp (reg : Nat)
  | fp (reg : Nat)
  | stack (byteOffset : Nat)
  deriving Repr, DecidableEq

/-- Physical GP assignment for an ordinary single-word private operand.
The hidden x86 result buffer is already included in the port list. -/
def gpLocation (cc : Conv) (index : Nat) : Location :=
  match cc.regs.gpArgs[index]? with
  | some r => .gp r
  | none => .stack ((index - cc.regs.gpArgs.length) * 8)

def gpStackSize (cc : Conv) (arity : Nat) : Nat :=
  roundUp ((arity - cc.regs.gpArgs.length) * 8) cc.regs.stackAlignment

theorem gpStackSize_aligned (cc : Conv) (arity : Nat) :
    gpStackSize cc arity % cc.regs.stackAlignment = 0 :=
  roundUp_aligned _ _ (by cases cc <;> decide)

theorem gpLocation_in_frame (cc : Conv) (i n off : Nat) (hi : i < n)
    (h : gpLocation cc i = .stack off) : off + 8 ≤ gpStackSize cc n := by
  unfold gpLocation at h
  cases he : cc.regs.gpArgs[i]? with
  | some r => rw [he] at h; contradiction
  | none =>
    rw [he] at h
    have hb := List.getElem?_eq_none_iff.mp he
    have ho : (i - cc.regs.gpArgs.length) * 8 = off := by injection h
    refine Nat.le_trans ?_ (le_roundUp _ _)
    omega

/-- A register ID can repeat between GP and FP banks but their locations
remain distinct. This lemma also covers the first register-to-stack boundary. -/
theorem gpLocation_injective (cc : Conv) {i j : Nat}
    (h : gpLocation cc i = gpLocation cc j) : i = j := by
  unfold gpLocation at h
  cases hi : cc.regs.gpArgs[i]? <;> cases hj : cc.regs.gpArgs[j]? <;>
    rw [hi, hj] at h
  · have bi := List.getElem?_eq_none_iff.mp hi
    have bj := List.getElem?_eq_none_iff.mp hj
    injection h with ho
    omega
  · contradiction
  · contradiction
  · obtain ⟨bi, ei⟩ := List.getElem?_eq_some_iff.mp hi
    obtain ⟨bj, ej⟩ := List.getElem?_eq_some_iff.mp hj
    exact cc.distinct_gp.1.eq_of_getElem_eq bi bj
      (ei.trans ((Location.gp.inj h).trans ej.symm))

end Flurry.Neo.ABI
