import Flurry.Neo.X86.Machine
import Flurry.Neo.Pipeline.Finite

/-! Register pushes and pops for private, non-escaping leaf frames.
A saved word records its address and pointer provenance. Memory operands
are excluded in this view, so no other instruction can alias a saved slot.
The caller's return address remains abstract as in X86.machineFor. -/
namespace Flurry.Neo.X86.PrivateStack

structure Cell where
  addr : Nat
  value : Nat
  tag : Option Ptr

structure Frame where
  cpu : State
  saved : List Cell := []

def push (s : Frame) (r : Gpr) : Option Frame :=
  let sp := s.cpu.bank.regs 4
  if 8 ≤ sp then
    let cell := Cell.mk (sp-8) (s.cpu.bank.regs r) (s.cpu.tags r)
    some ⟨{s.cpu.write 4 (sp-8) with pc := s.cpu.pc+1},cell :: s.saved⟩
  else none

def pop (s : Frame) (r : Gpr) : Option Frame :=
  match s.saved with
  | [] => none
  | cell :: tail =>
    if s.cpu.bank.regs 4 = cell.addr then
      let out := (s.cpu.write 4 (cell.addr+8)).write r cell.value cell.tag
      some ⟨{out with pc := s.cpu.pc+1},tail⟩
    else none

def dispatch (code rest : Bytes) (s : Frame) : Option Frame := do
  let op ← rest.head?
  if 0x50 ≤ op.val ∧ op.val < 0x58 then push s (regOf (op.val-0x50))
  else if 0x58 ≤ op.val ∧ op.val < 0x60 then pop s (regOf (op.val-0x58))
  else
    let (i,_) ← decode rest
    match i with
    | .mem .. => none
    | .ret => do
      guard s.saved.isEmpty
      return {s with cpu := ← X86.step code s.cpu}
    | _ => return {s with cpu := ← X86.step code s.cpu}

def step (code : Bytes) (s : Frame) : Option Frame :=
  match s.cpu.exit with
  | some _ => none
  | none => dispatch code (code.drop s.cpu.pc) s

def machine (cc : ABI.Conv) (code : Bytes) : Machine Frame where
  initial i s := ∃ rs : Regs, (∀ r, rs r < 2^64) ∧ 8 ≤ rs 4 ∧
    entry cc i rs = some s.cpu ∧ s.saved = []
  step s tr t := tr = [] ∧ step code s = some t
  final s e m := s.cpu.exit = some e ∧ s.cpu.mem = m ∧ s.saved = []

theorem determinate (cc : ABI.Conv) (code : Bytes) : (machine cc code).Determinate where
  step l r := ⟨l.1.trans r.1.symm,Option.some.inj (l.2.symm.trans r.2)⟩
  exit l r := ⟨Option.some.inj (l.1.symm.trans r.1),l.2.1.symm.trans r.2.1⟩
  terminal fin next := by
    have h := next.2
    simp [step, fin.1] at h

theorem unbalanced (s : Frame) (h : s.saved ≠ []) (code : Bytes)
    (ret : (code.drop s.cpu.pc).head? = some 0xc3) :
    step code s = none := by
  unfold step
  cases s.cpu.exit with
  | some => rfl
  | none =>
    cases rest : code.drop s.cpu.pc with
    | nil => simp_all
    | cons b bs =>
      rw [rest] at ret
      have hb : b = 0xc3 := Option.some.inj ret
      subst b
      cases s with
      | mk cpu stack =>
        cases stack with
        | nil => contradiction
        | cons =>
          cases bs with
          | nil => rfl
          | cons x xs =>
            have fail : RR.decode (0xc3 :: x :: xs) = none := by
              change RR.decodeBody 0 (0xc3 :: x :: xs) = none
              rw [RR.decodeBody]
              split <;> rfl
            have dec : decode (0xc3 :: x :: xs) = some (.ret, x :: xs) := by
              rw [decode,fail]
              rfl
            simp only [dispatch,dec]
            rfl

end Flurry.Neo.X86.PrivateStack
