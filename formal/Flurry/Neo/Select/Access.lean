import Flurry.Neo.Select.Indexed
import Flurry.Neo.Flow.Access

namespace Flurry.Neo.Select.Indexed

/-- Preserve the pointer capability even though both base and index
ultimately occupy GPRs. Invalid address calculations fault before a load. -/
theorem displace_zero (p : Ptr) (h : p.addr < modulus) :
    Flow.displace p 0 = .ok p := by
  have zero : Flow.asSigned 32 0 = 0 := rfl
  have side : p.storage + p.offset < 2^64 := h
  simp [Flow.displace, zero, Nat.not_le.mpr side]

def addressNode (stride : Nat) : Flow.Node :=
  { op := .ptr_elem, ty := 50,
    packet := some { inputs := [.arg 0,.arg 1], outputs := [50], aux := [stride] } }

def Size.ty : Size → Nat
  | .byte => 19
  | .half => 20
  | .word => 21
  | .double => 22

def accessNode (d : Direction) (w : Size) (token : Nat) : Flow.Node :=
  let pkt : Flow.Packet := { aux := [0,w.bytes], stateIn := [token], stateOut := [token] }
  match d with
  | .load =>
    { op := .mem_load, ty := w.ty, flags := .io
      packet := some { pkt with inputs := [.out 0], outputs := [w.ty] } }
  | .store =>
    { op := .mem_store, ty := 0, flags := .io
      packet := some { pkt with inputs := [.out 0,.arg 2] } }

def binding (d : Direction) : Regs :=
  ⟨loc (.arg 0), loc (.arg 1), loc (if d = .load then .out 1 else .arg 2)⟩

theorem matches_address (arch : Arch) (w : Size) (s token : Nat) (d : Direction)
    (form : Form) (h : form? arch w s = some form) :
    matchIndexed arch (addressNode s) (accessNode d w token) 0 1 1 =
      some (inst 1 (token%65536) d w form (binding d)) := by
  cases d <;> cases w <;>
    simp [matchIndexed, addressNode, accessNode, Flow.Node.inputs, Flow.Node.aux,
      Flow.Node.stateIn, Flow.Node.stateOut, Flow.Flags.io, Size.ty, chain, binding, h] <;> rfl

theorem ptr_elem (stride j : Nat) (p : Ptr) (fits : (p.advance (j*stride)).addr < modulus) :
    Flow.evalPure (addressNode stride) [.ptr p, .bits 64 j] =
      .ok (.ptr (p.advance (j*stride))) := by
  change (do
    let q ← Flow.displace (p.advance (j*stride)) 0
    pure (Value.ptr q)) = _
  rw [displace_zero _ fits] <;> rfl

def observe (size : Nat) : Option (Memory × Option Nat) → Except Fault Flow.Action
  | none => .error .invalidMemory
  | some (mem, none) => .ok ⟨.unit, mem, []⟩
  | some (mem, some x) => .ok ⟨.bits (8*size) x, mem, []⟩

def arguments (dir : Direction) (w : Size) (q : Ptr) (value : Nat) : List Value :=
  match dir with
  | .load => [.ptr q]
  | .store => [.ptr q, .bits (8*w.bytes) value]

theorem load_source (m : Memory) (q : Ptr) (w : Size) (token : Nat) (h : q.addr < modulus) :
    Flow.memoryAction m (accessNode .load w token) [.ptr q] =
      Flow.load m q w.bytes 1 false false := by
  have plain : (w.ty == 50 || w.ty == 51) = false := by cases w <;> rfl
  change (do
    let p ← Flow.displace q 0
    Flow.load m p w.bytes 1 false (w.ty == 50 || w.ty == 51)) = _
  rw [displace_zero _ h, plain] <;> rfl

theorem store_source (m : Memory) (q : Ptr) (w : Size) (token : Nat)
    (v : Value) (h : q.addr < modulus) :
    Flow.memoryAction m (accessNode .store w token) [.ptr q,v] =
      Flow.store m q w.bytes 1 false v := by
  change (do
    let p ← Flow.displace q 0
    Flow.store m p w.bytes 1 false v) = _
  rw [displace_zero _ h] <;> rfl

/-- The result includes the trace and the whole successor memory. A
zero-displacement plain memory packet never adds a volatile observation. -/
theorem action_exact (m : Memory) (p : Ptr) (d : Direction) (w : Size)
    (token s j value : Nat) (fits : (p.advance (j*s)).addr < modulus) :
    let a := Access.mk (binding d) d w.bytes s (token%65536)
    observe w.bytes (a.execute m p j 1 value) =
      Flow.memoryAction m (accessNode d w token) (arguments d w (p.advance (j*s)) value) := by
  cases d with
  | load =>
    change observe w.bytes
      ((m.read (p.advance (j*s)) w.bytes 1).map fun n => (m, some n)) =
        Flow.memoryAction m (accessNode .load w token) [.ptr (p.advance (j*s))]
    rw [load_source m _ w token fits, Flow.load]
    cases m.read (p.advance (j*s)) w.bytes 1 <;> rfl
  | store =>
    change observe w.bytes
      ((m.write (p.advance (j*s)) w.bytes 1 value).map fun mem => (mem, none)) =
        Flow.memoryAction m (accessNode .store w token)
          [.ptr (p.advance (j*s)), .bits (8*w.bytes) value]
    rw [store_source m _ w token _ fits, Flow.store]
    cases m.write (p.advance (j*s)) w.bytes 1 value <;> rfl

/-- For each legal array stride and either host, project the generated
instructions and compare to evaluation of both actual Flow nodes. The
address-space bound does not assume that a memory access succeeds. -/
theorem selection_exact (arch : Arch) (m : Memory) (p : Ptr) (d : Direction)
    (w : Size) (token s j value : Nat) (form : Form) (legal : form? arch w s = some form)
    (fits : (p.advance (j*s)).addr < modulus) :
    Flow.evalPure (addressNode s) [.ptr p,.bits 64 j] = .ok (.ptr (p.advance (j*s))) ∧
    ∃ i a, matchIndexed arch (addressNode s) (accessNode d w token) 0 1 1 = some i ∧
      project i = some a ∧
      observe a.width (a.execute m p j 1 value) =
        Flow.memoryAction m (accessNode d w token) (arguments d w (p.advance (j*s)) value) := by
  refine ⟨ptr_elem s j p fits, _, ⟨binding d, d, w.bytes, s, token%65536⟩,
    matches_address arch w s token d form legal, ?_, action_exact m p d w token s j value fits⟩
  rw [project_inst, stride_exact arch w s form legal]

end Flurry.Neo.Select.Indexed
