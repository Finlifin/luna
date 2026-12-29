import Flurry.Neo.Lower.Translate
import Flurry.Neo.Flow.Access
import Flurry.Neo.IIR.Operations
import Flurry.Neo.IIR.Verify

namespace Flurry.Neo.Lower

theorem base_displacement (p : Ptr) (h : p.addr < 2^64) :
    Flow.displace p 0 = .ok p := by
  have zero : Flow.asSigned 32 0 = 0 := by rfl
  unfold Ptr.addr at h
  simp [Flow.displace, zero, Nat.not_le.mpr h]

private theorem source_byte (m : Memory) (p : Ptr) :
    IIR.load {} m p {core := 19} =
    (do
      let x ← IIR.need .invalidMemory (m.read p 1 1)
      pure (.bits 8 (x % 256))) := by rfl

private theorem target_byte (m : Memory) (p : Ptr) (a : Flow.Val) (rid : Nat)
    (origin : Option Nat) (bound : p.addr < 2^64) :
    Flow.memoryAction m (memNode rid origin a 0 1 19 none false) [.ptr p] =
      Flow.load m p 1 1 false false := by
  change (do
    let q ← Flow.displace p 0
    Flow.load m q 1 1 false false) = _
  rw [base_displacement p bound] <;> rfl

theorem byte_simulation {m : Memory} {p : Ptr} {v : Nat}
    (h : m.read p 1 1 = some v) (small : v < 256) (bound : p.addr < 2^64)
    (a : Flow.Val) (rid : Nat) (origin : Option Nat) :
    IIR.load {} m p {core := 19} = .ok (.bits 8 v) ∧
    Flow.memoryAction m (memNode rid origin a 0 1 19 none false) [.ptr p] =
      .ok ⟨.bits 8 v, m, []⟩ := by
  constructor
  · rw [source_byte, h]
    change (.ok (Value.bits 8 (v % 256)) : Except Fault Value) = _
    rw [Nat.mod_eq_of_lt small]
  · rw [target_byte m p a rid origin bound, Flow.load, h] <;> rfl

theorem stale_byte {m : Memory} {p : Ptr}
    (dead : m.alive p = false) (bound : p.addr < 2^64)
    (a : Flow.Val) (rid : Nat) (origin : Option Nat) :
    IIR.load {} m p {core := 19} = .error .invalidMemory ∧
    Flow.memoryAction m (memNode rid origin a 0 1 19 none false) [.ptr p] =
      .error .invalidMemory := by
  constructor
  · rw [source_byte, Memory.read_rejected dead] <;> rfl
  · rw [target_byte m p a rid origin bound]
    exact Flow.stale_load dead 1 1 false false

theorem reload_byte {m m' : Memory} {p : Ptr} {v : Nat}
    (write : m.write p 1 1 v = some m') (small : v < 256) (bound : p.addr < 2^64)
    (a : Flow.Val) (rid : Nat) (origin : Option Nat) :
    IIR.load {} m' p {core := 19} = .ok (.bits 8 v) ∧
    Flow.memoryAction m' (memNode rid origin a 0 1 19 none false) [.ptr p] =
      .ok ⟨.bits 8 v, m', []⟩ := by
  have read : m'.read p 1 1 = some (v % 256) := Memory.read_write write
  rw [Nat.mod_eq_of_lt small] at read
  exact byte_simulation read small bound a rid origin

namespace IndexBoundary

/-- verify_operands.fl check_binary requires a pointee result for a pointer
base. native_lower_aggregates.fl lower_ptr_elem emits a ptr_elem packet
without an explicit load on this edge. The distinction matters even for
index zero in live storage. -/
def index : IIR.Inst :=
  { op := .ptr_elem, inputs := [0,1], ty := {core := 19}, aux := [0,0] }

def indexing : IIR.IirUnit :=
  { body := [
      { op := .local, ty := {core := 50} },
      { op := .lit_u64, ty := {core := 25} },
      index ]
    spans := [.source 0 1, .source 2 1, .source 0 4]
    root := 2, locals := [{core := 50}], params := [{slot := some 0, ty := {core := 50}}]
    retTy := {core := 19} }

theorem indexing_checked : IIR.checkUnit {} indexing = true := by rfl

def addressNode : Flow.Node :=
  { op := .ptr_elem, origin := some 2, ty := 19
    packet := some { inputs := [.arg 0,.out 1], outputs := [19], aux := [1,0] } }

theorem source_reads {m : Memory} {p : Ptr} {v : Nat}
    (h : m.read p 1 1 = some v) (small : v < 256) (bound : p.addr < 2^64) :
    let s : IIR.State := {ctrl := .eval 2, mem := m}
    IIR.evalMemory {units := [indexing], entry := 0} s indexing index [.ptr p,.bits 64 0] =
      IIR.give s (.bits 8 v) := by
  let s : IIR.State := {ctrl := .eval 2, mem := m}
  have read := (byte_simulation h small bound (.arg 0) 0 (some 2)).1
  change (do
    let x ← IIR.load {} m (p.advance 0) {core := 19}
    IIR.give s x) = _
  rw [Ptr.advance_zero, read] <;> rfl

theorem target_addresses (p : Ptr) (h : p.addr < 2^64) :
    Flow.evalPure addressNode [.ptr p,.bits 64 0] = .ok (.ptr p) := by
  change (do
    let q ← Flow.displace (p.advance 0) 0
    pure (Value.ptr q) : Except Fault Value) = _
  rw [Ptr.advance_zero, base_displacement p h] <;> rfl

theorem missing_load (p : Ptr) (h : p.addr < 2^64) (v : Nat) :
    Flow.evalPure addressNode [.ptr p,.bits 64 0] ≠ .ok (.bits 8 v) := by
  rw [target_addresses p h]
  intro eq
  cases eq

end IndexBoundary
end Flurry.Neo.Lower
