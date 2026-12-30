import Flurry.Neo.X86.Register

/-! Local branches, table displacements and sparse layout edits from
target_x86_64/src/{fixup,relax}.fl. A table base need not equal the end
of its patch field. External relocations survive local resolution. -/
namespace Flurry.Neo.X86

inductive Branch where
  | jump | call | conditional (cc : CC)
  deriving DecidableEq, Repr

def Branch.opcode : Branch → Rel → Option Bytes
  | .jump, .rel8 => some [0xeb]
  | .jump, .rel32 => some [0xe9]
  | .call, .rel8 => none
  | .call, .rel32 => some [0xe8]
  | .conditional cc, .rel8 => some [oct (0x70 + cc.val)]
  | .conditional cc, .rel32 => some [0x0f, oct (0x80 + cc.val)]

def Branch.decode : Bytes → Option (Branch × Rel × Bytes)
  | [] => none
  | op :: rest =>
    if op.val = 0xeb then some (.jump, .rel8, rest)
    else if op.val = 0xe9 then some (.jump, .rel32, rest)
    else if op.val = 0xe8 then some (.call, .rel32, rest)
    else if 0x70 ≤ op.val ∧ op.val < 0x80 then
      some (.conditional (regOf (op.val - 0x70)), .rel8, rest)
    else if op.val = 0x0f then
      match rest with
      | b :: tail => if 0x80 ≤ b.val ∧ b.val < 0x90 then
          some (.conditional (regOf (b.val - 0x80)), .rel32, tail)
        else none
      | [] => none
    else none

theorem Branch.decode_opcode {b : Branch} {k : Rel} {bs : Bytes}
    (h : b.opcode k = some bs) (tail : Bytes) :
    decode (bs ++ tail) = some (b, k, tail) := by
  cases b with
  | jump => cases k <;> cases h <;> rfl
  | call => cases k <;> cases h <;> rfl
  | conditional cc =>
    have a : 0x70 + cc.val < 0x80 := by omega
    have d : 0x80 + cc.val < 0x90 := by omega
    have r : regOf cc.val = cc := Fin.ext (Nat.mod_eq_of_lt cc.isLt)
    have q₁ : (oct (0x70 + cc.val)).val = 0x70 + cc.val :=
      Nat.mod_eq_of_lt (by omega)
    have q₂ : (oct (0x80 + cc.val)).val = 0x80 + cc.val :=
      Nat.mod_eq_of_lt (by omega)
    cases k <;> cases h
    · simp [decode, q₁, a, r, show 0x70 + cc.val ≠ 0xeb by omega,
        show 0x70 + cc.val ≠ 0xe9 by omega, show 0x70 + cc.val ≠ 0xe8 by omega]
    · simp [decode, q₂, d, r, show (15 : Octet).val = 15 by rfl]

def readTarget (k : Rel) (next : Nat) (bs : Bytes) : Option (Nat × Bytes) := do
  let (delta, tail) ← k.read bs
  let addr := (next : Int) + delta
  if addr < 0 then none else some (addr.toNat, tail)

theorem readTarget_encode {k : Rel} {target next : Nat}
    (h : k.fits ((target : Int) - next) = true) (tail : Bytes) :
    readTarget k next (k.encode ((target : Int) - next) ++ tail) = some (target, tail) := by
  unfold readTarget
  rw [Rel.read_encode h]
  have h' : (next : Int) + ((target : Int) - next) = target := by omega
  simp [h']

structure Fixup where
  label : Nat
  patchOff : Nat
  nextIP : Nat
  kind : Rel
  branch : Option Branch := none
  deriving DecidableEq, Repr

inductive Relocation where
  | none | abs64 | pc32 | got32 | plt32 | gotpcrel | abs32 | abs32s
  | tpoff32 | gotpcrelx | rexGotpcrelx
  deriving DecidableEq, Repr

def Relocation.code : Relocation → Nat
  | .none => 0
  | .abs64 => 1
  | .pc32 => 2
  | .got32 => 3
  | .plt32 => 4
  | .gotpcrel => 9
  | .abs32 => 10
  | .abs32s => 11
  | .tpoff32 => 23
  | .gotpcrelx => 41
  | .rexGotpcrelx => 42

structure Reloc where
  offset : Nat
  symbol : Option Nat
  addend : Int
  kind : Relocation
  deriving DecidableEq, Repr

inductive LinkError where
  | invalidLabel | unboundLabel | outOfBounds | outOfRange | overflow
  deriving DecidableEq, Repr

structure Buffer where
  bytes : Bytes
  labels : List (Option Nat)
  sites : List Fixup
  relocs : List Reloc
  deriving DecidableEq, Repr

def patch (fx : Fixup) (target : Nat) (bs : Bytes) : Except LinkError Bytes :=
  let delta := (target : Int) - fx.nextIP
  let last := fx.patchOff + fx.kind.bytes
  if bs.length < last then .error .outOfBounds
  else if fx.kind.fits delta then
    .ok (bs.take fx.patchOff ++ fx.kind.encode delta ++ bs.drop last)
  else .error .outOfRange

theorem patch_length {fx : Fixup} {target : Nat} {bs out : Bytes}
    (h : patch fx target bs = .ok out) : out.length = bs.length := by
  unfold patch at h
  dsimp only at h
  split at h
  · contradiction
  · split at h
    · cases h
      simp only [List.length_append, List.length_take, Rel.encode_length, List.length_drop]
      omega
    · contradiction

/-- Patching leaves both neighbours intact. Only the old field needs
the prescribed width. Its previous contents may be arbitrary. -/
theorem patch_frame (before field after : Bytes) (k : Rel) (base target label : Nat)
    (len : field.length = k.bytes) (fits : k.fits ((target : Int) - base) = true)
    (branch : Option Branch) :
    patch ⟨label, before.length, base, k, branch⟩ target (before ++ field ++ after) =
      .ok (before ++ k.encode ((target : Int) - base) ++ after) := by
  have bound : ¬ (before ++ field ++ after).length < before.length + k.bytes := by
    simp [len]
  have left : (before ++ field ++ after).take before.length = before := by
    rw [List.append_assoc, List.take_left]
  have right : (before ++ field ++ after).drop (before.length + k.bytes) = after := by
    rw [← len, ← List.length_append, List.drop_left]
  simp only [patch, bound, ite_false, fits, ite_true, left, right]

theorem patch_target (before field after : Bytes) (k : Rel) (base target label : Nat)
    (len : field.length = k.bytes) (fits : k.fits ((target : Int) - base) = true)
    (branch : Option Branch) :
    (patch ⟨label, before.length, base, k, branch⟩ target (before ++ field ++ after)).toOption.bind
      (fun out => readTarget k base (out.drop before.length)) = some (target, after) := by
  rw [patch_frame before field after k base target label len fits]
  change readTarget k base ((before ++ k.encode ((target : Int) - base) ++ after).drop before.length) = _
  rw [List.append_assoc,
    List.drop_left]
  exact readTarget_encode fits after

def resolve (labels : List (Option Nat)) : List Fixup → Bytes → Except LinkError Bytes
  | [], bs => .ok bs
  | fx :: rest, bs =>
    match labels[fx.label]? with
    | none => .error .invalidLabel
    | some none => .error .unboundLabel
    | some (some target) =>
      match patch fx target bs with
      | .error e => .error e
      | .ok more => resolve labels rest more

theorem resolve_length {labels : List (Option Nat)} {sites : List Fixup} {bs out : Bytes}
    (h : resolve labels sites bs = .ok out) : out.length = bs.length := by
  induction sites generalizing bs with
  | nil => simp [resolve] at h; subst out; rfl
  | cons fx rest ih =>
    rw [resolve] at h
    cases e : labels[fx.label]? with
    | none => simp [e] at h
    | some label =>
      cases label with
      | none => simp [e] at h
      | some target =>
        cases q : patch fx target bs with
        | error err => simp [e, q] at h
        | ok mid =>
          simp only [e, q] at h
          exact (ih h).trans (patch_length q)

def Buffer.finish (buf : Buffer) : Except LinkError (Bytes × List Reloc) := do
  if buf.labels.any Option.isNone then throw .unboundLabel
  if buf.labels.any (fun l => l.getD 0 > 0x7fffffff) then throw .overflow
  let image ← resolve buf.labels buf.sites buf.bytes
  return (image, buf.relocs)

/-- The beforePad parameter distinguishes an instruction ending at a
zero-length alignment site from a label bound immediately after it. -/
structure Edit where
  start : Nat
  stop : Nat
  saved : Nat := 0
  fixup : Nat := 0
  align : Nat := 0
  branch : Option Branch := none
  deriving Repr

def mapped (edits : List Edit) (off : Nat) (beforePad : Bool) : Nat :=
  let done := edits.takeWhile (fun e =>
    decide (e.stop ≤ off) && !(beforePad && e.stop == off && e.start == off))
  off - ((done.getLast?).map Edit.saved).getD 0

def planSaved : List Edit → Nat → List Edit
  | [], _ => []
  | e :: es, saved =>
    let pos := e.start - saved
    let next := if e.align ≠ 0 then
        e.stop - (pos + (e.align - pos % e.align) % e.align)
      else if e.branch.isSome then saved + (e.stop - e.start - 2)
      else saved
    { e with saved := next } :: planSaved es next

def widen (buf : Buffer) (edits : List Edit) (e : Edit) : Option Edit := do
  if e.branch.isNone then return e
  let fx ← buf.sites[e.fixup]?
  let target ← (← buf.labels[fx.label]?)
  let d := (mapped edits target false : Int) - (e.stop - e.saved : Nat)
  if Rel.rel8.fits d then return e
  return { e with branch := none }

def plan (buf : Buffer) : Nat → List Edit → Option (List Edit)
  | 0, _ => none
  | n + 1, es => do
    let updated := planSaved es 0
    let count := fun (xs : List Edit) => (xs.filter (fun e => e.branch.isSome)).length
    if count updated = 0 then none
    else
      let checked ← updated.mapM (widen buf updated)
      if count checked = count updated then return updated
      else plan buf n checked

/-- Reconstruct alignment gaps from the *new* current offset. -/
def reflow (bs : Bytes) (padding : Nat → Bytes) : List Edit → Nat → Bytes → Option Bytes
  | [], cursor, out => some (out ++ bs.drop cursor)
  | e :: es, cursor, out => do
    if e.align = 0 ∧ e.branch.isNone then return ← reflow bs padding es cursor out
    guard (cursor ≤ e.start ∧ e.start ≤ e.stop ∧ e.stop ≤ bs.length)
    let prior := out ++ (bs.drop cursor).take (e.start - cursor)
    let span ← if e.align ≠ 0 then do
        let n := (e.align - prior.length % e.align) % e.align
        let ns := padding n
        guard (ns.length = n)
        pure ns
      else do
        let br ← e.branch
        let opc ← br.opcode .rel8
        pure (opc ++ [0])
    reflow bs padding es e.stop (prior ++ span)

/-- Neo abandons the optimization if eight rounds cannot establish a
layout. Rechecking the resulting sites in finish is still required. -/
def Buffer.relax (buf : Buffer) (edits : List Edit)
    (padding : Nat → Bytes := fun n => List.replicate n 0x90) : Option Buffer := do
  let some es := plan buf 8 edits | return buf
  let image ← reflow buf.bytes padding es 0 []
  let labels := buf.labels.map (fun l => l.map fun n => mapped es n false)
  let sites := buf.sites.zipIdx.map fun pair =>
    let (fx, i) := pair
    let short := es.any (fun e => e.branch.isSome && e.fixup == i)
    let k := if short then Rel.rel8 else fx.kind
    let next := mapped es fx.nextIP true
    { fx with kind := k, nextIP := next, patchOff := next - k.bytes,
              branch := if short then none else fx.branch }
  let relocs := buf.relocs.map fun r => { r with offset := mapped es r.offset false }
  return ⟨image, labels, sites, relocs⟩

end Flurry.Neo.X86
