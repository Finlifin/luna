import Flurry.Neo.Select.Fused
import Flurry.Neo.Flow.Verify
import Flurry.Neo.Select.Path
import Flurry.Neo.Mach.WellFormed

/-! A value used both by multiplication and again after the destructive
x86 operation. Both the intermediate and final result are outputs, so
using only a fused MADD would be wrong for this graph. -/
namespace Flurry.Neo.Select.Example

def product : Capture := ⟨.mul, .arg 0, .arg 1, false⟩
def sum : Capture := ⟨.add, .out 0, .arg 0, false⟩

def graph : Flow.Graph :=
  { nodes := [product.node, sum.node]
    regions := [{ kind := .fn_region, nodes := [0,1], args := [.arg 0, .arg 1],
                  results := [.out 0, .out 1] }]
    argTypes := [some 22, some 22] }

theorem valid : graph.valid = true := by decide

def env (args : Nat → Nat) : Flow.Env :=
  let e := Flow.Env.bind (fun _ => none) (.arg 0) (.bits 64 (args 0 % modulus))
  Flow.Env.bind e (.arg 1) (.bits 64 (args 1 % modulus))

def regs (args : Nat → Nat) : Mach.RegFile :=
  let r := Mach.writeReg (fun _ => none) (loc (.arg 0)) (args 0 % modulus)
  Mach.writeReg r (loc (.arg 1)) (args 1 % modulus)

theorem agree_inputs (args : Nat → Nat) : Agree (env args) (regs args) := by
  have empty : Agree (fun _ => none) (fun _ => none) := by
    intro _ _ h
    contradiction
  exact (empty.write (.arg 0) _ (Nat.mod_lt (args 0) (by decide))).write (.arg 1) _
    (Nat.mod_lt (args 1) (by decide))

def mulValue (args : Nat → Nat) := ((args 0 % modulus) * (args 1 % modulus)) % modulus
def addValue (args : Nat → Nat) := (mulValue args + args 0 % modulus) % modulus

def mid (args : Nat → Nat) : Flow.Env :=
  Flow.Env.bind (env args) (.out 0) (.bits 64 (mulValue args))

def result (args : Nat → Nat) : Flow.Env :=
  Flow.Env.bind (mid args) (.out 1) (.bits 64 (addValue args))

theorem source (args : Nat → Nat) :
    Executes graph [0,1] (env args) (result args) := by
  refine Executes.cons (n := product.node) (c := product)
    (a := args 0 % modulus) (b := args 1 % modulus) (z := mulValue args)
    rfl product.roundtrip rfl rfl ?_ ?_
  · change some ((((args 0 % modulus) % modulus) * ((args 1 % modulus) % modulus)) %
        modulus) = some (mulValue args)
    rw [Nat.mod_mod, Nat.mod_mod] <;> rfl
  · refine Executes.cons (n := sum.node) (c := sum)
      (a := mulValue args) (b := args 0 % modulus) (z := addValue args)
      rfl sum.roundtrip rfl rfl ?_ (.nil _)
    change some (((mulValue args % modulus) + (args 0 % modulus) % modulus) % modulus) =
      some (addValue args)
    simp only [addValue, mulValue, Nat.mod_mod]

theorem both_hosts (args : Nat → Nat) (arch : Arch) (f : Mach.Func) :
    ∃ code r', select arch graph [0,1] = some code ∧
      execute f code (regs args) = some r' ∧
      r' (loc (.arg 0)) = some (args 0 % modulus) ∧
      r' (loc (.out 0)) = some (mulValue args) ∧
      r' (loc (.out 1)) = some (addValue args) := by
  obtain ⟨code, r', hcode, run, h⟩ := select_correct arch f (source args) (agree_inputs args)
  exact ⟨code, r', hcode, run, (h (.arg 0) _ rfl).1,
    (h (.out 0) _ rfl).1, (h (.out 1) _ rfl).1⟩

theorem arithmetic_overflow : addValue (fun i => if i = 0 then modulus - 1 else 2) =
    modulus - 3 := rfl

theorem reject_checked (a : Arch) :
    let n : Flow.Node :=
      { op := .int_binary, ty := 22,
        packet := some { inputs := [.arg 0,.arg 1], aux := [0,0], outputs := [22] } }
    select a { nodes := [n] } [0] = none := by
  rfl

theorem reject_state_input :
    capture
      { op := .int_binary, ty := 22, packet := some
          { inputs := [.arg 0,.arg 1], aux := [0,1], outputs := [22], stateIn := [1] } } = none :=
  rfl

def code (arch : Arch) := emit arch 0 product ++ emit arch 1 sum

theorem selected (arch : Arch) : select arch graph [0,1] = some (code arch) := by
  cases arch <;> rfl

/-- A block prefix at the entry, before the return is selected. -/
def target (arch : Arch) : Mach.Func :=
  { arch := match arch with | .x86_64 => .x86_64 | .aarch64 => .aarch64
    classes := List.replicate 6 .gpr64
    blocks := [{ params := [loc (.arg 0), loc (.arg 1)], insts := code arch }] }

theorem shape (arch : Arch) : (target arch).checkShape = true := by
  cases arch <;> decide

def input (args : Nat → Nat) (m : Memory) : Input :=
  { mem := m, args := [.bits 64 (args 0 % modulus), .bits 64 (args 1 % modulus)] }

def entry (args : Nat → Nat) (m : Memory) : Mach.State :=
  let init : Mach.State := { mem := m, args := (input args m).args }
  let first := init.bindReg (loc (.arg 0)) (args 0 % modulus)
  first.bindReg (loc (.arg 1)) (args 1 % modulus)

theorem initialized (arch : Arch) (args : Nat → Nat) (m : Memory) :
    Mach.init (target arch) (input args m) = some (entry args m) := by
  have h0 : Mach.bitsOf (.bits 64 (args 0 % modulus)) = some (args 0 % modulus) := by
    exact congrArg some (Nat.mod_mod _ _)
  have h1 : Mach.bitsOf (.bits 64 (args 1 % modulus)) = some (args 1 % modulus) := by
    exact congrArg some (Nat.mod_mod _ _)
  let s : Mach.State := { mem := m, args := (input args m).args }
  change Mach.State.bindArgs s [loc (.arg 0),loc (.arg 1)] (input args m).args = _
  simp [input, Mach.State.bindArgs, h0, h1, entry, s, Mach.originOf]

theorem region (arch : Arch) (args : Nat → Nat) (m : Memory) :
    ∃ s t, (Flow.machine graph).Reaches (input args m) [] s ∧
      (Mach.machine (target arch)).Reaches (input args m) [] t ∧
      s.mem = t.mem ∧ t.regs (loc (.out 0)) = some (mulValue args) ∧
      t.regs (loc (.out 1)) = some (addValue args) := by
  have here : At (Flow.start graph (input args m)) graph 0 ([0,1] ++ []) (env args) :=
    ⟨rfl,rfl,rfl,rfl,rfl⟩
  have localNodes : Local graph 0 [0,1] := by
    intro i hi n hn
    simp at hi
    rcases hi with rfl | rfl
    · change some product.node = some n at hn
      cases hn
      rfl
    · change some sum.node = some n at hn
      cases hn
      rfl
  have installed : Installed (target arch) (entry args m) (code arch) := by
    intro k i lookup
    change (code arch)[0+k]? = _
    rw [Nat.zero_add]
    exact lookup
  obtain ⟨s,t,fp,_,mp,outputs,mem,_⟩ :=
    both_paths {} arch (target arch) (src := Flow.start graph (input args m))
      (dst := entry args m) (suffix := []) (source args) localNodes here
      (agree_inputs args) rfl rfl (selected arch) installed
  exact ⟨s,t, ⟨_,⟨valid,rfl⟩,fp⟩, ⟨_,initialized arch args m,mp⟩, mem,
    (outputs (.out 0) _ rfl).1, (outputs (.out 1) _ rfl).1⟩

end Flurry.Neo.Select.Example
