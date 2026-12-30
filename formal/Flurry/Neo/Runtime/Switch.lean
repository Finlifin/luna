import Flurry.Neo.Runtime.Stack
import Flurry.Neo.ABI.Delivery

/-!
The register projection below follows the concrete push/pop and stp/ldp
sequences in osdc_switch.fl and osdc_switch_aarch64.fl. It covers preserved
registers, continuation start, guarded stack acquisition, and retirement.
The syscall boundary records requests and replies, without an OS model.
-/
namespace Flurry.Neo.Runtime

structure Seed where
  continuation : Nat
  entry : Nat
  trampoline : Nat
  fpcr : Nat
  fpsr : Nat
  deriving Repr, DecidableEq

/-- x86 control fields are represented by the packed first word. The low
64 bits of each ARM d register are the ABI-preserved portion. -/
inductive Saved where
  | amd64 (control r15 r14 r13 r12 rbx rbp rip : Nat)
  | arm64 (x19 x20 x21 x22 x23 x24 x25 x26 x27 x28 x29 x30
      d8 d9 d10 d11 d12 d13 d14 d15 fpcr fpsr : Nat)
  deriving Repr, DecidableEq

def Saved.arch : Saved → Arch
  | .amd64 .. => .x86_64
  | .arm64 .. => .aarch64

def Saved.words : Saved → List Nat
  | .amd64 c r15 r14 r13 r12 rbx rbp rip => [c,r15,r14,r13,r12,rbx,rbp,rip]
  | .arm64 a b c d e f g h i j k l m n o p q r s t u v =>
    [a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t,u,v]

def restore : Arch → List Nat → Option Saved
  | .x86_64, [c,r15,r14,r13,r12,rbx,rbp,rip] => some (.amd64 c r15 r14 r13 r12 rbx rbp rip)
  | .aarch64, [a,b,c,d,e,f,g,h,i,j,k,l,m,n,o,p,q,r,s,t,u,v] =>
    some (.arm64 a b c d e f g h i j k l m n o p q r s t u v)
  | _, _ => none

theorem saved_roundtrip (f : Saved) :
    restore f.arch f.words = some f ∧ f.words.length * 8 = switchBytes f.arch := by
  cases f <;> exact ⟨rfl, rfl⟩

def seed (a : Arch) (s : Seed) : Saved :=
  match a with
  | .x86_64 => .amd64 (0x037f * 2^32 + 0x1f80) 0 0 s.continuation s.entry 0 0 s.trampoline
  | .aarch64 => .arm64 s.continuation s.entry 0 0 0 0 0 0 0 0 0 s.trampoline
      0 0 0 0 0 0 0 0 s.fpcr s.fpsr

structure Jump where
  pc : Nat
  target : Nat
  arg : Nat
  deriving DecidableEq, Repr

def trampoline : Saved → Jump
  | .amd64 _ _ _ r13 r12 _ _ rip => ⟨rip, r12, r13⟩
  | .arm64 x19 x20 _ _ _ _ _ _ _ _ _ lr _ _ _ _ _ _ _ _ _ _ => ⟨lr, x20, x19⟩

theorem first_switch (a : Arch) (s : Seed) :
    (restore a (seed a s).words).map trampoline = some ⟨s.trampoline, s.entry, s.continuation⟩ := by
  cases a <;> rfl

theorem initial_sp (a : Arch) (s : Seed) {l : Lease} {need out : Nat}
    (ok : nativeOK a l need out = true) :
    (place a l out).sp + (seed a s).words.length * 8 = (place a l out).output := by
  rw [(saved_roundtrip (seed a s)).2]
  have same : (seed a s).arch = a := by cases a <;> rfl
  rw [same]
  exact (native_separates ok).1.2.1

structure Vtable where
  acquire : Nat
  release : Nat
  owner : Nat
  deriving DecidableEq, Repr

inductive StackOp where
  | map (total protection flags : Nat)
  | protect (base bytes protection : Nat)
  | unmap (base bytes : Nat)
  | acquire (fnPtr owner request : Nat)
  | release (fnPtr owner base bytes : Nat) (receipt : Receipt)
  deriving DecidableEq, Repr

/-- The driver's synthetic stack path uses 4096 even where the independent
flurry_rt helper queries the platform page size. -/
def page : Nat := 4096
def capacity (request : Nat) := ABI.roundUp (if request = 0 then 4194304 else request) page

structure Acquired where
  actions : List StackOp
  lease : Option Lease
  deriving DecidableEq, Repr

def systemAcquire (request mmapResult protectResult : Nat) : Acquired :=
  let size := capacity request
  let total := size + page * 2
  let lo := mmapResult + page
  let mapOp := StackOp.map total 0 34
  let protectOp := StackOp.protect lo size 3
  if request > 0x7fffffffffff0000 then ⟨[], none⟩
  else if mmapResult = 0 ∨ mmapResult > 0xfffffffffffff000 then ⟨[mapOp], none⟩
  else if protectResult ≠ 0 then ⟨[mapOp, protectOp, .unmap mmapResult total], none⟩
  else ⟨[mapOp, protectOp], some ⟨lo, size, none⟩⟩

def systemRelease (l : Lease) : StackOp :=
  .unmap (l.base - page) (l.capacity + page * 2)

theorem system_release_exact {req p rc : Nat} {l : Lease}
    (h : (systemAcquire req p rc).lease = some l) :
    systemRelease l = .unmap p (capacity req + page * 2) ∧
    req ≤ l.capacity ∧ l.capacity % page = 0 := by
  unfold systemAcquire at h
  dsimp only at h
  split at h
  · contradiction
  · split at h
    · contradiction
    · split at h
      · contradiction
      · cases h
        refine ⟨?_, ?_, ABI.roundUp_aligned _ _ (by decide)⟩
        · simp [systemRelease]
        · exact Nat.le_trans (by split <;> omega) (ABI.le_roundUp (if req = 0 then 4194304 else req) page)

theorem protect_failure_releases {req p rc : Nat}
    (small : req ≤ 0x7fffffffffff0000) (nonzero : p ≠ 0)
    (valid : p ≤ 0xfffffffffffff000) (fail : rc ≠ 0) :
    systemAcquire req p rc =
      ⟨[.map (capacity req + page * 2) 0 34, .protect (p + page) (capacity req) 3,
        .unmap p (capacity req + page * 2)], none⟩ := by
  simp [systemAcquire, Nat.not_lt.mpr small, Nat.not_lt.mpr valid, nonzero, fail]

/-- The custom acquire result and its three-word receipt are observed
together. The callee owns stack storage only on a non-null return. -/
def customAcquire (pool : Vtable) (request base cap : Nat) (r : Receipt) : Acquired :=
  ⟨[.acquire pool.acquire pool.owner request],
    if base = 0 then none else some ⟨base, cap, some r⟩⟩

def releaseOp (pool : Option Vtable) (l : Lease) : Option StackOp :=
  match pool, l.receipt with
  | none, none => some (systemRelease l)
  | some p, some r =>
    if p.acquire = 0 then none else some (.release p.release p.owner l.base l.capacity r)
  | _, _ => none

inductive Start where
  | unavailable (ops : List StackOp)
  | ready (ops : List StackOp) (l : Lease) (s : Stack)
  | invalidPool
  deriving Repr, DecidableEq

def start (a : Arch) (pool : Option Vtable) (need out : Nat) (acquired : Acquired) : Start :=
  match acquired.lease with
  | none => .unavailable acquired.actions
  | some l =>
    if nativeOK a l need out then .ready acquired.actions l (place a l out)
    else match releaseOp pool l with
      | some release => .unavailable (acquired.actions ++ [release])
      | none => .invalidPool

theorem bad_receipt_rolled_back (a : Arch) (pool : Vtable) (need out base cap : Nat) (r : Receipt)
    (valid : pool.acquire ≠ 0) (nonzero : base ≠ 0) (wrong : r.top ≠ base + cap) :
    start a (some pool) need out (customAcquire pool need base cap r) =
      .unavailable [.acquire pool.acquire pool.owner need,
        .release pool.release pool.owner base cap r] := by
  simp [start, customAcquire, nonzero, nativeOK, Lease.receiptOK, Lease.high, wrong, releaseOp, valid]

end Flurry.Neo.Runtime
