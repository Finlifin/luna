import Flurry.Neo.ABI.Registers

/-!
The Flow classifier and AArch64 static target classifier share most of
their decisions. `Layer` retains their differences for anonymous arguments
on Darwin and stack width reporting. All sizes are mathematical naturals,
with an explicit u32 check at the boundary of a complete call plan.
-/
namespace Flurry.Neo.ABI

inductive FPKind where
  | f16 | bf16 | f32 | f64 | vec64 | vec128
  deriving DecidableEq, Repr

def FPKind.bytes : FPKind → Nat
  | .f16 | .bf16 => 2
  | .f32 => 4
  | .f64 | .vec64 => 8
  | .vec128 => 16

inductive Scalar where
  | u8 | i8 | u16 | i16 | u32 | i32 | u64 | i64 | u128 | i128 | ptr
  | fp (elem : FPKind)
  deriving DecidableEq, Repr

def Scalar.bytes : Scalar → Nat
  | .u8 | .i8 => 1
  | .u16 | .i16 => 2
  | .u32 | .i32 => 4
  | .u64 | .i64 | .ptr => 8
  | .u128 | .i128 => 16
  | .fp k => k.bytes

def Scalar.floating : Scalar → Bool
  | .fp _ => true
  | _ => false

structure Leaf where
  offset : Nat
  kind : Scalar
  deriving DecidableEq, Repr

structure Desc where
  size : Nat
  align : Nat
  scalar : Option Scalar
  leaves : List Leaf
  deriving DecidableEq, Repr

def Desc.ofScalar (s : Scalar) : Desc := ⟨s.bytes, s.bytes, some s, []⟩
def Desc.aggregate (n a : Nat) (leaves : List Leaf := []) : Desc := ⟨n, a, none, leaves⟩

def Desc.valid (d : Desc) : Bool :=
  decide (d.size < 2^32) && validAlignment d.align &&
  (d.leaves.all fun l => decide (l.offset + l.kind.bytes ≤ d.size ∧
    l.offset + l.kind.bytes + 7 < 2^32)) &&
  match d.scalar with
  | none => true
  | some s => decide (d = Desc.ofScalar s)

structure Homogeneous where
  elem : FPKind
  count : Nat
  deriving DecidableEq, Repr

def contiguous (k : FPKind) (offset : Nat) : List Leaf → Bool
  | [] => true
  | l :: ls => decide (l.kind = .fp k ∧ l.offset = offset) &&
      contiguous k (offset + k.bytes) ls

def classifyHfa (d : Desc) : Option Homogeneous :=
  match d.leaves with
  | ⟨_, .fp k⟩ :: _ =>
    if 0 < d.size ∧ d.leaves.length ≤ 4 ∧ k.bytes * d.leaves.length = d.size ∧
        contiguous k 0 d.leaves then some ⟨k, d.leaves.length⟩ else none
  | _ => none

theorem classifyHfa_coverage {d : Desc} {h : Homogeneous}
    (ok : classifyHfa d = some h) :
    0 < d.size ∧ h.count ≤ 4 ∧ h.elem.bytes * h.count = d.size ∧
    contiguous h.elem 0 d.leaves := by
  unfold classifyHfa at ok
  split at ok
  · split at ok
    · rename_i he
      cases ok
      exact he
    · contradiction
  all_goals contradiction

def Leaf.hits (l : Leaf) (chunk : Nat) : Bool :=
  decide (l.offset / 8 ≤ chunk ∧ chunk < (l.offset + l.kind.bytes + 7) / 8)

/-- INTEGER dominates SSE, including a partially covered chunk. No leaves
gives the source classifier's all-INTEGER fallback. -/
def fpChunk (ls : List Leaf) (chunk : Nat) : Bool :=
  (ls.any fun l => l.hits chunk && l.kind.floating) &&
  !(ls.any fun l => l.hits chunk && !l.kind.floating)

theorem integer_dominates (ls : List Leaf) (chunk : Nat) (l : Leaf)
    (hm : l ∈ ls) (hh : l.hits chunk = true) (hk : l.kind.floating = false) :
    fpChunk ls chunk = false := by
  have he : (ls.any fun x => x.hits chunk && !x.kind.floating) = true :=
    List.any_eq_true.mpr ⟨l, hm, by simp [hh, hk]⟩
  simp [fpChunk, he]

inductive ResultMode where
  | ignore
  | gp (count : Nat)
  | fp (elem : FPKind) (count : Nat)
  | mixed (lowFP : Bool)
  | sret (reg size align : Nat) (shiftsGP echo : Bool)
  deriving DecidableEq, Repr

def Desc.words (d : Desc) : Nat := if d.size ≤ 8 then 1 else 2

def sysvAggregate (d : Desc) : ResultMode :=
  if d.size > 16 ∨ d.leaves.any (fun l => decide (l.offset % l.kind.bytes ≠ 0)) then
    .sret 7 d.size d.align true true
  else
    let low := fpChunk d.leaves 0
    let high := decide (d.size > 8) && fpChunk d.leaves 1
    if low && (decide (d.size ≤ 8) || high) then
      .fp (if d.size = 4 then .f32 else .f64) d.words
    else if !low && !high then .gp d.words
    else .mixed low

def classifyReturn (p : Platform) (d : Desc) : ResultMode :=
  if d.size = 0 then .ignore else
  match d.scalar with
  | some (.fp k) => .fp k 1
  | some _ => .gp d.words
  | none =>
    if p = .sysv64 then sysvAggregate d else
    match classifyHfa d with
    | some h => .fp h.elem h.count
    | none =>
      if d.size ≤ 16 then .gp d.words else .sret 8 d.size d.align false false

theorem scalar_fp_separate (p : Platform) (k : FPKind) :
    classifyReturn p (.ofScalar (.fp k)) = .fp k 1 := by
  cases k <;> rfl

structure Cursor where
  gp : Nat := 0
  fp : Nat := 0
  stack : Nat := 0
  deriving DecidableEq, Repr

def ResultMode.beginArgs : ResultMode → Cursor
  | .sret _ _ _ true _ => {gp := 1}
  | _ => {}

def Cursor.finalStack (c : Cursor) : Nat := roundUp c.stack 16

structure StackSlot where
  offset : Nat
  size : Nat
  align : Nat
  deriving DecidableEq, Repr

def stackSlot (base size align : Nat) (pack : Bool) : StackSlot :=
  let a := if pack then max align 1 else max align 8
  let n := if pack then max size 1 else roundUp (max size 1) 8
  ⟨roundUp base a, n, a⟩

theorem stackSlot_valid (base size align : Nat) (pack : Bool) :
    let s := stackSlot base size align pack
    base ≤ s.offset ∧ size ≤ s.size ∧ s.offset % s.align = 0 := by
  cases pack
  · exact ⟨le_roundUp _ _, Nat.le_trans (Nat.le_max_left _ _) (le_roundUp _ _),
      roundUp_aligned _ _ (by change 0 < max align 8; omega)⟩
  · exact ⟨le_roundUp _ _, Nat.le_max_left _ _,
      roundUp_aligned _ _ (by change 0 < max align 1; omega)⟩

inductive Layer where
  | flow | target
  deriving DecidableEq, Repr

inductive ParamMode where
  | ignore
  | gp (first count : Nat)
  | fp (elem : FPKind) (first count : Nat)
  | mixed (lowFP : Bool) (gpIndex fpIndex : Nat)
  | callerCopy (gpIndex : Option Nat) (stackOffset size align : Nat)
  | byval (offset size align : Nat)
  | stack (offset size align : Nat)
  deriving DecidableEq, Repr

structure Assignment where
  mode : ParamMode
  next : Cursor
  deriving DecidableEq, Repr

/-- The reported width may differ from space reserved during stack layout. -/
def spill (c : Cursor) (size align : Nat) (pack : Bool)
    (kind : Nat → ParamMode) : Assignment :=
  let s := stackSlot c.stack size align pack
  ⟨kind s.offset, {c with stack := s.offset + s.size}⟩

def ordinarySpill (c : Cursor) (d : Desc) (pack : Bool) (layer : Layer) : Assignment :=
  let rounded := layer = Layer.target ∧ pack = false
  spill c d.size d.align pack (fun off =>
    .stack off (if rounded then roundUp d.size 8 else d.size)
      (if rounded then max d.align 8 else d.align))

def byval (c : Cursor) (d : Desc) : Assignment :=
  spill c d.size (max d.align 8) false (fun off => .byval off d.size (max d.align 8))

def copyOnStack (c : Cursor) (d : Desc) : Assignment :=
  spill c 8 8 false (fun off => .callerCopy none off d.size d.align)

def indirect (c : Cursor) (d : Desc) (capacity : Nat) : Assignment :=
  if c.gp < capacity then
    ⟨.callerCopy (some c.gp) 0 d.size d.align, {c with gp := c.gp + 1}⟩
  else copyOnStack c d

def placeGP (p : Platform) (layer : Layer) (c : Cursor) (d : Desc)
    (isScalar : Bool) : Assignment :=
  let need := d.words
  let first := if p = .aapcs64 ∧ (isScalar = false ∨ need = 2) ∧
      d.align ≥ 16 ∧ c.gp % 2 ≠ 0 then c.gp + 1 else c.gp
  let limit := p.regs.gpArgs.length
  if first + need ≤ limit then
    ⟨.gp first need, {c with gp := first + need}⟩
  else
    let after := if p = .sysv64 then c else {c with gp := limit}
    ordinarySpill after d (isScalar && p.regs.packedSubword) layer

def placeFP (p : Platform) (layer : Layer) (c : Cursor) (d : Desc)
    (k : FPKind) (count : Nat) (isScalar : Bool) : Assignment :=
  let limit := p.regs.fpArgs
  if c.fp + count ≤ limit then
    ⟨.fp k c.fp count, {c with fp := c.fp + count}⟩
  else
    let after := if isScalar then c else {c with fp := limit}
    ordinarySpill after d (isScalar && p.regs.packedSubword) layer

/-- The two bank reservations succeed or roll back together. -/
def sysvReserve (c : Cursor) (d : Desc) (gp fp : Nat) (mode : ParamMode) : Assignment :=
  if c.gp + gp ≤ 6 ∧ c.fp + fp ≤ 8 then
    ⟨mode, {c with gp := c.gp + gp, fp := c.fp + fp}⟩
  else byval c d

def sysvParam (c : Cursor) (d : Desc) : Assignment :=
  match sysvAggregate d with
  | .gp n => sysvReserve c d n 0 (.gp c.gp n)
  | .fp k n => sysvReserve c d 0 n (.fp k c.fp n)
  | .mixed low => sysvReserve c d 1 1 (.mixed low c.gp c.fp)
  | _ => byval c d

/-- The Flow and target views of an anonymous argument have distinct
semantics for Darwin aggregates exceeding sixteen bytes. -/
def darwinAnon (layer : Layer) (c : Cursor) (d : Desc) : Assignment :=
  if layer = .target ∧ d.scalar = none ∧ d.size > 16 ∧ classifyHfa d = none then
    copyOnStack c d
  else
    let sz := if layer = .target then max d.size 8 else d.size
    spill c sz (max d.align 8) false (fun off => .stack off sz (max d.align 8))

structure Param where
  desc : Desc
  unnamed : Bool := false
  deriving DecidableEq, Repr

def classifyParam (p : Platform) (layer : Layer) (c : Cursor) (arg : Param) : Assignment :=
  let d := arg.desc
  if d.size = 0 then ⟨.ignore, c⟩
  else if arg.unnamed && p.regs.unnamedOnStack then darwinAnon layer c d
  else
    match d.scalar with
    | some (.fp k) => placeFP p layer c d k 1 true
    | some _ => placeGP p layer c d true
    | none =>
      if p = .sysv64 then sysvParam c d else
      match classifyHfa d with
      | some h => placeFP p layer c d h.elem h.count false
      | none =>
        if d.size ≤ 16 then placeGP p layer c d false
        else indirect c d p.regs.gpArgs.length

theorem mixed_rollback (c : Cursor) (d : Desc) (low : Bool)
    (full : 6 ≤ c.gp ∨ 8 ≤ c.fp) :
    sysvReserve c d 1 1 (.mixed low c.gp c.fp) = byval c d := by
  unfold sysvReserve
  rw [ite_eq_right (by omega)]

theorem fp_saturates (p : Platform) (layer : Layer) (c : Cursor)
    (d : Desc) (h : Homogeneous) (full : p.regs.fpArgs < c.fp + h.count) :
    (placeFP p layer c d h.elem h.count false).next.fp = p.regs.fpArgs := by
  unfold placeFP
  dsimp only
  rw [ite_eq_right (by omega)] <;> rfl

theorem anonymous_preserves_banks (layer : Layer) (c : Cursor) (d : Desc) :
    (darwinAnon layer c d).next.gp = c.gp ∧ (darwinAnon layer c d).next.fp = c.fp := by
  unfold darwinAnon
  split <;> exact ⟨rfl, rfl⟩

def classifyParams (p : Platform) (layer : Layer) (c : Cursor) :
    List Param → List ParamMode × Cursor
  | [] => ([], c)
  | arg :: rest =>
    let a := classifyParam p layer c arg
    let tail := classifyParams p layer a.next rest
    (a.mode :: tail.1, tail.2)

theorem classifyParams_arity (p : Platform) (layer : Layer) (c : Cursor) (args : List Param) :
    (classifyParams p layer c args).1.length = args.length := by
  induction args generalizing c with
  | nil => rfl
  | cons x xs ih => simp [classifyParams, ih]

structure Plan where
  result : ResultMode
  args : List ParamMode
  stackBytes : Nat
  deriving Repr, DecidableEq

def classify (p : Platform) (layer : Layer) (result : Desc) (args : List Param) : Option Plan :=
  let r := classifyReturn p result
  let asg := classifyParams p layer r.beginArgs args
  if result.valid ∧ args.all (fun a => a.desc.valid) ∧ asg.2.finalStack < 2^32 then
    some ⟨r, asg.1, asg.2.finalStack⟩
  else none

theorem classify_spec {p : Platform} {layer : Layer} {result : Desc}
    {args : List Param} {plan : Plan} (h : classify p layer result args = some plan) :
    plan.args.length = args.length ∧ plan.stackBytes % 16 = 0 ∧ plan.stackBytes < 2^32 := by
  unfold classify at h
  dsimp only at h
  split at h
  · rename_i hv
    cases h
    exact ⟨classifyParams_arity _ _ _ _, roundUp_aligned _ _ (by decide), hv.2.2⟩
  · contradiction

def darwinWitness : Param := ⟨.aggregate 24 8, true⟩

theorem darwin_layer_difference :
    (classifyParam .darwin .flow {} darwinWitness).mode = .stack 0 24 8 ∧
    (classifyParam .darwin .target {} darwinWitness).mode = .callerCopy none 0 24 8 := by
  decide

end Flurry.Neo.ABI
