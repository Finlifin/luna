import Flurry.Neo.Pipeline.RecordedMach
import Flurry.Neo.FlowOpt.DeadUnit
import Flurry.Neo.Lower.Located
import Flurry.Neo.Hydrate.MachORead

/-! Whole-function translation validation when the middle end exposes
only its two endpoints. No pass history is manufactured. The independent
machine proof follows every captured Mach row in order, including
unchanged rows and allocation-specific indexing. -/
namespace Flurry.Neo.Pipeline.Endpoint
open Machine RecordedMach

structure Sample where
  raw : IIR.RawBody
  source : IIR.IirUnit
  lower : Flow.Columns.Image
  optimized : Flow.Columns.Image
  path : Capture.Path
  image : Hydrate.ELFRead.Image
  symbol : String

structure Plan where
  options : Driver.Options
  depth : Nat
  before : Flow.Graph
  after : Flow.Graph
  ev : Evidence
  bytes : Hydrate.Bytes

def fetch (s : Sample) (p : Plan) : Option Hydrate.Bytes :=
  match p.options.link.format, p.options.link.arch with
  | .elf, arch => Hydrate.ELFRead.fetch arch s.image s.symbol
  | .machO, .aarch64 => Hydrate.MachORead.fetch s.image ("_" ++ s.symbol) p.bytes.length
  | .machO, .x86_64 => none

def program (s : Sample) : IIR.Program := {units := [s.source],entry := 0}

def check (s : Sample) (p : Plan) : Bool :=
  Capture.bodyOK s.raw s.source &&
  decide ((Lower.Located.lower {} p.depth s.source).toOption = some p.before) &&
  Capture.graphOK s.lower p.before &&
  Capture.graphOK s.optimized p.after &&
  FlowOpt.DeadUnit.validate p.before p.after &&
  s.path.matchesRequest (.optimizing p.ev) &&
  decide ((generate p.options s.source p.after (.optimizing p.ev)).toOption = some p.bytes) &&
  decide (fetch s p = some p.bytes)

structure Aligned (s : Sample) (p : Plan) : Prop where
  source : s.raw.decode = some s.source.body
  lowered : Lower.Located.lower {} p.depth s.source = .ok p.before
  first : Capture.graphOf s.lower = some p.before
  last : Capture.graphOf s.optimized = some p.after
  change : FlowOpt.DeadUnit.validate p.before p.after = true
  snapshots : s.path.matchesRequest (.optimizing p.ev) = true
  code : generate p.options s.source p.after (.optimizing p.ev) = .ok p.bytes
  read : fetch s p = some p.bytes

variable {s : Sample} {p : Plan} {P : Input → Prop}

private theorem success {α β : Type} (v : Except α β) (x : β) :
    v.toOption = some x ↔ v = .ok x := by cases v <;> simp [Except.toOption]

theorem checked : check s p = true ↔ Aligned s p := by
  simp only [check,Capture.bodyOK,Capture.graphOK,Bool.and_eq_true,decide_eq_true_eq,success]
  constructor
  · rintro ⟨⟨⟨⟨⟨⟨⟨a,b⟩,c⟩,d⟩,e⟩,f⟩,g⟩,h⟩
    exact ⟨a,b,c,d,e,f,g,h⟩
  · rintro ⟨a,b,c,d,e,f,g,h⟩
    exact ⟨⟨⟨⟨⟨⟨⟨a,b⟩,c⟩,d⟩,e⟩,f⟩,g⟩,h⟩

theorem reject_read (mismatch : fetch s p ≠ some p.bytes) : check s p = false := by
  exact Bool.eq_false_iff.mpr fun ok => mismatch (checked.mp ok).read

theorem reject_missing_mach : check {s with path := .direct} p = false := by
  apply Bool.eq_false_iff.mpr
  intro ok
  have impossible := (checked.mp ok).snapshots
  contradiction

theorem allocation (ok : check s p = true) :
    ∃ last, Allocated p.options s.source p.after p.ev last ∧
      Load.emit p.options.link.arch last = some p.bytes := by
  have gen := (checked.mp ok).code
  unfold generate at gen
  cases valid : p.after.valid <;> cases name : (s.source.symbol == p.after.symbol) <;>
    cases route : Driver.route p.options p.after <;>
    simp only [valid,name,route] at gen
  all_goals try contradiction
  all_goals
    cases done : finishMach p.options s.source p.after p.ev with
    | error => rw [done] at gen; contradiction
    | ok last =>
      rw [done] at gen
      have bind_ok {α : Type} (x : α) (f : α → Except Failure Hydrate.Bytes) :
          ((Except.ok x : Except Failure α) >>= f) = f x := rfl
      simp only [ite_true,pure,bind_ok] at gen
      cases wire : Load.emit p.options.link.arch last <;> rw [wire] at gen
      · contradiction
      · cases gen
        exact ⟨last,finish_facts done,wire⟩

/-- Physical operands are resolved at the allocator boundary, including
the row on which the assignments first become available. -/
inductive Chain (P : Input → Prop) (target : Machine T) :
    {S : Type} → Machine S → List Row → Prop where
  | done {S : Type} {left : Machine S} (assembly : left.Refines target) :
      Chain P target left []
  | next {S : Type} {left : Machine S} {r : Row} {rs : List Row} {f : Mach.Func}
      (decoded : decoder r.1 r.2 = some f)
      (edge : left.Refines (atMach P f))
      (rest : Chain P target (atMach P f) rs) :
      Chain P target left (r :: rs)

theorem Chain.sound {S T : Type} {left : Machine S} {right : Machine T} {rows : List Row}
    (chain : Chain P right left rows) : left.Refines right := by
  induction chain with
  | done assembly => exact assembly
  | next _ edge _ ih => exact edge.trans ih

theorem Chain.of_runs {T : Type} {target : Machine T} {rows : List Row}
    (Runs : {S : Type} → Machine S → Prop)
    (edge : ∀ {S : Type} {c : Machine S} {f : Mach.Func}, Runs c → Runs (Mach.machine f) →
      (c.onInputs P).Refines (atMach P f))
    (assembly : ∀ {S : Type} {c : Machine S}, Runs c → (c.onInputs P).Refines target)
    (each : ∀ r ∈ rows, ∃ f, decoder r.1 r.2 = some f ∧ Runs (Mach.machine f))
    {S : Type} {c : Machine S} (start : Runs c) : Chain P target (c.onInputs P) rows := by
  induction rows generalizing S with
  | nil => exact .done (assembly start)
  | cons r rows ih =>
    obtain ⟨f,decode,run⟩ := each r (by simp)
    exact .next decode (edge start run) (ih (fun i mem => each i (by simp [mem])) run)

theorem sound (ok : check s p = true)
    (lower : ((IIR.machine (program s)).onInputs P).Refines (atFlow P p.before))
    (back : Chain P (atHost P p.options s.source p.bytes) (atFlow P p.after) (stages s.path)) :
    IIR.checkProgram (program s) = true ∧ fetch s p = some p.bytes ∧
    ((IIR.machine (program s)).onInputs P).Refines (atHost P p.options s.source p.bytes) := by
  have a := checked.mp ok
  exact ⟨(Lower.Located.sound a.lowered).2.1,a.read,
    (lower.trans (FlowOpt.DeadUnit.sound a.change {} P)).trans back.sound⟩

end Flurry.Neo.Pipeline.Endpoint
