import Flurry.Neo.X86.Machine
import Flurry.Neo.Pipeline.Simulation

/-! Executable certificate for a closed scalar image. Unlike fixed-width
instructions, decoding a byte in the middle of another x86 instruction
can succeed. The relation therefore tracks reachable instruction starts,
and requires both edges of a conditional jump to be certified. -/
namespace Flurry.Neo.X86

structure Cell where
  offset : Nat
  width : Nat
  insn : Insn
  deriving DecidableEq, Repr

abbrev Image := List Cell

def lookup (img : Image) (pc : Nat) := img.find? (fun row => row.offset == pc)

def startsAt (img : Image) (pc : Nat) : Bool := (lookup img pc).isSome

def Cell.closed (row : Cell) (img : Image) : Bool :=
  let next := row.offset + row.width
  match row.insn with
  | .ud2 | .ret => true
  | .branch .call _ _ => false
  | .branch b _ displacement =>
    let dst := (next : Int) + displacement
    decide (0 ≤ dst ∧ dst < 2^64) && startsAt img dst.toNat &&
      (decide (b = .jump) || startsAt img next)
  | _ => startsAt img next

/-- This fetch uses instruction lengths from the parser, independent of
the offsets and widths in the assembly listing. -/
def fetch (code : Bytes) (pc : Nat) : Option (Insn × Nat) :=
  let bs := code.drop pc
  match decode bs with
  | none => none
  | some (i, rest) =>
    if rest.length < bs.length ∧ bs.length ≤ rest.length + 15 then
      some (i, bs.length - rest.length)
    else none

def certify (img : Image) (code : Bytes) : Bool :=
  startsAt img 0 && img.all (fun row =>
    decide (fetch code row.offset = some (row.insn, row.width)) && row.closed img)

def imageStep (img : Image) (s : State) : Option State :=
  match s.exit, lookup img s.pc with
  | none, some row => State.eval { s with pc := s.pc + row.width } row.insn
  | _, _ => none

def instructions (img : Image) (cc : ABI.Conv) : Machine State where
  initial := fun input s => ∃ rs : Regs, (∀ r, rs r < 2^64) ∧ entry cc input rs = some s
  step := fun s trace t => trace = [] ∧ imageStep img s = some t
  final := fun s e m => s.exit = some e ∧ s.mem = m

theorem step_fetch {s : State} {code : Bytes} (live : s.exit = none)
    {i : Insn} {n : Nat} (read : fetch code s.pc = some (i, n)) :
    step code s = State.eval { s with pc := s.pc + n } i := by
  unfold fetch at read
  unfold step dispatch
  rw [live]
  cases h : decode (code.drop s.pc) with
  | none => simp [h] at read
  | some decoded =>
    obtain ⟨op, rest⟩ := decoded
    simp only [h] at read
    split at read
    · rename_i ok
      cases read
      simp only [ite_eq_left ok]
      simp [Function.comp_def]
    · contradiction

theorem deliver_pc {args : List Value} {s t : State} {rs : List Nat}
    (h : deliver s rs args = some t) : t.pc = s.pc := by
  induction args generalizing s rs with
  | nil => simp [deliver] at h; cases h; rfl
  | cons a rest ih =>
    cases rs with
    | nil => simp [deliver] at h
    | cons r rs =>
      by_cases ok : r < 16
      · cases v : argWord a with
        | none => simp [deliver, v, ok] at h
        | some pair =>
          obtain ⟨x, p⟩ := pair
          simp [guard, deliver, v, ok] at h
          exact ih (s := s.write (regOf r) x p) h
      · simp [deliver, ok] at h; cases h

theorem entry_pc {cc : ABI.Conv} {input : Input} {rs : Regs} {s : State}
    (h : entry cc input rs = some s) : s.pc = 0 := by
  by_cases accepted : cc = .x86Fast ∨ cc = .sysv64
  · by_cases empty : input.env.isEmpty = true
    · simp [entry, accepted, empty] at h
      exact deliver_pc h
    · simp [entry, accepted, empty] at h; cases h
  · simp [entry, accepted] at h; cases h

def Ready (img : Image) (s : State) : Prop := s.exit = none → startsAt img s.pc = true

theorem Ready.fetch {img : Image} {code : Bytes} {s : State} (ready : Ready img s)
    (ok : certify img code = true) (live : s.exit = none) :
    ∃ row, lookup img s.pc = some row ∧ row.offset = s.pc ∧ row.closed img = true ∧
      X86.fetch code s.pc = some (row.insn, row.width) := by
  have found := ready live
  unfold startsAt at found
  cases e : lookup img s.pc with
  | none => simp [e] at found
  | some row =>
    have foundRow : img.find? (fun c => c.offset == s.pc) = some row := e
    have member : row ∈ img := List.mem_of_find?_eq_some foundRow
    have addr : row.offset = s.pc := by
      have eq := List.find?_some foundRow
      simpa using eq
    have valid := List.all_eq_true.mp (Bool.and_eq_true_iff.mp ok).2 row member
    obtain ⟨parse, closed⟩ := Bool.and_eq_true_iff.mp valid
    exact ⟨row, rfl, addr, closed, addr ▸ of_decide_eq_true parse⟩

theorem Ready.agree {img : Image} {code : Bytes} {s : State} (ready : Ready img s)
    (ok : certify img code = true) : step code s = imageStep img s := by
  cases h : s.exit with
  | some e => simp [step, imageStep, h]
  | none =>
    obtain ⟨row, l, _, _, p⟩ := ready.fetch ok h
    rw [step_fetch h p]
    simp [imageStep, h, l]

private theorem alu_pc (s : State) (b : Bank) (d : Gpr) (op : Op) (tag : Option Ptr) :
    (s.aluResult b d op tag).pc = s.pc := by
  unfold State.aluResult
  split <;> rfl

private theorem bind_some {α β : Type} {x : Option α} {k : α → Option β} {y : β} :
    ((x >>= k) = some y) ↔ ∃ v, x = some v ∧ k v = some y := by
  cases x <;> simp

private theorem memory_pc {s t : State} {w : Size} {op : MemOp} {r : Gpr} {a : Addr}
    (h : s.memory w op r a = some t) : t.pc = s.pc := by
  cases op <;> simp only [State.memory] at h
  · simp only [bind_some] at h
    obtain ⟨_, _, _, _, h⟩ := h
    cases h
    rfl
  · simp only [bind_some] at h
    obtain ⟨_, _, _, _, h⟩ := h
    cases h
    rfl
  · cases h
    rfl

private theorem fallthrough {s t : State} {i : Insn}
    (ordinary : (match i with | .branch .. => false | _ => true) = true)
    (h : s.eval i = some t) : t.pc = s.pc := by
  cases i with
  | branch => contradiction
  | mem => exact memory_pc h
  | rr _ =>
    simp only [State.eval, bind_some] at h
    obtain ⟨_, _, h⟩ := h
    cases h
    apply alu_pc
  | ri =>
    simp only [State.eval, bind_some] at h
    obtain ⟨_, _, h⟩ := h
    cases h
    apply alu_pc
  | cmov =>
    simp only [State.eval, bind_some] at h
    obtain ⟨_, _, h⟩ := h
    cases h
    rfl
  | _ => simp [State.eval] at h; cases h; rfl

theorem Cell.preserves {img : Image} {row : Cell} {s t : State}
    (closed : row.closed img = true) (base : row.offset + row.width = s.pc)
    (h : s.eval row.insn = some t) : Ready img t := by
  intro live
  unfold Cell.closed at closed
  simp only [base] at closed
  cases hi : row.insn with
  | ret => simp [hi, State.eval] at h; cases h; contradiction
  | ud2 => simp [hi, State.eval] at h; cases h; contradiction
  | branch b k d =>
    rw [hi] at h
    rw [hi] at closed
    cases b with
    | call => contradiction
    | jump =>
      simp only [Bool.and_eq_true, decide_eq_true_eq] at closed
      have legal : 0 ≤ (s.pc : Int) + d ∧ (s.pc : Int) + d < 18446744073709551616 :=
        closed.1.1
      simp [State.eval, State.branch, legal] at h
      cases h
      exact closed.1.2
    | conditional cc =>
      simp only [Bool.and_eq_true, decide_eq_true_eq] at closed
      have legal : 0 ≤ (s.pc : Int) + d ∧ (s.pc : Int) + d < 18446744073709551616 :=
        closed.1.1
      cases c : s.bank.flags.test cc with
      | none => simp [State.eval, State.branch, c] at h
      | some take =>
        cases take <;> simp [State.eval, State.branch, c, legal] at h
        · cases h
          simpa using closed.2
        · cases h
          exact closed.1.2
  | _ =>
    have same := fallthrough (i := row.insn) (by rw [hi]) h
    rw [same]
    rw [hi] at closed
    exact closed

theorem Ready.next {img : Image} {code : Bytes} {s t : State} (r : Ready img s)
    (ok : certify img code = true) (h : step code s = some t) : Ready img t := by
  cases l : s.exit with
  | some e => simp [step, l] at h
  | none =>
    obtain ⟨row, _, addr, closed, p⟩ := r.fetch ok l
    rw [step_fetch l p] at h
    exact Cell.preserves closed (by simp [addr]) h

def diagram {img : Image} {code : Bytes} (cc : ABI.Conv) (ok : certify img code = true) :
    Machine.Diagram (instructions img cc) (machineFor cc code) where
  relates := fun s t => s = t ∧ Ready img t
  rank := fun _ => 0
  accepts _ h := h
  start _ t init := by
    refine ⟨t, init, rfl, ?_⟩
    obtain ⟨_, _, h⟩ := init
    intro _
    rw [entry_pc h]
    exact (Bool.and_eq_true_iff.mp ok).1
  simulate s t a u rel h := by
    obtain ⟨eq, r⟩ := rel
    subst t
    have e := h.2
    have src : (instructions img cc).step s a u :=
      ⟨h.1, (r.agree ok).symm.trans e⟩
    exact .inl ⟨u, .single src, rfl, r.next ok e⟩
  finish s _ _ _ rel h := ⟨s, .nil s, rel.1.symm ▸ h⟩
  block s t rel h := by
    obtain ⟨eq, r⟩ := rel
    subst t
    refine ⟨s, .nil s, ?_, h.2⟩
    rintro ⟨a, u, tr, e⟩
    exact h.1 ⟨a, u, tr, (r.agree ok).trans e⟩

theorem image_refines {img : Image} {code : Bytes} (cc : ABI.Conv)
    (ok : certify img code = true) : (instructions img cc).Refines (machineFor cc code) :=
  (diagram cc ok).sound

example : certify [⟨0, 2, .branch .jump .rel8 (-2)⟩] [0xeb, 0xfe] = true := by rfl
example : certify [⟨0, 2, .branch .jump .rel8 (-1)⟩] [0xeb, 0xff] = false := by rfl

end Flurry.Neo.X86
