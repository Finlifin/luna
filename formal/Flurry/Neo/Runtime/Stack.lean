import Flurry.Neo.Core
import Flurry.Neo.ABI.Layout

/-!
Host OSDC, projected from flurry_rt/src/abi_types.fl, osdc_stack.fl and
driver/src/native_pipeline_lower.fl. Address arithmetic below is mathematical.
The gates include the checks that keep intermediates in unsigned host range.
A lease's receipt names a pool allocation, not an authority to access its bytes.
-/
namespace Flurry.Neo.Runtime

open Flurry.Neo.ABI (Layout)

/-- Runtime record projection. A nested record counts as one field. -/
inductive Record where
  | pool | receipt | drop | evidence | ancestor | context | continuation | token
  deriving DecidableEq, Repr

def Record.layout : Record → Layout
  | .pool | .receipt | .ancestor => { size := 24, align := 8, fields := [0, 8, 16] }
  | .drop => { size := 32, align := 8, fields := [0, 8, 16, 24, 28] }
  | .evidence => { size := 48, align := 8, fields := [0, 8, 16, 24, 32, 40] }
  | .context => { size := 80, align := 8, fields := [0,8,16,24,28,32,40,48,56,64,72] }
  | .continuation =>
    { size := 296, align := 8
      fields := [0,8,16,24,32,40,48,56,64,88,168,172,176,184,192,200,208,216,240,248] }
  | .token => { size := 16, align := 8, fields := [0,8] }

def Record.widths : Record → List Nat
  | .pool | .receipt | .ancestor => [8,8,8]
  | .drop => [8,8,8,4,4]
  | .evidence => [8,8,8,8,8,8]
  | .context => [8,8,8,4,4,8,8,8,8,8,8]
  | .continuation => [8,8,8,8,8,8,8,8,Record.pool.layout.size,Record.context.layout.size,
      4,4,8,8,8,8,8,Record.receipt.layout.size,8,Record.evidence.layout.size]
  | .token => [8,8]

def consecutive : Nat → List Nat → List Nat
  | _, [] => []
  | off, n :: ns => off :: consecutive (off + n) ns

theorem record_partition (r : Record) :
    consecutive 0 r.widths = r.layout.fields ∧ r.widths.sum = r.layout.size := by
  cases r <;> decide

def loadField (m : Memory) (p : Ptr) (r : Record) (i : Nat) : Option Nat := do
  let off ← r.layout.fields[i]?
  let n ← r.widths[i]?
  m.read (p.advance off) n (min n r.layout.align)

def storeField (m : Memory) (p : Ptr) (r : Record) (i v : Nat) : Option Memory := do
  let off ← r.layout.fields[i]?
  let n ← r.widths[i]?
  m.write (p.advance off) n (min n r.layout.align) v

theorem load_cont_state (m : Memory) (p : Ptr) :
    loadField m p .continuation 10 = m.read (p.advance 168) 4 4 := rfl

theorem store_context_flags (m : Memory) (p : Ptr) (v : Nat) :
    storeField m p .context 3 v = m.write (p.advance 24) 4 4 v := rfl

structure Receipt where
  top : Nat
  owner : Nat
  token : Nat
  deriving DecidableEq, Repr

structure Lease where
  base : Nat
  capacity : Nat
  receipt : Option Receipt := none
  deriving DecidableEq, Repr

def Lease.high (l : Lease) := l.base + l.capacity

def Lease.receiptOK (l : Lease) : Bool :=
  match l.receipt with
  | none => true
  | some r => decide (r.top = l.high)

def switchBytes : Arch → Nat
  | .x86_64 => 64
  | .aarch64 => 176

def callBytes : Arch → Nat
  | .x86_64 => 8
  | .aarch64 => 0

def reserve : Nat := 320
def margin : Nat := 512
def down (v : Nat) := (v / 16) * 16

structure Stack where
  frame : Nat
  output : Nat
  sp : Nat
  deriving Repr, DecidableEq

def place (a : Arch) (l : Lease) (out : Nat) : Stack :=
  let k := down l.high - reserve
  let buf := down (k - out)
  ⟨k, buf, buf - switchBytes a⟩

/-- Guard in synth_flurry_cap_start. Zero is the failed acquisition sentinel.
The rejection path releases any non-null lease before returning sentinel 1. -/
def nativeOK (a : Arch) (l : Lease) (need out : Nat) : Bool :=
  l.receiptOK && decide (0 < l.base ∧ l.high < 2^64 ∧ need ≤ l.capacity ∧
    reserve + margin + switchBytes a + out ≤ l.capacity)

/-- Helper API validate_stack_capacity, applied after acquisition. -/
def helperOK (a : Arch) (l : Lease) (need out : Nat) (certified : Bool) : Bool :=
  let s := place a l out
  let guardBytes := if certified then 0 else margin
  l.receiptOK && decide (l.high < 2^64 ∧ reserve ≤ down l.high ∧ out ≤ s.frame ∧
    l.base + guardBytes + switchBytes a ≤ s.output ∧
    l.base + guardBytes + need + callBytes a ≤ s.output)

def Stack.Separated (s : Stack) (a : Arch) (l : Lease) (out : Nat) : Prop :=
  l.base ≤ s.sp ∧ s.sp + switchBytes a = s.output ∧ s.output + out ≤ s.frame ∧
    s.frame + Record.continuation.layout.size ≤ l.high ∧
    s.sp % 16 = 0 ∧ s.output % 16 = 0 ∧ s.frame % 16 = 0

/-- Two independent downward roundings may consume up to 30 bytes of
margin. Only the actual switch frame, output and header are established. -/
theorem native_separates {a : Arch} {l : Lease} {need out : Nat}
    (h : nativeOK a l need out = true) :
    (place a l out).Separated a l out ∧ l.base + 482 ≤ (place a l out).sp := by
  simp only [nativeOK, Bool.and_eq_true, decide_eq_true_iff] at h
  have hcap := h.2.2.2.2
  change 320 + 512 + switchBytes a + out ≤ l.capacity at hcap
  unfold Stack.Separated
  simp only [place, down, Lease.high, reserve, Record.layout]
  cases a <;> simp only [switchBytes] at * <;> omega

theorem helper_separates {a : Arch} {l : Lease} {need out : Nat} {c : Bool}
    (h : helperOK a l need out c = true) :
    (place a l out).Separated a l out ∧
    l.base + need + callBytes a ≤ (place a l out).output := by
  simp only [helperOK, Bool.and_eq_true, decide_eq_true_iff] at h
  obtain ⟨_, _, hframe, hout, hswitch, hrun⟩ := h
  simp only [Stack.Separated, place, down, reserve, Record.layout] at *
  cases a <;> simp only [switchBytes] at * <;> omega

theorem native_custom_top {a l need out} {r : Receipt}
    (h : nativeOK a l need out = true) (hr : l.receipt = some r) :
    r.top = l.high := by
  have ht := (Bool.and_eq_true_iff.mp h).1
  simpa [Lease.receiptOK, hr] using ht

/-- Portability boundary. A native capacity test alone gives no certificate
for the entire running closure. This is an input to the standalone guard,
not a claim that current lowering supplies this nonzero need. -/
example : nativeOK .x86_64 ⟨4096, 1024, none⟩ 1024 0 = true ∧
    helperOK .x86_64 ⟨4096, 1024, none⟩ 1024 0 false = false := by decide

example : nativeOK .aarch64 ⟨4096, 1009, none⟩ 0 1 = true ∧
    helperOK .aarch64 ⟨4096, 1009, none⟩ 0 1 false = false := by decide

end Flurry.Neo.Runtime
