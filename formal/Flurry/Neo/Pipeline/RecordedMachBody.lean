import Flurry.Neo.Pipeline.OptimizingDiagram
import Flurry.Neo.Pipeline.Capture

/-!
After copy elision, a virtual source operand may have lost its defining
instruction. For an allocated register-only leaf, read and write register
cells selected by the assignment column. This is a separate execution view.
The original decoded function is retained for validation and emission.
-/
namespace Flurry.Neo.Pipeline.RecordedMach
open Machine Identity

/-- Only handle scalar GPR registers. Require fixed registers to agree and
a coalesced source to share the register of its original definition.
No spill slot, missing assignment or rematerialization is a register. -/
def place (f : Mach.Func) (o : Mach.Operand) : Option Mach.Operand :=
  match Allocation.home f o.payload with
  | some (.reg p) =>
    if (o.isDef || o.isUse) ∧ o.cls = .gpr64 ∧ o.fixed?.getD p = p ∧
        Allocation.home f (Allocation.canon f o.payload) = some (.reg p) then
      some {o with payload := p}
    else none
  | _ => none

theorem place_reads_home {f : Mach.Func} {o p : Mach.Operand}
    (ok : place f o = some p) :
    Allocation.home f o.payload = some (.reg p.payload) ∧
    Allocation.home f (Allocation.canon f o.payload) = some (.reg p.payload) ∧
    o.fixed?.getD p.payload = p.payload ∧ p.role = o.role ∧ p.cls = .gpr64 := by
  unfold place at ok
  split at ok <;> try contradiction
  rename_i r home
  split at ok <;> try contradiction
  rename_i yes
  cases ok
  exact ⟨home,yes.2.2.2,yes.2.2.1,rfl,yes.2.1⟩

def placeRow (f : Mach.Func) (i : Mach.Inst) : Option Mach.Inst := do
  match i.op with
  | .x86 .nop | .arm .param_def | .arm .nop | .x86 .mov_rr64
  | .arm .mov_rr64 | .x86 .ret | .arm .ret =>
    return {i with operands := ← i.operands.mapM (place f)}
  | .x86 .add_checked | .arm .adds_checked =>
    let d :: l :: r :: constants := i.operands | none
    guard (d.isDef && l.isUse && r.isUse)
    guard (constants.length = (if i.op = .x86 .add_checked then 2 else 1))
    guard (constants.all fun c => c.role == .imm32)
    return {i with operands := (← place f d) :: (← place f l) :: (← place f r) :: constants}
  | _ => none

/-- A frameless physical interpreter for entry, copies, checked sums and return. Restrict
to one block with no edits or successors so that mapping to a register file
cannot skip any edge transfer, memory access or implicit spill. -/
def physical (f : Mach.Func) : Option Mach.Func := do
  guard (f.checkShape && Allocation.rowsOK f {})
  guard (f.entry = 0 ∧ f.slots = [] ∧ f.edits = [] ∧ f.copies = [])
  let [block] := f.blocks | none
  guard (block.params = [] ∧ block.succs = [])
  let rows ← block.insts.mapM (placeRow f)
  return {f with blocks := [{block with insts := rows}]}

def view (allocated : Bool) (f : Mach.Func) : Option Mach.Func :=
  if allocated then physical f else some f

def decoder (allocated : Bool) (raw : Mach.Raw.MachFunc) : Option Mach.Func :=
  raw.decode.bind (view allocated)

theorem returns_executes {f : Mach.Func}
    (run : ∀ x m, x < 2^64 → (Mach.machine f).Returns (input x m) (output x m)) :
    Executes (Mach.machine f) := by
  intro x m h
  obtain ⟨t,⟨s,start,path⟩,done⟩ := run x m h
  refine ⟨⟨s,start⟩,?_⟩
  intro u entry
  have eq : s = u := Option.some.inj (start.symm.trans entry)
  subst u
  exact ⟨t,path,done⟩

/-- Exact replay of a silent leaf run, followed by a normal return with
empty frame. -/
def start (x : Nat) (m : Memory) : Mach.State := {mem := m, args := [.bits 64 x]}
def stopped (f : Mach.Func) (n x : Nat) (m : Memory) :=
  ((Mach.replay (fun _ => none) f n (start x m)).getD ([],start x m)).2

theorem executed (f : Mach.Func) (n : Nat)
    (init : ∀ x m, Mach.init f (input x m) = some (start x m))
    (steps : ∀ x m, Mach.replay (fun _ => none) f n (start x m) = some ([],stopped f n x m))
    (finish : ∀ x m, x < 2^64 → (stopped f n x m).exit = some (.returned (.bits 64 x)))
    (frame : ∀ x m, (stopped f n x m).frame = [])
    (mem : ∀ x m, (stopped f n x m).mem = m) :
    Executes (Mach.machine f) := by
  apply returns_executes
  intro x m h
  refine ⟨_,⟨_,init x m,Mach.replay_sound (steps x m)⟩,finish x m h,?_⟩
  rw [frame,mem]
  exact .nil _

theorem blocked (f : Mach.Func) (n : Nat) (x : Nat) (m : Memory)
    (init : Mach.init f (input x m) = some (start x m))
    (steps : Mach.replay (fun _ => none) f n (start x m) = some ([],stopped f n x m))
    (live : (stopped f n x m).exit = none)
    (stuck : Mach.replay (fun _ => none) f 1 (stopped f n x m) = none) :
    (Mach.machine f).Blocks (input x m) [] := by
  refine ⟨_,⟨_,init,Mach.replay_sound steps⟩,?_,?_⟩
  · rintro ⟨a,v,step⟩
    have replayed := Mach.replay_next step (n := 0) (u := v) (b := []) rfl
    rw [stuck] at replayed
    contradiction
  · rintro ⟨_,_,done⟩
    have bad := live.symm.trans done.1
    contradiction

theorem mach_det (f : Mach.Func) : (Mach.machine f).Determinate where
  step l r := Mach.deterministic l r
  exit l r := Mach.final_unique l r
  terminal fin step := Mach.final_no_step fin _ step

theorem not_executes {f : Mach.Func} {x : Nat} {m : Memory}
    (bad : (Mach.machine f).Blocks (input x m) []) (h : x < 2^64) :
    ¬ Executes (Mach.machine f) := by
  rintro runs
  obtain ⟨_,⟨s,init,path⟩,noStep,noExit⟩ := bad
  obtain ⟨v,done,exit⟩ := (runs x m h).2 s init
  obtain ⟨_,_,rest⟩ := (mach_det f).residual done exit path
  cases rest with
  | nil => exact noExit ⟨_,_,exit⟩
  | next head _ => exact noStep ⟨_,_,head⟩

end Flurry.Neo.Pipeline.RecordedMach
