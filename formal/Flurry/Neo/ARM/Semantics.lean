import Flurry.Neo.Core
import Flurry.Neo.ARM.Branch

namespace Flurry.Neo.ARM

structure Flags where
  n : Bool := false
  z : Bool := false
  c : Bool := false
  v : Bool := false
  deriving DecidableEq, Repr

def Flags.holds (f : Flags) : Nat → Bool
  | 0 => f.z
  | 1 => !f.z
  | 2 => f.c
  | 3 => !f.c
  | 4 => f.n
  | 5 => !f.n
  | 6 => f.v
  | 7 => !f.v
  | 8 => f.c && !f.z
  | 9 => !f.c || f.z
  | 10 => f.n == f.v
  | 11 => f.n != f.v
  | 12 => !f.z && f.n == f.v
  | 13 => f.z || f.n != f.v
  | _ => true

theorem holds_invert (f : Flags) (cc : Nat) (h : cc < 14) :
    f.holds (invert cc) = !f.holds cc := by
  have all : ∀ i : Fin 14, ∀ n z c v : Bool,
      (Flags.mk n z c v).holds (invert i.val) = !(Flags.mk n z c v).holds i.val := by
    decide
  exact all ⟨cc, h⟩ f.n f.z f.c f.v

def modulus (w : Width) := 2 ^ w.bits
def u64 := 18446744073709551616

def signed (w : Width) (x : Nat) : Int :=
  signExtend (modulus w) (x % modulus w)

def sumBits (w : Width) (sub : Bool) (x y : Nat) : Nat :=
  let m := modulus w
  if sub then (x % m + m - y % m) % m else (x + y) % m

def sumFlags (w : Width) (sub : Bool) (x y : Nat) : Flags :=
  let m := modulus w
  let r := sumBits w sub x y
  let a := signed w x
  let b := signed w y
  let t := if sub then a - b else a + b
  let half : Int := Int.ofNat (m / 2)
  { n := decide (m / 2 ≤ r)
    z := r == 0
    c := if sub then decide (y % m ≤ x % m) else decide (x % m + y % m ≥ m)
    v := decide (t < -half ∨ t ≥ half) }

/-- Quotient rounds toward zero. AArch64 division by zero writes zero.
A language-level division trap therefore needs an independent guard. -/
def quotient (w : Width) (x y : Nat) : Nat :=
  let a := signed w x
  let b := signed w y
  let q : Int := Int.ofNat (a.natAbs / b.natAbs)
  signedField (modulus w) (if decide (a < 0) == decide (b < 0) then q else -q)

def regValue (op : RegOp) (w : Width) (x y : Nat) : Nat :=
  let m := modulus w
  let a := x % m
  let b := y % m
  let k := b % w.bits
  match op with
  | .add | .adds => sumBits w false x y
  | .sub | .subs => sumBits w true x y
  | .andReg | .ands => a &&& b
  | .orr => a ||| b
  | .eor => a ^^^ b
  | .bic => a &&& (m - 1 - b)
  | .orn => a ||| (m - 1 - b)
  | .udiv => a / b
  | .sdiv => quotient w a b
  | .lslv => (a * 2 ^ k) % m
  | .lsrv => a / 2 ^ k
  | .asrv => signedField m (signed w a / 2 ^ k)
  | .rorv => a / 2 ^ k + (a % 2 ^ k) * 2 ^ (w.bits - k)

def fieldValue (sg : Bool) (x r s : Nat) : Nat :=
  let count := if r ≤ s then s + 1 - r else s + 1
  let start := if r ≤ s then r else 0
  let dest := if r ≤ s then 0 else 64 - r
  let part := x / 2 ^ start % 2 ^ count
  let extended := if sg then signExtend (2 ^ count) part else Int.ofNat part
  signedField u64 (extended * 2 ^ dest)

def movWide (op : WideOp) (w : Width) (old part imm : Nat) : Nat :=
  let scale := 65536 ^ part
  let inserted := imm * scale
  match op with
  | .movz => inserted
  | .movn => modulus w - 1 - inserted
  | .movk => old % scale + inserted + old / (65536 * scale) * (65536 * scale)

structure Reservation where
  target : Ptr
  bytes : Nat
  old : Nat
  acq : Bool
  deriving DecidableEq

structure State where
  pc : Nat
  regs : Nat → Nat := fun _ => 0
  origin : Nat → Option Ptr := fun _ => none
  mem : Memory
  flags : Flags := {}
  reservation : Option Reservation := none
  done : Option Exit := none

def State.zr (s : State) (r : Nat) : Nat := if r = 31 then 0 else s.regs r

def State.put (s : State) (r value : Nat) (p : Option Ptr := none) : State :=
  { s with
    regs := fun k => if k = r then value % u64 else s.regs k
    origin := fun k => if k = r then p else s.origin k }

def State.write (s : State) (w : Width) (r value : Nat) (p : Option Ptr := none) : State :=
  if r = 31 then s else s.put r (value % modulus w) (if w = .w64 then p else none)

def State.next (s : State) : State := { s with pc := s.pc + 4 }

def State.branch (s : State) (delta : Int) : State :=
  { s with pc := signedField u64 ((s.pc : Int) + delta) }

def State.atOffset (s : State) (r : Nat) (delta : Int) : Option Ptr := do
  let p ← s.origin r
  guard (p.addr == s.regs r)
  let off := (p.offset : Int) + delta
  guard (off ≥ 0 ∧ (p.storage : Int) + off < (u64 : Int))
  return { p with offset := off.toNat }

def State.originOf (s : State) (r : Nat) : Option Ptr :=
  if r = 31 then none else s.atOffset r 0

def regStep (s : State) (op : RegOp) (w : Width) (d n m : Nat) : State :=
  let x := s.zr n
  let y := s.zr m
  let r := regValue op w x y
  let flags := match op with
    | .adds => sumFlags w false x y
    | .subs => sumFlags w true x y
    | .ands => { n := decide (modulus w / 2 ≤ r), z := r == 0 }
    | _ => s.flags
  let p := match op with
    | .orr => if n = 31 then s.originOf m else none
    | .add => if n = 31 then none else s.atOffset n (signed .w64 y)
    | .sub => if n = 31 then none else s.atOffset n (-(signed .w64 y))
    | _ => none
  { s.next.write w d r p with flags := flags }

def State.fault (s : State) (reason : Fault) : State :=
  { s with done := some (.trapped reason) }

/-- Checked execution records pointer origins in ghost state. Only a full
eight-byte copy with intact fragments recovers the stored origin. -/
def accessStep (s : State) (load ordered : Bool) (size rt rn : Nat)
    (off : Int) : Option (Trace × State) := do
  let width := 2 ^ size
  let alignment := if ordered then width else 1
  guard (rn ≠ 31 ∨ s.regs 31 % 16 = 0)
  let p ← s.atOffset rn off
  if load then
    let x ← s.mem.read p width alignment
    let origin := if width = 8 then s.mem.readPtr p alignment else none
    let tr : Trace := if ordered then [.atomic 0 p.addr 0 1 x x] else []
    return (tr, s.next.write .w64 rt x origin)
  else
    let x := s.zr rt % (256 ^ width)
    let mem ← match width, s.originOf rt with
      | 8, some q => s.mem.writePtr p alignment q
      | _, _ => s.mem.write p width alignment x
    let tr : Trace := if ordered then [.atomic 0 p.addr 1 2 0 x] else []
    return (tr, { s.next with mem := mem, reservation := none })

/-- External interference invalidates an outstanding reservation even if
the bytes are restored. Local execution has no source of spurious failure. -/
def interfere (s : State) (mem : Memory) : State :=
  { s with mem := mem, reservation := none }

def loadExclusive (s : State) (acq : Bool) (size rt rn : Nat) :
    Option (Trace × State) := do
  let w := 2 ^ size
  let p ← s.atOffset rn 0
  let x ← s.mem.read p w w
  let t := s.next.write .w64 rt x
  return ([.atomic 0 p.addr 0 (flag acq 1) x x],
    { t with reservation := some ⟨p,w,x,acq⟩ })

def storeExclusive (s : State) (rel : Bool) (size status rt rn : Nat) :
    Option (Trace × State) := do
  let w := 2 ^ size
  let p ← s.atOffset rn 0
  let t := { s.next with reservation := none }
  guard (status ≠ rn ∧ status ≠ rt)
  if let some r := s.reservation then
    if r.target = p ∧ r.bytes = w then
      let x := s.zr rt % (256 ^ w)
      let mem ← s.mem.write p w w x
      return ([.atomic 0 p.addr 1 (flag rel 2) r.old x],
        { t.write .w32 status 0 with mem := mem })
  return ([], t.write .w32 status 1)

/-- The local LSE operation reads both sources before writing its result.
Its observable order is the instruction's acquire/release pair. -/
def lseStep (s : State) (swap cas acq rel : Bool) (size rs rt rn : Nat) :
    Option (Trace × State) := do
  let w := 2 ^ size
  let p ← s.atOffset rn 0
  let old ← s.mem.read p w w
  let limit := 256 ^ w
  let input := s.zr rs % limit
  let dst := if cas then rs else rt
  let op := if cas then 3 else if swap then 2 else 5
  let order := flag acq 1 + flag rel 2
  let t := { s.next.write .w64 dst old with reservation := none }
  if cas && old != input then
    return ([.atomic 0 p.addr 0 (flag acq 1) old old], t)
  let newValue := if cas then s.zr rt % limit
                  else if swap then input else (old + input) % limit
  let mem ← s.mem.write p w w newValue
  return ([.atomic 0 p.addr op order old newValue], { t with mem := mem })

def retAddr : Nat := u64 - 4

def State.result (s : State) : Value :=
  match s.originOf 0 with
  | some p => .ptr p
  | none => .bits 64 (s.zr 0)

def execute (s : State) : Inst → Trace × State
  | .reg op w d n m => ([], regStep s op w d n m)
  | .immediate sub flags w d n imm sh =>
    let x := s.regs n
    let y := imm * (if sh then 4096 else 1)
    let r := sumBits w sub x y
    let p := if w = .w64 then s.atOffset n (if sub then -(y : Int) else (y : Int)) else none
    if flags then ([], { s.next.write w d r p with flags := sumFlags w sub x y })
    else ([], s.next.put d r p)
  | .wide op w d part imm => ([], s.next.write w d (movWide op w (s.zr d) part imm))
  | .mulAcc sub d n m a =>
    ([], s.next.write .w64 d (sumBits .w64 sub (s.zr a) (s.zr n * s.zr m)))
  | .highMul sg d n m =>
    let x := s.zr n
    let y := s.zr m
    let v := if sg then signedField (u64 * u64) (signed .w64 x * signed .w64 y) else x * y
    ([], s.next.write .w64 d (v / u64))
  | .mulLong sg d n m =>
    let x := s.zr n
    let y := s.zr m
    let r := if sg then signedField u64 (signed .w32 x * signed .w32 y)
             else (x % 2^32) * (y % 2^32)
    ([], s.next.write .w64 d r)
  | .cmpExt sg size n m =>
    -- The first register denotes SP for encoding 31, the second denotes ZR.
    let y := fieldValue sg (s.zr m) 0 (8 * 2^size - 1)
    ([], { s.next with flags := sumFlags .w64 true (s.regs n) y })
  | .cmpAsr n m shift =>
    let y := signedField u64 (signed .w64 (s.zr m) / 2^shift)
    ([], { s.next with flags := sumFlags .w64 true (s.zr n) y })
  | .select op d n m cc =>
    let yes := s.flags.holds cc
    let y := s.zr m
    let neg := match op with
      | .csel => y
      | .csinc => y + 1
      | .csinv => u64 - 1 - y
      | .csneg => u64 - y
    let p := if yes then s.originOf n else if op = .csel then s.originOf m else none
    ([], s.next.write .w64 d (if yes then s.zr n else neg) p)
  | .bitfield sg d n r k => ([], s.next.write .w64 d (fieldValue sg (s.zr n) r k))
  | .access load size rt rn off _ =>
    (accessStep s load false size rt rn off).getD ([], s.fault .invalidMemory)
  | .acquireExclusive acq size rt rn =>
    (loadExclusive s acq size rt rn).getD ([], s.fault .invalidMemory)
  | .storeExclusive rel size status rt rn =>
    (storeExclusive s rel size status rt rn).getD ([], s.fault .invalidMemory)
  | .lse swap acq rel size rs rt rn =>
    (lseStep s swap false acq rel size rs rt rn).getD ([], s.fault .invalidMemory)
  | .cas acq rel size rs rt rn =>
    (lseStep s false true acq rel size rs rt rn).getD ([], s.fault .invalidMemory)
  | .narrow d n bits => ([], s.next.write .w32 d (s.zr n % 2 ^ bits))
  | .ordered load size rt rn =>
    (accessStep s load true size rt rn 0).getD ([], s.fault .invalidMemory)
  | .b link delta =>
    let t := s.branch delta
    ([], if link then t.put 30 (s.pc + 4) else t)
  | .bcond cc delta => ([], if s.flags.holds cc then s.branch delta else s.next)
  | .cb nz w rt delta =>
    ([], if decide (s.zr rt % modulus w ≠ 0) == nz then s.branch delta else s.next)
  | .tb nz bit rt delta =>
    ([], if (s.zr rt).testBit bit == nz then s.branch delta else s.next)
  | .adr page rd imm =>
    let base := if page then s.pc / 4096 * 4096 else s.pc
    let add := if page then imm * 4096 else imm
    ([], s.next.write .w64 rd (signedField u64 ((base : Int) + add)))
  | .jump op rn =>
    let t := { s with pc := s.zr rn }
    match op with
    | .ret => ([], if s.zr rn = retAddr then { s with done := some (.returned s.result) } else t)
    | .br => ([], t)
    | .blr => ([], t.put 30 (s.pc + 4))
  | .brk _ => ([], s.fault .abort)
  | .dmb domain => ([.system 0xd50330bf [.bits 4 domain]], s.next)
  | .yieldHint | .nop => ([], s.next)

def step (code : List Nat) (s : State) : Option (Trace × State) :=
  match s.done with
  | some _ => none
  | none => some (match fetch code s.pc with
    | none => ([], s.fault .invalidIR)
    | some i => execute s i)

theorem step_assembled {code : List Nat} {is : List Inst} {s : State} {k : Nat} {i : Inst}
    (h : assemble is = some code) (live : s.done = none)
    (pc : s.pc = 4 * k) (atK : is[k]? = some i) :
    step code s = some (execute s i) := by
  simp [step, live, pc, fetch_index h, atK]

/-- Entry for a leaf with at most eight scalar integer/pointer arguments.
The ABI module must have handled any hidden environment and stack arguments
before this wrapper is applicable. -/
def argsAt : List Value → Nat → State → Option State
  | [], _, s => some s
  | a :: xs, k, s => do
    guard (k < 8)
    let t ← match a with
      | .bits w x => if w > 0 ∧ w ≤ 64 ∧ x < 2 ^ w then some (s.put k x) else none
      | .ptr p => some (s.put k p.addr (some p))
      | _ => none
    argsAt xs (k + 1) t

def start (entry : Nat) (input : Input) : Option State := do
  guard input.env.isEmpty
  argsAt input.args 0 (({ pc := entry, mem := input.mem } : State).put 30 retAddr)

def machine (code : List Nat) (entry : Nat) : Machine State where
  initial input s := start entry input = some s
  step s tr t := step code s = some (tr, t)
  final s e m := s.done = some e ∧ s.mem = m

end Flurry.Neo.ARM
