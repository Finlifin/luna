import Flurry.Neo.X86.Mach
import Flurry.Neo.Mach.WellFormed

/-! Neo x86-64 checked additions use a shared cold UD2. A three-address
addition may not use LEA here because the conditional jump consumes CF or OF.
Plan the body backwards so each branch skips exactly the encoded suffix. -/
namespace Flurry.Neo.X86.CheckedLeaf

def add (d l r : Gpr) : List Insn :=
  if d = r ∧ d ≠ l then [.rr ⟨.w64,.add,d,l⟩]
  else copyIf .w64 d l ++ [.rr ⟨.w64,.add,d,r⟩]

def skip (signed : Bool) (n : Nat) : Option Insn := do
  let k := if Rel.rel8.fits n then Rel.rel8 else Rel.rel32
  guard (k.fits n)
  return .branch (.conditional (if signed then 0 else 2)) k n

theorem skip_target {signed : Bool} {n : Nat} {i : Insn} (ok : skip signed n = some i) :
    ∃ k : Rel, k.fits n = true ∧ i = .branch (.conditional (if signed then 0 else 2)) k n := by
  unfold skip at ok
  generalize (if Rel.rel8.fits n then Rel.rel8 else Rel.rel32) = k at ok
  simp only [guard] at ok
  split at ok
  · rename_i h
    exact ⟨_,h,(Option.some.inj ok).symm⟩
  · contradiction

def checked (f : Mach.Func) (i : Mach.Inst) (suffix : List Insn) : Option (List Insn) := do
  let [dst,left,right,width,sign] := i.operands | none
  guard (dst.isDef && left.isUse && right.isUse)
  guard (dst.cls = .gpr64 ∧ left.cls = .gpr64 ∧ right.cls = .gpr64)
  guard (raw32 width = some 64)
  let signed ← raw32 sign
  guard (signed ≤ 1)
  let d ← resolveGpr f dst
  guard (leafReg d)
  let ops := add d (← resolveGpr f left) (← resolveGpr f right)
  let tail ← emitAll suffix
  return ops ++ (← skip (signed != 0) tail.length) :: suffix

def body (f : Mach.Func) : List Mach.Inst → Option (Bool × List Insn)
  | [] => none
  | i :: rest => do
    match i.op with
    | .x86 .ret =>
      guard rest.isEmpty
      return (false, ← machPlan f i false)
    | .x86 .add_checked =>
      let (_,tail) ← body f rest
      return (true, ← checked f i tail)
    | .x86 .nop | .x86 .mov_rr64 =>
      let (used,tail) ← body f rest
      let ops ← machPlan f i false
      guard (ops.all legalLeaf)
      return (used,ops ++ tail)
    | _ => none

def plan (f : Mach.Func) : Option (List Insn) := do
  guard (f.entry = 0 ∧ f.arch = .x86_64)
  guard (f.callConv = .flurry_fast ∨ f.callConv = .sysv64 ∨ f.callConv = .c_abi)
  guard (f.checkShape && f.slots.isEmpty && f.edits.isEmpty && f.copies.isEmpty)
  let [b] := f.blocks | none
  guard (b.succs.isEmpty && b.params.isEmpty)
  let (true,ops) ← body f b.insts | none
  return ops ++ [.ud2]

def emit (f : Mach.Func) : Option Bytes := do
  checkedEmit (← plan f) []

theorem decoded {f : Mach.Func} {bs : Bytes} (ok : emit f = some bs) :
    ∃ ops, plan f = some ops ∧ Decodes ops bs [] := by
  cases h : plan f with
  | none => simp [emit,h] at ok
  | some ops =>
    have wire : checkedEmit ops [] = some bs := by simpa [emit,h] using ok
    exact ⟨ops,rfl,by simpa using checkedEmit_sound wire⟩

theorem branch_limits :
    skip false 127 = some (.branch (.conditional 2) .rel8 127) ∧
    skip true 128 = some (.branch (.conditional 0) .rel32 128) ∧
    skip true (2^31) = none := by decide

end Flurry.Neo.X86.CheckedLeaf
