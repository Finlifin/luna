import Flurry.Neo.Pipeline.ProjectionRoute
import Flurry.Neo.TPDE.ArmRun
import Flurry.Neo.X86.RunTPDE

/-! From the unprojected source Flow graph to the exact register-only
host executable produced by the modeled direct route. The argument
domain refers only to the source graph. The same result holds for the
readback of the published image after successful replay. -/
namespace Flurry.Neo.Pipeline.Projection
open Machine Driver
variable {o : Options} {u : IIR.IirUnit} {g : Flow.Graph} {bs : Hydrate.Bytes}
  {P : Input → Prop} {r : Request}

theorem machine_code {body : Flow.Graph} {b : TPDE.Body} {p : TPDE.Product}
    (accepted : TPDE.certify (directCfg o u) body = some (b,p)) (admitted : Admits P b)
    (bound : b.args.length ≤ (directCfg o u).paramRegs.length)
    (emit : directBytes o.link.arch p = .ok bs) :
    ImplementsProduct (Load.native o.link.arch (o.cc u) bs) P (directCfg o u) b.args.length p := by
  cases arch : o.link.arch with
  | aarch64 => rw [← arch]; exact TPDE.ArmRun.native_product arch accepted admitted bound emit
  | x86_64 =>
    rw [← arch]
    exact X86.Tpde.driver_product arch (x86_convention arch (returning accepted)) bound admitted emit

theorem backend (ok : generate o u g .direct = .ok bs)
    (scope : ∀ i, P i → Inputs g i) :
    BackendProof P o u g bs .direct := by
  obtain ⟨body,b,p,proj,accepted,bound,emit⟩ := generated ok
  have admitted := domain proj accepted scope
  exact direct proj accepted admitted emit (machine_code accepted admitted bound emit)

/-- The witness is common to all legal assignments of caller registers.
The target starts, completes silently with that value and preserves the
entire input memory. This also rules out a vacuous empty target. -/
theorem completes (ok : generate o u g .direct = .ok bs) (i : Input) (hi : Inputs g i) :
    let cpu := Load.native o.link.arch (o.cc u) bs
    cpu.Starts i ∧ ∃ v,
      (Flow.machine g).Returns i {exit := .returned (.bits 64 v), mem := i.mem} ∧
      ∀ s, cpu.initial i s → cpu.Complete s {exit := .returned (.bits 64 v), mem := i.mem} := by
  obtain ⟨body,b,p,proj,accepted,bound,emit⟩ := generated ok
  have admitted : Admits (Inputs g) b := domain proj accepted (fun _ h => h)
  have impl := machine_code accepted admitted bound emit
  refine ⟨impl.start i hi, ?_⟩
  obtain ⟨args, m, rfl⟩ := admitted i hi
  obtain ⟨v, run, src, _⟩ := executions proj accepted args m
  exact ⟨v,src,impl.execute b.args rfl args m v run⟩

theorem flow_to_native (ok : generate o u g .direct = .ok bs) :
    (atFlow (Inputs g) g).Refines (atHost (Inputs g) o u bs) :=
  (backend ok (fun _ hi => hi)).sound

/-- Replaying the direct path needs no middle-pass evidence. Its only
successful route has the debug profile, with an empty pass schedule.
No assumptions about the emitted instructions or register file are needed. -/
theorem replayed (ok : replay r = .ok bs) (tpde : r.path = .direct) :
    ∃ v before, r.program.units[r.program.entry]? = some v ∧
      Lower.lowerWith r.program.pool r.depth v = .ok before ∧
      r.changes = [] ∧ publishedText r.options.link bs = some bs ∧
      (atFlow (Inputs before) before).Refines (atHost (Inputs before) r.options v bs) := by
  obtain ⟨v,a,b,facts⟩ := replay_facts ok
  obtain ⟨changes,rfl⟩ := noMiddle facts tpde
  have code := facts.code
  rw [tpde] at code
  exact ⟨v,a,facts.entry,facts.lower,changes,facts.image,
    flow_to_native code⟩

/-- Composition for a particular certified lowering. The selected unit and
actual lowered graph are fixed by the input request, even when a caller
supplies separately validated snapshots. -/
theorem from_lowering (ok : replay r = .ok bs) (tpde : r.path = .direct)
    (entry : r.program.units[r.program.entry]? = some u)
    (lower : Lower.lowerWith r.program.pool r.depth u = .ok g)
    (scope : ∀ i, P i → Inputs g i)
    (preserved : ((IIR.machine r.program).onInputs P).Refines (atFlow P g)) :
    publishedText r.options.link bs = some bs ∧
    ((IIR.machine r.program).onInputs P).Refines (atHost P r.options u bs) := by
  obtain ⟨v,a,b,facts⟩ := replay_facts ok
  obtain ⟨_,rfl⟩ := noMiddle facts tpde
  have unitEq := Option.some.inj (facts.entry.symm.trans entry)
  subst v
  have graphEq := Except.ok.inj (facts.lower.symm.trans lower)
  subst a
  have code := facts.code
  rw [tpde] at code
  exact ⟨facts.image, preserved.trans (backend code scope).sound⟩

namespace Example

/-- Erased rows occur before, between and after retained definitions.
The source returns through the four-word control header. -/
def graph (mode : Flow.OverflowMode) : Flow.Graph :=
  { nodes := [
      { op := .const_unit, ty := 8 },
      { op := .const_int, ty := 22, data := 42 },
      { op := .const_unit, ty := 8 },
      Lower.binaryNode 0 none .int_add mode 22 (.arg 0) (.out 1),
      { op := .const_unit, ty := 8 },
      Lower.scalarExit 0 none 22 .ret_val (some (.out 3)) ]
    regions := [{kind := .fn_region, args := [.arg 0], results := [.out 3],
                 nodes := [0,1,2,3,4,5], stateIn := [0], stateOut := [0]}]
    argTypes := [some 22] }

def signature : IIR.IirUnit :=
  {body := [], root := 0, link := {callConv := .c_abi},
   params := [{slot := some 0, ty := {core := 22}}], retTy := {core := 22}}

def options (a : Arch) : Options := {link := {arch := a}}

def code : Arch → Hydrate.Bytes
  | .x86_64 => [0x48,0x89,0xf8,0x48,0x83,0xc0,0x2a,0xc3]
  | .aarch64 => TPDE.ArmRun.Example.plusBytes

set_option maxRecDepth 4096 in
theorem builds (a : Arch) :
    generate (options a) signature (graph .wrapping) .direct = .ok (code a) := by
  cases a with
  | x86_64 => rfl
  | aarch64 =>
    have checked : (forDirect (graph .wrapping)).bind
        (TPDE.certify (directCfg (options .aarch64) signature)) =
      some ({args := [.arg 0], defs := [.literal 1 42, .binary 3 .add (.arg 0) (.out 1)],
             result := .out 3}, TPDE.Examples.armCode) := rfl
    have valid : (graph .wrapping).valid = true := rfl
    have same : signature.symbol = (graph .wrapping).symbol := rfl
    have routeOk : route (options .aarch64) (graph .wrapping) = .tpde := rfl
    cases proj : forDirect (graph .wrapping) with
    | none => simp [proj] at checked
    | some body =>
      rw [proj, Option.bind_some] at checked
      simp only [generate, valid, same, beq_self_eq_true, ite_true, routeOk, proj, checked]
      rw [ite_eq_left (by decide)]
      rw [show (options .aarch64).link.arch = .aarch64 from rfl, code]
      exact TPDE.ArmRun.Example.plus_emitted

theorem all_words (a : Arch) :
    (atFlow (Inputs (graph .wrapping)) (graph .wrapping)).Refines
      (atHost (Inputs (graph .wrapping)) (options a) signature (code a)) :=
  flow_to_native (builds a)

theorem nonempty (a : Arch) (m : Memory) (x : Nat) :
    (atHost (Inputs (graph .wrapping)) (options a) signature (code a)).Starts
      {args := [.bits 64 (TPDE.word x)], mem := m} := by
  let i : Input := {args := [.bits 64 (TPDE.word x)], mem := m}
  have allowed : Inputs (graph .wrapping) i := by
    refine ⟨(graph .wrapping).regions[0], rfl, rfl, rfl, ?_⟩
    intro v hv
    have same := List.mem_singleton.mp hv
    exact ⟨TPDE.word x, Nat.mod_lt _ (by decide), same⟩
  obtain ⟨s, init⟩ := (completes (builds a) i allowed).1
  exact ⟨s, allowed, init⟩

set_option maxRecDepth 4096 in
theorem refuses_trapping (a : Arch) :
    generate (options a) signature (graph .checked_trap) .direct = .error .directProjection := by
  cases a <;> rfl

end Example
end Flurry.Neo.Pipeline.Projection
