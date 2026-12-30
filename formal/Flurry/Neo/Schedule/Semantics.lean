import Flurry.Neo.Schedule.SemanticsDiagram
import Flurry.Neo.Pipeline.OptimizingVirtual

/-!
Instantiate the scheduler at the host replay boundary. The ordinary
`inspect` evidence supplies the actual order and dependence check. The
additional decidable guard checks movable operand shapes and the control
column. No diagram, termination premise or successful evaluation witness
needs to be supplied for these pre-RA and post-RA edges.
-/

namespace Flurry.Neo.Pipeline

open Schedule.Semantics Machine

variable {ev : Evidence} {f : Mach.Func} {c : Change} {cs : List Change}
  {phase : Schedule.Phase} {P : Input → Prop}

def scheduleDiagram (P : Input → Prop)
    (ok : inspect ev f c = true) (stage : phaseOf c.pass = some phase)
    (domain : safe (schedulePolicy ev phase) f c.result = true) :
    Diagram (atMach P f) (atMach P c.result) :=
  (Certified.mk (checked_schedule ok stage) domain).diagram (fun _ => none) P

theorem ChangesPreserve.of_schedule
    (ok : inspect ev f c = true) (stage : phaseOf c.pass = some phase)
    (domain : safe (schedulePolicy ev phase) f c.result = true)
    (tail : ChangesPreserve P c.result cs) :
    ChangesPreserve P f (c :: cs) :=
  .next (.inr ⟨scheduleDiagram P ok stage domain⟩) tail

/-- Eliminate obligations for virtual-program equivalences, including
assignment-only changes, and checked scheduling edges in any pass chain.
The check is used together with the original replay certificate.
 Unrecognized changes retain the original proof obligation. -/
def covered (ev : Evidence) (f : Mach.Func) (c : Change) : Bool :=
  sameVirtual f c.result ||
  match phaseOf c.pass with
  | none => false
  | some phase => safe (schedulePolicy ev phase) f c.result

inductive Remaining (P : Input → Prop) (ev : Evidence) : Mach.Func → List Change → Prop where
  | done (f : Mach.Func) : Remaining P ev f []
  | next {f : Mach.Func} {c : Change} {cs : List Change}
      (uncovered : covered ev f c = false →
        Nonempty (Diagram (atMach P f) (atMach P c.result)))
      (tail : Remaining P ev c.result cs) : Remaining P ev f (c :: cs)

theorem CheckedSteps.discharge {o : Driver.Options} {u : IIR.IirUnit}
    {g : Flow.Graph} {last : Mach.Func}
    (steps : CheckedSteps o u g ev f cs last) (proofs : Remaining P ev f cs) :
    ChangesPreserve P f cs := by
  induction steps with
  | done => exact .done _
  | @next prev change cs last _ checked _ ih =>
    cases proofs with
    | next fallback rest =>
      refine .next ?_ (ih rest)
      cases h : covered ev prev change with
      | false => exact .inr (fallback h)
      | true =>
        rcases Bool.or_eq_true_iff.mp h with same | admitted
        · exact .inr ⟨virtualDiagram same P⟩
        · cases stage : phaseOf change.pass with
          | none => rw [stage] at admitted; contradiction
          | some mode =>
            rw [stage] at admitted
            exact .inr ⟨scheduleDiagram P checked stage admitted⟩

def coveredChain (ev : Evidence) : Mach.Func → List Change → Bool
  | _, [] => true
  | f, c :: cs => covered ev f c && coveredChain ev c.result cs

theorem Remaining.of_covered (ok : coveredChain ev f cs = true) (P : Input → Prop) :
    Remaining P ev f cs := by
  induction cs generalizing f with
  | nil => exact .done _
  | cons c cs ih =>
    obtain ⟨edge,rest⟩ := Bool.and_eq_true_iff.mp ok
    exact .next (fun h => by rw [edge] at h; contradiction) (ih rest)

theorem finish_refines {o : Driver.Options} {u : IIR.IirUnit}
    {g : Flow.Graph} {last : Mach.Func}
    (ok : finishMach o u g ev = .ok last) (auto : coveredChain ev ev.selected ev.changes = true)
    (P : Input → Prop) : (atMach P ev.selected).Refines (atMach P last) := by
  have steps := (finish_facts ok).steps
  exact steps.sound (steps.discharge (.of_covered auto P))

/-- All schedule and metadata edges can be discharged by replay. The
selection and physical emission diagrams still refer to the exact first
and last bodies, including the final allocation and register assignments. -/
theorem BackendProof.of_covered {o : Driver.Options} {u : IIR.IirUnit}
    {g : Flow.Graph} {last : Mach.Func} {bs : Hydrate.Bytes}
    (select : Diagram (atFlow P g) (atMach P ev.selected))
    (ok : finishMach o u g ev = .ok last)
    (auto : coveredChain ev ev.selected ev.changes = true)
    (emitted : Load.emit o.link.arch last = some bs)
    (assembly : Diagram (atMach P last) (atHost P o u bs)) :
    BackendProof P o u g bs (.optimizing ev) :=
  .optimizing select ok ((finish_facts ok).steps.discharge (.of_covered auto P)) emitted assembly

end Flurry.Neo.Pipeline

namespace Flurry.Neo.Schedule.Semantics.Examples
open Mach Pipeline Machine

def constant (id reg value : Nat) : Inst :=
  {id, op := .x86 .mov_ri32,
   operands := [{role := .def_vreg, payload := reg}, {role := .imm32, payload := value}]}

def barrierRow : Inst := {id := 2, op := .x86 .mfence, flags := {hasSideEffect := true}}
def doneRow : Inst :=
  {id := 3, op := .x86 .ret, flags := {isTerminator := true},
   operands := [{role := .use_vreg, payload := 0}]}

def build (rows : List Inst) : Func :=
  {blocks := [{insts := rows}], classes := [.gpr64, .gpr64]}

def original := build [constant 0 0 1, constant 1 1 2, barrierRow, doneRow]
def swapped := build [constant 1 1 2, constant 0 0 1, barrierRow, doneRow]
def evidence : Evidence := {selected := original, changes := [], fuel := 4}
def reorder : Change := {pass := .preSchedule, result := swapped}

set_option maxRecDepth 4096
set_option maxHeartbeats 800000

theorem reorder_ok : Pipeline.inspect evidence original reorder = true ∧
    safe (schedulePolicy evidence .preRA) original swapped = true :=
  ⟨rfl, rfl⟩

theorem pre_and_post (P : Input → Prop) :
    ChangesPreserve P original [reorder,{pass := .postSchedule, result := original}] := by
  refine .of_schedule reorder_ok.1 (phase := .preRA) rfl reorder_ok.2 ?_
  exact .of_schedule (ev := evidence) (phase := .postRA) rfl rfl rfl (.done _)

/-- Execute the return and fence, and transfer the observable event and
value across the order change even for an arbitrary initial memory. -/
theorem returns (m : Memory) :
    (machine original).Returns {args := [], mem := m}
      {exit := .returned (.bits 64 1), mem := m, trace := [.atomic 0 0 7 4 0 0]} := by
  let i : Input := {args := [], mem := m}
  let o : Outcome := {exit := .returned (.bits 64 1), mem := m, trace := [.atomic 0 0 7 4 0 0]}
  let s : State := {mem := m}
  let advance := fun s : State => ((fetch swapped s).bind (execute (fun _ => none) swapped s)
      |>.map Prod.snd).getD s
  let t := advance s
  let v := advance t
  let w := advance v
  let z := advance w
  have first : (machine swapped).step s [] t := ⟨rfl, constant 1 1 2, rfl, rfl⟩
  have second : (machine swapped).step t [] v := ⟨rfl, constant 0 0 1, rfl, rfl⟩
  have fence : (machine swapped).step v o.trace w := ⟨rfl, barrierRow, rfl, rfl⟩
  have ret : (machine swapped).step w [] z := ⟨rfl, doneRow, rfl, rfl⟩
  have target : (machine swapped).Returns i o :=
    ⟨z, ⟨s,rfl,.next first (.next second (.next fence (.single ret)))⟩, rfl, .nil _⟩
  have proof := (scheduleDiagram (fun _ => True) reorder_ok.1 (phase := .preRA)
    rfl reorder_ok.2).sound
  exact ((restricted_return _ i o).mp
    (proof.termination i o ((restricted_return _ i o).mpr ⟨trivial,target⟩))).2

example : Pipeline.inspect evidence original
    {pass := .preSchedule,
     result := build [constant 0 0 1, barrierRow, constant 1 1 2, doneRow]} = false := rfl

def frameLea : Inst :=
  {id := 0, op := .x86 .lea_disp,
   operands := [{role := .def_vreg}, {role := .mem_slot}, {role := .imm32}]}

example : ready frameLea = false := rfl

def frameSource := build [frameLea, constant 1 1 2, doneRow]
def frameMoved := build [constant 1 1 2, frameLea, doneRow]

example : safe (schedulePolicy evidence .preRA) frameSource frameSource = true := rfl

/-- This pass has a structural order certificate, but moving the LEA
would need the frame fallback's semantic commutation proof. -/
example : validate (schedulePolicy evidence .preRA) frameSource frameMoved = true ∧
    safe (schedulePolicy evidence .preRA) frameSource frameMoved = false := ⟨rfl,rfl⟩

def allocated : Func := {swapped with assigned := [some (.reg 7),some (.reg 0)]}

example : coveredChain evidence original
    [reorder, {pass := .allocate .chordal, result := allocated}] = true := rfl

example : coveredChain evidence original
    [{pass := .allocate .chordal, result := allocated}] = false := rfl

end Flurry.Neo.Schedule.Semantics.Examples
