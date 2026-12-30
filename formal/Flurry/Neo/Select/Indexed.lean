import Flurry.Neo.Select.Scalar
import Flurry.Neo.Concurrency.Footprint

/-!
`try_match_indexed_addr` and the scalar SIB branches of `isel_mem.fl`.
We model the zero displacement, single-use ptr_elem case. No part of
these proofs grants permission to widen an access to a neighbouring byte.
-/
namespace Flurry.Neo.Select.Indexed

inductive Size where
  | byte | half | word | double
  deriving DecidableEq, Repr

def Size.bytes : Size → Nat
  | .byte => 1
  | .half => 2
  | .word => 4
  | .double => 8

def Size.decode : Nat → Option Size
  | 1 => some .byte
  | 2 => some .half
  | 4 => some .word
  | 8 => some .double
  | _ => none

@[simp] theorem Size.decode_bytes (w : Size) : Size.decode w.bytes = some w := by
  cases w <;> rfl

inductive Direction where
  | load | store
  deriving DecidableEq, Repr

/-- x86 uses a scale operand. AArch64 has just one shift-enable bit. -/
inductive Form where
  | sib (scale : Size)
  | arm (scaled : Bool)
  deriving DecidableEq, Repr

def Form.stride (width : Size) : Form → Nat
  | .sib scale => scale.bytes
  | .arm shifted => if shifted then width.bytes else 1

def form? (target : Arch) (width : Size) (stride : Nat) : Option Form :=
  match target with
  | .x86_64 => (Size.decode stride).map .sib
  | .aarch64 =>
    if stride = 1 then some (.arm false)
    else if stride = width.bytes then some (.arm true) else none

theorem stride_exact (a : Arch) (w : Size) (s : Nat) (form : Form)
    (h : form? a w s = some form) : form.stride w = s := by
  cases a with
  | x86_64 =>
    unfold form? at h
    cases hs : Size.decode s with
    | none => simp [hs] at h
    | some scale =>
      have eq : Form.sib scale = form := by simpa [hs] using h
      subst form
      unfold Size.decode at hs
      split at hs <;> cases hs <;> rfl
  | aarch64 =>
    simp only [form?] at h
    split at h
    · rename_i he
      cases h
      exact he.symm
    · split at h
      · rename_i he
        cases h
        exact he.symm
      · cases h

def sibOp : Direction → Size → Mach.X86MachOp
  | .load, .byte => .movzx_r64_m8_sib
  | .load, .half => .movzx_r64_m16_sib
  | .load, .word => .mov_rm32_sib
  | .load, .double => .mov_rm64_sib
  | .store, .byte => .mov_mr8_sib
  | .store, .half => .mov_mr16_sib
  | .store, .word => .mov_mr32_sib
  | .store, .double => .mov_mr64_sib

def sibInfo : Mach.X86MachOp → Option (Direction × Nat)
  | .movzx_r64_m8_sib => some (.load, 1)
  | .movzx_r64_m16_sib => some (.load, 2)
  | .mov_rm32_sib => some (.load, 4)
  | .mov_rm64_sib => some (.load, 8)
  | .mov_mr8_sib => some (.store, 1)
  | .mov_mr16_sib => some (.store, 2)
  | .mov_mr32_sib => some (.store, 4)
  | .mov_mr64_sib => some (.store, 8)
  | _ => none

theorem sib_width (d : Direction) (w : Size) :
    sibInfo (sibOp d w) = some (d, w.bytes) := by
  cases d <;> cases w <;> rfl

structure Regs where
  base : Nat
  index : Nat
  data : Nat
  deriving DecidableEq, Repr

def memoryFlags : Direction → Mach.InstFlags
  | .load => { hasMemRead := true }
  | .store => { hasMemWrite := true }

/-- Both host selectors cast the first front-end state token to u16.
    This cast is not a proof that all state chains remain distinct. -/
def chain (packet : Flow.Packet) : Nat := packet.stateIn.head?.getD 0 % 65536

def inst (id token : Nat) (d : Direction) (w : Size) (form : Form) (r : Regs) :
    Mach.Inst :=
  let base := rd r.base
  let idx := rd r.index
  let value := rd r.data
  let dst := wr r.data
  let flags := memoryFlags d
  match form, d with
  | .sib s, .load =>
    { id, op := .x86 (sibOp .load w), flags, memChain := token
      operands := [dst, base, idx, imm s.bytes, imm 0] }
  | .sib s, .store =>
    { id, op := .x86 (sibOp .store w), flags, memChain := token
      operands := [base, idx, value, imm s.bytes, imm 0] }
  | .arm b, .load =>
    { id, op := .arm .ldr_idx, flags, memChain := token
      operands := [dst, base, idx, imm w.bytes, imm (if b then 1 else 0)] }
  | .arm b, .store =>
    { id, op := .arm .str_idx, flags, memChain := token
      operands := [value, base, idx, imm w.bytes, imm (if b then 1 else 0)] }

structure Access where
  regs : Regs
  dir : Direction
  width : Nat
  stride : Nat
  token : Nat
  deriving DecidableEq, Repr

/-- Read the actual operands back from the selected instruction. This is
a semantic projection on emitted instructions, not a verifier for arbitrary
Mach IR. Operand classes and ties are checked by the Mach verifier. -/
def project (i : Mach.Inst) : Option Access := do
  let [a,b,c,p,q] := i.operands | none
  match i.op with
  | .x86 op =>
    guard (q.payload = 0)
    let (d,w) ← sibInfo op
    let r : Regs := match d with
      | .load => ⟨b.payload,c.payload,a.payload⟩
      | .store => ⟨a.payload,b.payload,c.payload⟩
    return ⟨r,d,w,p.payload,i.memChain⟩
  | .arm .ldr_idx =>
    return ⟨⟨b.payload,c.payload,a.payload⟩, .load, p.payload,
      if q.payload = 1 then p.payload else 1, i.memChain⟩
  | .arm .str_idx =>
    return ⟨⟨b.payload,c.payload,a.payload⟩, .store, p.payload,
      if q.payload = 1 then p.payload else 1, i.memChain⟩
  | _ => none

theorem project_inst (id token : Nat) (d : Direction) (w : Size) (form : Form) (r : Regs) :
    project (inst id token d w form r) =
      some ⟨r, d, w.bytes, form.stride w, token⟩ := by
  cases form with
  | sib s => cases d <;> cases w <;> rfl
  | arm b => cases d <;> cases b <;> rfl

theorem inst_effects (id token : Nat) (d : Direction) (w : Size) (form : Form) (r : Regs) :
    let i := inst id token d w form r
    i.flags.hasMemRead = decide (d = .load) ∧
    i.flags.hasMemWrite = decide (d = .store) ∧ i.memChain = token ∧
    i.defs = (if d = .load then [r.data] else []) := by
  cases form <;> cases d <;> exact ⟨rfl, rfl, rfl, rfl⟩

def Access.target (a : Access) (p : Ptr) (index : Nat) : Ptr :=
  { p with offset := p.offset + index * a.stride }

def Access.event (a : Access) (p : Ptr) (index : Nat) : Concurrency.Access :=
  let q := a.target p index
  ⟨⟨q.storage, q.generation, q.offset, a.width⟩, decide (a.dir = .store), none⟩

def Access.execute (a : Access) (mem : Memory) (p : Ptr) (index alignment value : Nat) :
    Option (Memory × Option Nat) :=
  let q := a.target p index
  match a.dir with
  | .load => (mem.read q a.width alignment).map fun n => (mem, some n)
  | .store => (mem.write q a.width alignment value).map fun m => (m, none)

/-- Includes out-of-bounds, stale generations, uninitialised reads and
permission failures, since both sides use the same partial memory operation. -/
theorem folded_memory (arch : Arch) (d : Direction) (w : Size) (s id : Nat)
    (packet : Flow.Packet) (r : Regs) (form : Form) (h : form? arch w s = some form)
    (m : Memory) (p : Ptr) (j align value : Nat) :
    let source : Access := ⟨r, d, w.bytes, s, chain packet⟩
    let generated := inst id (chain packet) d w form r
    (project generated).bind (fun a => a.execute m p j align value) =
      source.execute m p j align value ∧
    (project generated).map (fun a => a.event p j) = some (source.event p j) := by
  dsimp only
  rw [project_inst, stride_exact arch w s form h]
  exact ⟨rfl, rfl⟩

theorem no_new_hazard (arch : Arch) (d : Direction) (w : Size) (s id token : Nat)
    (r : Regs) (form : Form) (h : form? arch w s = some form)
    (actual : Access) (hp : project (inst id token d w form r) = some actual)
    (p : Ptr) (j : Nat) (other : Concurrency.Access) :
    (actual.event p j).Hazard other ↔
      ((Access.mk r d w.bytes s token).event p j).Hazard other := by
  rw [project_inst, stride_exact arch w s form h] at hp
  cases hp
  rfl

/-- Pattern capture requires single use separately since the caller owns the
use-count table. The caller establishes absence of prior address materialisation
side effects and resolves the concrete GPRs through its allocation map. -/
def matchIndexed (arch : Arch) (ptrNode memNode : Flow.Node)
    (ptrId memId useCount : Nat) : Option Mach.Inst := do
  guard (ptrNode.op = .ptr_elem ∧ useCount = 1)
  guard (ptrNode.stateIn = [] ∧ ptrNode.stateOut = [])
  guard (memNode.flags.volatile = false ∧ ptrNode.flags.noTrap = true)
  guard (memNode.ty ≠ 50 ∧ memNode.ty ≠ 51)
  let pkt ← memNode.packet
  let [base, idx] := ptrNode.inputs | none
  let stride :: rest := ptrNode.aux | none
  let 0 :: size :: _ := pkt.aux | none
  guard (rest.head?.getD 0 = 0)
  let width ← Size.decode size
  let form ← form? arch width stride
  let (dir, data) ← match memNode.op, pkt.inputs with
    | .mem_load, [.out i] =>
      if i = ptrId then some (Direction.load, loc (.out memId)) else none
    | .mem_store, [.out i, v] =>
      if i = ptrId then some (Direction.store, loc v) else none
    | _, _ => none
  return inst memId (chain pkt) dir width form ⟨loc base, loc idx, data⟩

theorem no_three_byte_access : Size.decode 3 = none := rfl

theorem aarch64_rejects_wrong_scale : form? .aarch64 .double 4 = none := rfl

theorem x86_accepts_independent_scale :
    form? .x86_64 .double 4 = some (.sib .word) := rfl

theorem token_narrowing_collision :
    chain { stateIn := [1] } = chain { stateIn := [65537] } := rfl

theorem token_exact (token : Nat) (tail : List Nat) (h : token < 65536) :
    chain { stateIn := token :: tail } = token := Nat.mod_eq_of_lt h

end Flurry.Neo.Select.Indexed
