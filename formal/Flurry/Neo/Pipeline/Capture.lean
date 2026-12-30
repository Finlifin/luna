import Flurry.Neo.Flow.Columns
import Flurry.Neo.Pipeline.Identity
import Flurry.Neo.Pipeline.Preservation

/-!
The input consists of committed columns. Pools, source locations, cold
tables, external services and the entry identity come from the request.
A snapshot is evidence about that request only when it reconstructs every
body, each pass result and the exact text fetched at the entry point.
-/
namespace Flurry.Neo.Pipeline.Capture

def agrees {α β : Type} (check : α → β → Bool) : List α → List β → Bool
  | [], [] => true
  | a :: xs, b :: ys => check a b && agrees check xs ys
  | _, _ => false

theorem agrees_length {α β : Type} {check : α → β → Bool} {xs : List α} {ys : List β}
    (eq : agrees check xs ys = true) : xs.length = ys.length := by
  induction xs generalizing ys with
  | nil => cases ys <;> simp_all [agrees]
  | cons a xs ih =>
    cases ys with
    | nil => contradiction
    | cons b ys =>
      change (check a b && agrees check xs ys) = true at eq
      have h := (Bool.and_eq_true_iff.mp eq).2
      exact congrArg Nat.succ (ih h)

theorem agrees_at {α β : Type} {check : α → β → Bool} {xs : List α} {ys : List β}
    (eq : agrees check xs ys = true) {i : Nat} {y : β} (atY : ys[i]? = some y) :
    ∃ x, xs[i]? = some x ∧ check x y = true := by
  induction xs generalizing i ys with
  | nil =>
    cases ys with
    | nil => simp at atY
    | cons => contradiction
  | cons a xs ih =>
    cases ys with
    | nil => contradiction
    | cons b ys =>
      change (check a b && agrees check xs ys) = true at eq
      obtain ⟨ok, rest⟩ := Bool.and_eq_true_iff.mp eq
      cases i with
      | zero =>
        have same : b = y := Option.some.inj atY
        subst y
        exact ⟨a, rfl, ok⟩
      | succ k => exact ih rest (i := k) atY

def bodyOK (raw : IIR.RawBody) (u : IIR.IirUnit) := decide (raw.decode = some u.body)

/-- Packet positions are offsets into a per-image extra buffer. Decoded
graphs store the actual input and control words. Keep the inline payload
for every inline operation, including addresses and literals. -/
def logical (n : Flow.Node) : Flow.Node :=
  if n.packet.isSome && !n.inlineAllowed then {n with data := 0} else n

def graphOf (image : Flow.Columns.Image) : Option Flow.Graph := do
  let g ← image.checkedGraph
  let normalized := {g with nodes := g.nodes.map logical}
  guard normalized.valid
  return normalized

theorem logical_ports (n : Flow.Node) :
    (logical n).packet = n.packet ∧ (logical n).flags = n.flags ∧
    (logical n).op = n.op ∧ (logical n).ty = n.ty := by
  unfold logical
  split <;> exact ⟨rfl, rfl, rfl, rfl⟩

theorem logical_literal (n : Flow.Node) (inline : n.packet = none) :
    logical n = n := by simp [logical, inline]

def graphOK (image : Flow.Columns.Image) (g : Flow.Graph) := decide (graphOf image = some g)

def machOK (image : Mach.Raw.MachFunc) (f : Mach.Func) :=
  decide (image.decode = some f)

inductive Path where
  | direct
  | mach (first : Mach.Raw.MachFunc) (outputs : List (Driver.Pass × Mach.Raw.MachFunc))

def machChangeOK (image : Driver.Pass × Mach.Raw.MachFunc) (c : Change) :=
  decide (image.1 = c.pass) && machOK image.2 c.result

def Path.matchesRequest : Path → PathChoice → Bool
  | .direct, .direct => true
  | .mach first outputs, .optimizing ev =>
    machOK first ev.selected && agrees machChangeOK outputs ev.changes
  | _, _ => false

def flowChangeOK (image : FlowOpt.Pass × Flow.Columns.Image) (c : FlowOpt.Replay.Change) :=
  decide (image.1 = c.phase) && graphOK image.2 c.output

structure Snapshot where
  units : List IIR.RawBody
  lower : Flow.Columns.Image
  middle : List (FlowOpt.Pass × Flow.Columns.Image) := []
  path : Path
  fetched : Hydrate.Bytes

def Snapshot.lowerOK (s : Snapshot) (r : Request) : Bool :=
  match r.program.units[r.program.entry]? with
  | none => false
  | some u =>
    match Lower.lowerWith r.program.pool r.depth u with
    | .error _ => false
    | .ok g => graphOK s.lower g

def Snapshot.check (s : Snapshot) (r : Request) : Bool :=
  agrees bodyOK s.units r.program.units &&
  s.lowerOK r && agrees flowChangeOK s.middle r.changes &&
  s.path.matchesRequest r.path &&
  match replay r with
  | .error _ => false
  | .ok bs => decide (bs = s.fetched)

structure Alignment (s : Snapshot) (r : Request) : Prop where
  units : s.units.length = r.program.units.length
  iir : ∀ {i : Nat} {u : IIR.IirUnit}, r.program.units[i]? = some u →
    ∃ raw : IIR.RawBody, s.units[i]? = some raw ∧ raw.decode = some u.body
  flow : ∀ {u : IIR.IirUnit} {g : Flow.Graph}, r.program.units[r.program.entry]? = some u →
    Lower.lowerWith r.program.pool r.depth u = .ok g → graphOf s.lower = some g
  middle : agrees flowChangeOK s.middle r.changes = true
  target : s.path.matchesRequest r.path = true
  code : replay r = .ok s.fetched

theorem aligned {s : Snapshot} {r : Request} (ok : s.check r = true) :
    Alignment s r := by
  simp only [Snapshot.check, Bool.and_eq_true] at ok
  obtain ⟨⟨⟨⟨units, lower⟩, middle⟩, path⟩, result⟩ := ok
  refine ⟨agrees_length units, ?_, ?_, middle, path, ?_⟩
  · intro i u atU
    obtain ⟨raw, idx, eq⟩ := agrees_at units atU
    exact ⟨raw, idx, of_decide_eq_true eq⟩
  · intro u g entry out
    simpa [Snapshot.lowerOK, entry, out, graphOK] using lower
  · cases hr : replay r with
    | error e => simp [hr] at result
    | ok code =>
      have same : code = s.fetched := by simpa [hr] using result
      rw [same]

theorem capture_facts {s : Snapshot} {r : Request} (ok : s.check r = true) :
    ∃ (u : IIR.IirUnit) (raw : IIR.RawBody) (before after : Flow.Graph),
      s.units[r.program.entry]? = some raw ∧ raw.decode = some u.body ∧
      graphOf s.lower = some before ∧ Accepted r u before after s.fetched := by
  have a := aligned ok
  obtain ⟨u, before, after, facts⟩ := replay_facts a.code
  obtain ⟨raw, pos, decoded⟩ := a.iir facts.entry
  exact ⟨u, raw, before, after, pos, decoded, a.flow facts.entry facts.lower, facts⟩

namespace Example
set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

def source : IIR.RawBody := ⟨[⟨12,0,22⟩], [], []⟩

/-- Distinct slices for arguments, results, the two state lists and IDs.
The last nine words form the return packet. -/
def lowered : Flow.Columns.Image :=
  { hot := [
      {opcode := 16, flags := {}, isPacket := false, reserved := 0, region := 0, ty := 8, data := 0},
      {opcode := 10, flags := {}, isPacket := true, reserved := 0, region := 0,
       ty := 22, data := 6 + 9 * 2^32}]
    cold := [{span := Flow.syntheticSpan}, {span := Flow.syntheticSpan}]
    regions := [{kind := 3, purity := 5, args := ⟨0,1⟩, results := ⟨1,1⟩,
                 stateIn := ⟨2,1⟩, stateOut := ⟨3,1⟩, nodes := ⟨4,2⟩}]
    extra := [0,0,0,0,0,1, 1,0,0,0,0,0,0,0,0]
    argTypes := [some 22] }

def snapshot (a : Arch) : Snapshot :=
  {units := [source], lower := lowered, path := .direct, fetched := Identity.text a}

theorem accepts (a : Arch) : (snapshot a).check (Identity.request a) = true := by
  cases a <;> rfl

theorem source_to_fetched (a : Arch) :
    ((IIR.machine Identity.program).onInputs Identity.Allowed).Refines
      ((Identity.native a (snapshot a).fetched).onInputs Identity.Allowed) :=
  Identity.refines a (aligned (accepts a)).code

example : ({snapshot .x86_64 with units := []} : Snapshot).check
    (Identity.request .x86_64) = false := rfl

example : ({snapshot .x86_64 with fetched := [0xc3]} : Snapshot).check
    (Identity.request .x86_64) = false := rfl

example : graphOf {lowered with extra := lowered.extra.take 14} = none := rfl

open X86.Examples in
def selected : Mach.Raw.MachFunc :=
  { arch := .x86_64, name := 0, callConv := .flurry_fast
    hot := [
      {opcode := Mach.X86MachOp.add_rr64.code, operands := ⟨0,3⟩},
      {opcode := Mach.X86MachOp.mov_rr64.code, operands := ⟨3,2⟩},
      {opcode := Mach.X86MachOp.ret.code, operands := ⟨5,1⟩, flags := {isTerminator := true}}]
    operands := [defReg 7, useReg 7, useReg 6, defReg 0, useReg 7, useReg 0]
    blocks := [{insts := ⟨0,3⟩}], blockInsts := [0,1,2] }

theorem select_to_image :
    selected.decode = some X86.Examples.addLeaf ∧
    (selected.decode.bind X86.emitLeaf) = some X86.Examples.image :=
  ⟨rfl, X86.Examples.addLeaf_emits⟩

example : ({selected with blockInsts := [0,1]} : Mach.Raw.MachFunc).decode = none := rfl
end Example
end Flurry.Neo.Pipeline.Capture
