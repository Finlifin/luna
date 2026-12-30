import Flurry.Neo.Pipeline.Replay
import Flurry.Neo.Pipeline.Refinement

/-!
An input to the driver, not a preselected Mach function. Both products
are reconstructed from the same decoded IIR. The entry ABI is a function
call, not a claim about the stack supplied by the kernel at process start.
-/
namespace Flurry.Neo.Pipeline.Identity
open Machine

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

def unit : IIR.IirUnit :=
  let t : IIR.Ty := {core := 22}
  { body := [{op := .local, ty := t}], spans := [.source 0 1]
    locals := [t], params := [{slot := some 0, ty := t}], root := 0, retTy := t }

def program : IIR.Program := {units := [unit], entry := 0}

def request (a : Arch) : Request :=
  { options := {link := {arch := a}}, depth := 1, program
    decisions := {profile := .debug, arch := a}, changes := [], path := .direct }

def graph : Flow.Graph :=
  { nodes := [{op := .const_unit, ty := 8}, Lower.scalarExit 0 none 22 .ret_val (some (.arg 0))]
    regions := [{kind := .fn_region, purity := 5, args := [.arg 0], results := [.arg 0],
                 nodes := [0,1], stateIn := [0], stateOut := [0]}]
    argTypes := [some 22] }

def projected : Flow.Graph :=
  { graph with
    nodes := [{op := .const_unit, ty := 8, flags := {dead := true}},
              {op := .early_exit, ty := 22, packet := some {inputs := [.arg 0]}}]
    regions := [{kind := .fn_region, purity := 5, args := [.arg 0], nodes := [1]}] }

def text : Arch → Hydrate.Bytes
  | .x86_64 => [0x48,0x89,0xf8,0xc3]
  | .aarch64 => [0xc0,0x03,0x5f,0xd6]

theorem shape : IIR.checkProgram program = true ∧
    Lower.lowerWith program.pool 1 unit = .ok graph ∧ forDirect graph = some projected :=
  ⟨rfl, rfl, rfl⟩

theorem fetched (a : Arch) : replay (request a) = .ok (text a) := by
  cases a <;> rfl

theorem rejects_depth (a : Arch) :
    replay {(request a) with depth := 0} = .error (.lowering .depth) := by
  cases a <;> rfl

theorem rejects_missing_passes (a : Arch) :
    replay {(request a) with options := {level := 3, link := {arch := a}}} = .error .middle := by
  cases a <;> rfl

theorem rejects_unproved_add (a : Arch) :
    replay {(request a) with program := Witness.program, depth := 2} = .error .directProjection := by
  cases a <;> rfl

def input (x : Nat) (m : Memory) : Input := {args := [.bits 64 x], mem := m}
def output (x : Nat) (m : Memory) : Outcome := {exit := .returned (.bits 64 x), mem := m}
def Allowed (i : Input) := ∃ x m, i = input x m ∧ x < 2^64

theorem source_run (x : Nat) (m : Memory) :
    (IIR.machine program).Returns (input x m) (output x m) :=
  IIR.run_sound (fuel := 4) rfl

theorem graph_runs (x : Nat) (m : Memory) :
    (Flow.machine graph).Returns (input x m) (output x m) ∧
    (Flow.machine projected).Returns (input x m) (output x m) :=
  ⟨(Flow.execute_iff {} graph _ _).mp ⟨2, rfl⟩,
   (Flow.execute_iff {} projected _ _).mp ⟨1, rfl⟩⟩

def Executes {S : Type} (cpu : Machine S) :=
  ∀ x m, x < 2^64 → cpu.Starts (input x m) ∧
    ∀ s, cpu.initial (input x m) s → cpu.Complete s (output x m)

theorem arm : Executes (ARM.machine (Load.armBytes (text .aarch64)) 0) := by
  intro x m bound
  let cpu := ARM.machine (Load.armBytes (text .aarch64)) 0
  let s₀ : ARM.State := {pc := 0, mem := m}
  let s := (s₀.put 30 ARM.retAddr).put 0 x
  let t := {s with done := some (.returned s.result)}
  have init : ARM.start 0 (input x m) = some s := by
    simp [ARM.start, ARM.argsAt, input, bound, s, s₀, guard]
  refine ⟨⟨s, init⟩, ?_⟩
  intro u entry
  have eq : s = u := Option.some.inj (init.symm.trans entry)
  subst u
  have one : cpu.step s [] t := by
    have assembled : ARM.assemble [.jump .ret 30] = some (Load.armBytes (text .aarch64)) := by
      decide
    have link : s.zr 30 = ARM.retAddr := by
      change ARM.retAddr % ARM.u64 = ARM.retAddr
      decide
    change ARM.step _ s = some ([], t)
    rw [ARM.step_assembled (k := 0) (i := .jump .ret 30) assembled rfl rfl rfl]
    simp only [ARM.execute, link, ite_true, t]
  refine ⟨t, .single one, ?_, rfl⟩
  change some (Exit.returned (.bits 64 (x % 2^64))) = some (.returned (.bits 64 x))
  rw [Nat.mod_eq_of_lt bound]

theorem amd : Executes (X86.machine (Load.x86Bytes (text .x86_64))) := by
  intro x m bound
  let code := Load.x86Bytes (text .x86_64)
  let cpu := X86.machine code
  let start := fun rs : X86.Regs => ({bank := {regs := rs}, mem := m} : X86.State).write 7 x
  have init (rs : X86.Regs) : X86.entry .x86Fast (input x m) rs = some (start rs) := by
    have arg : X86.argWord (.bits 64 x) = some (x, none) :=
      ite_eq_left ⟨by decide, by decide, bound⟩
    simp only [X86.entry, input, ABI.Conv.regs, X86.deliver, arg]
    <;> rfl
  refine ⟨⟨start (fun _ => 0), fun _ => 0, fun _ => (by decide : 0 < 2^64), init _⟩, ?_⟩
  rintro u ⟨rs, _, entry⟩
  have eq : start rs = u := Option.some.inj ((init rs).symm.trans entry)
  subst u
  let t := (X86.step code (start rs)).getD (start rs)
  let v := (X86.step code t).getD t
  have first : cpu.step (start rs) [] t := ⟨rfl, rfl⟩
  have second : cpu.step t [] v := ⟨rfl, rfl⟩
  refine ⟨v, .next first (.single second), ?_, rfl⟩
  change some (Exit.returned (.bits 64 ((x % 2^64) % 2^64))) = some (.returned (.bits 64 x))
  rw [Nat.mod_mod, Nat.mod_eq_of_lt bound]

def native (a : Arch) (bs : Hydrate.Bytes) :=
  Load.native a ((request a).options.cc unit) bs

theorem runs (a : Arch) : Executes (native a (text a)) ∧ (native a (text a)).Determinate := by
  cases a with
  | x86_64 => exact ⟨amd, Witness.x86Det _⟩
  | aarch64 => exact ⟨arm, Witness.armDet _⟩

/-- Covers all legal initial register assignments and arbitrary initial
memory. The target is the successful result of the driver, including the
readback from the executable mapping. -/
theorem refines (a : Arch) {bs : Hydrate.Bytes} (built : replay (request a) = .ok bs) :
    ((IIR.machine program).onInputs Allowed).Refines ((native a bs).onInputs Allowed) := by
  have same : text a = bs := Except.ok.inj ((fetched a).symm.trans built)
  subst bs
  obtain ⟨execute, det⟩ := runs a
  apply (det.restrict Allowed).refine_of_complete
  · rintro _ ⟨_, ⟨x, m, rfl, bound⟩, _⟩
    obtain ⟨s, h⟩ := (execute x m bound).1
    exact ⟨s, ⟨x, m, rfl, bound⟩, h⟩
  · rintro _ s ⟨⟨x, m, rfl, bound⟩, init⟩
    obtain ⟨v, path, exit⟩ := (execute x m bound).2 s init
    exact ⟨output x m,
      (restricted_return _ _ _).mpr ⟨⟨x, m, rfl, bound⟩, source_run x m⟩,
      v, (restricted_path _).mpr path, exit⟩

end Flurry.Neo.Pipeline.Identity
