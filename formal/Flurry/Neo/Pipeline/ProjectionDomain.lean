import Flurry.Neo.Pipeline.Projection

namespace Flurry.Neo.Pipeline.Projection
open TPDE

/-- Inspect inputs independently of projection, physical registers, and
the TPDE compiler. Heap contents and argument values are unrestricted
apart from the natural representation of each word. -/
def Words (n : Nat) (i : Input) : Prop :=
  i.env = [] ∧ i.args.length = n ∧ ∀ x ∈ i.args, ∃ w, w < 2^64 ∧ x = .bits 64 w

def Inputs (g : Flow.Graph) (i : Input) : Prop :=
  ∃ r, g.region? g.root = some r ∧ Words r.args.length i

def readWord : Value → Nat
  | .bits _ w => w
  | _ => 0

theorem arguments_of_words {b : Body} {i : Input} (input : Words b.args.length i) :
    ∃ args m, i = arguments b args m := by
  obtain ⟨env, arity, words⟩ := input
  let args := fun k : Nat => readWord (i.args[k]?.getD .unit)
  have same : i.args = actuals args b.args.zipIdx := by
    apply List.ext_getElem
    · simp [actuals, arity]
    · intro k hk hk'
      obtain ⟨w, bound, repr⟩ := words i.args[k] (List.getElem_mem hk)
      simp [actuals, args, List.getElem_zipIdx, List.getElem?_eq_getElem hk, repr,
        readWord, word, Nat.mod_eq_of_lt bound]
  refine ⟨args, i.mem, ?_⟩
  rw [arguments, ← same, ← env]

theorem accepts_words {g body : Flow.Graph} {cfg : Config} {b : Body} {p : Product}
    (projected : forDirect g = some body)
    (accepted : certify cfg body = some (b,p)) (i : Input) :
    Inputs g i ↔ Words b.args.length i := by
  obtain ⟨r, root, ports, _⟩ := (source projected (certified accepted).1).root
  simp [Inputs, root, ports]

theorem domain {g body : Flow.Graph} {cfg : Config} {b : Body} {p : Product} {P : Input → Prop}
    (projected : forDirect g = some body)
    (accepted : certify cfg body = some (b,p)) (scope : ∀ i, P i → Inputs g i) :
    Admits P b := by
  intro i hi
  exact arguments_of_words ((accepts_words projected accepted i).mp (scope i hi))

theorem warm {cfg : Config} {g : Flow.Graph} {b : Body} {p : Product}
    (accepted : certify cfg g = some (b,p)) : cfg.cc ≠ .cold := by
  have comp := (certified_flow accepted (fun _ => 0) Memory.empty).1
  intro cold
  cases hp : project g with
  | none => simp [compile, hp] at comp
  | some prog =>
    change (project g).bind (emitBody cfg g) = some p at comp
    rw [hp, Option.bind_some] at comp
    simp [emitBody, cold, guard] at comp
    cases comp

/-- The cold convention publishes no ordinary integer result ports. -/
def ReturnsWord (o : Driver.Options) (u : IIR.IirUnit) := (o.cc u).regs.gpRets ≠ []

theorem returning {o : Driver.Options} {u : IIR.IirUnit} {g : Flow.Graph}
    {b : Body} {p : Product} (accepted : certify (directCfg o u) g = some (b,p)) :
    ReturnsWord o u := by
  have ordinary := warm accepted
  unfold ReturnsWord
  unfold directCfg at ordinary
  revert ordinary
  cases o.link.arch <;> cases o.cc u <;> decide

theorem x86_convention {o : Driver.Options} {u : IIR.IirUnit}
    (x86 : o.link.arch = .x86_64) (normal : ReturnsWord o u) :
    o.cc u = .x86Fast ∨ o.cc u = .sysv64 := by
  unfold ReturnsWord Driver.Options.cc ABI.physicalConvention Driver.Options.platform at normal
  unfold Driver.Options.cc ABI.physicalConvention Driver.Options.platform
  rw [x86] at normal ⊢
  revert normal
  cases o.link.format <;> cases u.link.callConv <;> decide

end Flurry.Neo.Pipeline.Projection
