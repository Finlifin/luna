import Flurry.Neo.Pipeline.OptimizingDiagram
import Flurry.Neo.Pipeline.OptimizingReplay

namespace Flurry.Neo.Pipeline.Optimizing
open Witness Machine

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

/-- The Mach machine has virtual operands during both phases. Physical
assignment is additionally checked by the allocator and by the execution
proof for the emitted instructions, which operate on physical registers. -/
theorem mach_runs (a : Arch) (allocated : Bool) (x y : Nat) (m : Memory) :
    (Mach.machine (body a allocated)).Returns (input x y m) (output ((x+y) % 2^64) m) := by
  let f := body a allocated
  let cpu := Mach.machine f
  let start : Mach.State := {mem := m, args := [.bits 64 x, .bits 64 y]}
  let s := (start.bindReg 0 (x % 2^64)).bindReg 1 (y % 2^64)
  let z := (x % 2^64 + y % 2^64) % 2^64
  let t := Mach.pureNext s (add a) (Mach.writeReg s.regs 2 z)
  have init : cpu.initial (input x y m) s := by cases a <;> rfl
  have first : cpu.step s [] t := by
    apply Mach.step_pure (f := f) (s := s) (i := add a) (r := Mach.writeReg s.regs 2 z)
    all_goals cases a <;> rfl
  have same : z = (x+y) % 2^64 := (Nat.add_mod x y _).symm
  cases a with
  | aarch64 =>
    let u := t.finish (.returned (.bits 64 (z % 2^64)))
    have last : cpu.step t [] u := ⟨rfl,ret .aarch64,rfl,rfl⟩
    exact ⟨u, ⟨s,init,.next first (.single last)⟩,
      congrArg (fun w => some (Exit.returned (.bits 64 w)))
        (show z % 2^64 = (x+y) % 2^64 by rw [same,Nat.mod_mod]), Mach.Release.nil m⟩
  | x86_64 =>
    let u := Mach.pureNext t move (Mach.writeReg t.regs 3 (z % 2^64))
    let v := u.finish (.returned (.bits 64 ((z % 2^64) % 2^64)))
    have second : cpu.step t [] u :=
      Mach.step_pure (f := f) (s := t) (i := move) (r := Mach.writeReg t.regs 3 (z % 2^64))
        rfl rfl rfl
    have last : cpu.step u [] v := ⟨rfl,ret .x86_64,rfl,rfl⟩
    exact ⟨v, ⟨s,init,.next first (.next second (.single last))⟩,
      congrArg (fun w => some (Exit.returned (.bits 64 w)))
        (show (z % 2^64) % 2^64 = (x+y) % 2^64 by rw [same,Nat.mod_mod,Nat.mod_mod]),
      Mach.Release.nil m⟩

theorem mach_det (f : Mach.Func) : (Mach.machine f).Determinate where
  step l r := Mach.deterministic l r
  exit l r := Mach.final_unique l r
  terminal fin step := Mach.final_no_step fin _ step

theorem mach_realizes (a : Arch) (allocated : Bool) :
    Realizes (Mach.machine (body a allocated)) := by
  intro x y mem fits
  obtain ⟨t, ⟨s, init, path⟩, done⟩ := mach_runs a allocated x y mem
  rw [Nat.mod_eq_of_lt fits] at done
  refine ⟨⟨s,init⟩, ?_⟩
  intro u entry
  have eq : s = u := Option.some.inj (init.symm.trans entry)
  subst u
  exact ⟨t,path,done⟩

theorem flow_realizes : Realizes (Flow.machine graph) := by
  intro x y m h
  obtain ⟨t, ⟨s, init, path⟩, done⟩ := (Witness.checked x y h m).2
  refine ⟨⟨s, init⟩, ?_⟩
  intro u start
  have same : s = u := init.2.symm.trans start.2
  subst u
  exact ⟨t, path, done⟩

def native (a : Arch) := Load.native a ((options a).cc addUnit) (code a)

theorem cpu_realizes (a : Arch) : Realizes (native a) := by
  cases a with
  | x86_64 => exact AMD64.realizes
  | aarch64 => exact armRealizes

theorem cpu_det (a : Arch) : (native a).Determinate := by
  cases a with
  | x86_64 => exact x86Det _
  | aarch64 => exact armDet _

def Computes {S : Type} (cpu : Machine S) :=
  ∀ x y m, x+y < 2^64 → cpu.Returns (input x y m) (output (x+y) m)

theorem computes {S : Type} {cpu : Machine S} (p : Realizes cpu) : Computes cpu := by
  intro x y m h
  obtain ⟨⟨s, init⟩, execute⟩ := p x y m h
  obtain ⟨t, path, fin⟩ := execute s init
  exact ⟨t, ⟨s, init, path⟩, fin⟩

noncomputable def diagram {S T : Type} {src : Machine S} {dst : Machine T}
    (returns : Computes src) (det : dst.Determinate) (runs : Realizes dst) :
    Diagram (src.onInputs InRange) (dst.onInputs InRange) := by
  apply Diagram.ofSilent (det.restrict InRange)
  · rintro _ ⟨_, ⟨x,y,m,rfl,h⟩, _⟩
    obtain ⟨s, init⟩ := (runs x y m h).1
    exact ⟨s, ⟨x,y,m,rfl,h⟩, init⟩
  · rintro _ s ⟨⟨x,y,m,rfl,h⟩, init⟩
    obtain ⟨t, path, fin⟩ := (runs x y m h).2 s init
    exact ⟨.returned (.bits 64 (x+y)), m,
      (restricted_return _ _ _).mpr ⟨⟨x,y,m,rfl,h⟩, returns x y m h⟩,
      t, (restricted_path _).mpr path, fin⟩

noncomputable def lowering :
    Diagram source flow :=
  diagram (src := IIR.machine program) (fun x y m h => (Witness.checked x y h m).1)
    flowDet flow_realizes

noncomputable def selection (a : Arch) :
    Diagram flow (atMach InRange (body a false)) :=
  diagram (computes flow_realizes) (mach_det _) (mach_realizes a false)

noncomputable def assembly (o : Driver.Options) :
    Diagram (atMach InRange (body o.link.arch false))
      (atHost InRange o addUnit (code o.link.arch)) := by
  have cc : o.cc addUnit = (options o.link.arch).cc addUnit := by
    unfold Driver.Options.cc ABI.physicalConvention Driver.Options.platform
    cases o.link.arch <;> cases o.link.format <;> rfl
  unfold atHost
  rw [cc]
  exact diagram (computes (mach_realizes o.link.arch false))
    (cpu_det o.link.arch) (cpu_realizes o.link.arch)

end Flurry.Neo.Pipeline.Optimizing
