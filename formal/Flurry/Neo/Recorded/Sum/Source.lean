import Flurry.Neo.Recorded.Proof
import Flurry.Neo.Recorded.Sum.AMD64
import Flurry.Neo.Recorded.Sum.ARM64
import Flurry.Neo.Recorded.SumDarwin.ARM64

namespace Flurry.Neo.Recorded.Sum
open Machine
open Witness (input output overflow InRange)
set_option maxRecDepth 8192
set_option maxHeartbeats 2500000

def localInst (n : Nat) : IIR.Inst := {op := .local, data := n, ty := {core := 22}}
def bin : IIR.Inst := {op := .int_binary, inputs := [0,1], aux := [64,0], ty := {core := 22}}
def block : IIR.Inst := {op := .block, inputs := [2], aux := [1,26], ty := {core := 22}}
def unit (symbol : Nat) :=
  {ARM64.source with symbol, body := [localInst 0,localInst 1,bin,block]}

theorem extracted : ARM64.source = unit ARM64.source.symbol := rfl

def pg (symbol : Nat) : IIR.Program := {units := [unit symbol],entry := 0}

theorem common :
    AMD64.raw = ARM64.raw ∧ ARM64.raw = SumDarwin.ARM64.raw ∧
    AMD64.source = unit AMD64.source.symbol ∧ SumDarwin.ARM64.source = ARM64.source ∧
    AMD64.lowered = {ARM64.lowered with symbol := AMD64.source.symbol} ∧ SumDarwin.ARM64.lowered = ARM64.lowered ∧
    AMD64.optimized = {ARM64.optimized with symbol := AMD64.source.symbol} ∧ SumDarwin.ARM64.optimized = ARM64.optimized ∧
    SumDarwin.ARM64.path = ARM64.path ∧ SumDarwin.ARM64.code = ARM64.code ∧
    IIR.checkProgram (pg ARM64.source.symbol) = true ∧
    IIR.checkProgram (pg AMD64.source.symbol) = true := by
  exact ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl⟩

def ready (symbol : Nat) (x y : Nat) (m : Memory) : IIR.State :=
  {IIR.initial (pg symbol) (input x y m) with
    ctrl := .apply 2 bin [.bits 64 x,.bits 64 y]
    stack := [.collect 3 block [] []]}

def result (x y : Nat) := IIR.Scalar.binary 64 64 false x y

def applyResult (t : IIR.State) (v : Option Nat) : IIR.StepM := do
  let n ← IIR.need .overflow v
  IIR.give t (.bits 64 n)

theorem applied (symbol : Nat) (x y : Nat) (m : Memory) :
    IIR.transition (pg symbol) (ready symbol x y m) = applyResult (ready symbol x y m) (result x y) := by
  have selected : IIR.need .invalidIR
      ((pg symbol).units[(ready symbol x y m).act.unitIndex]?) = .ok (unit symbol) := rfl
  have control : (ready symbol x y m).ctrl = .apply 2 bin [.bits 64 x,.bits 64 y] := rfl
  have ty : IIR.inputType (unit symbol) bin 0 = .ok {core := 22} := rfl
  have kind : IIR.need .badType ((pg symbol).pool.kind? {core := 22}) =
      .ok (.integer false 64) := rfl
  have code : bin.a 0 = 64 := rfl
  have bind_ok {α : Type} (v : α) (f : α → IIR.StepM) :
      ((Except.ok v : Except Fault α) >>= f) = f v := rfl
  simp only [IIR.transition,selected,bind_ok,control]
  have binary (p : IIR.Program) (st : IIR.State) (u : IIR.IirUnit) (vs : List Value) :
      IIR.applyInst p st u 2 bin vs = IIR.evalBinary p st u bin vs := rfl
  rw [binary]
  simp only [IIR.evalBinary,ty,kind,code,bind_ok]
  rfl

theorem tail (symbol x y : Nat) (m : Memory) :
    (IIR.machine (pg symbol)).Complete (ready symbol x y m)
      (Lower.Function.outcome m (result x y)) := by
  let cpu := IIR.machine (pg symbol)
  let t := ready symbol x y m
  have calculated := applied symbol x y m
  cases h : result x y with
  | none =>
    let v := {t with ctrl := IIR.Control.halt (.trapped .overflow)}
    have failed : cpu.step t [] v := by
      change IIR.next? (pg symbol) (ready symbol x y m) = _
      unfold IIR.next?
      rw [calculated,h]
      rfl
    exact ⟨v,.single failed,rfl,rfl⟩
  | some z =>
    let val := Value.bits 64 z
    let a := {t with ctrl := IIR.Control.send (.normal val)}
    let b := {a with ctrl := IIR.Control.apply 3 block [val],stack := []}
    let c := {b with ctrl := IIR.Control.send (.normal val)}
    let d := {c.setAct {unitIndex := 0} with ctrl := IIR.Control.halt (.returned val)}
    have add : cpu.step t [] a := by
      change IIR.next? (pg symbol) (ready symbol x y m) = _
      unfold IIR.next?
      rw [calculated,h]
      rfl
    have collect : cpu.step a [] b := rfl
    have finish : cpu.step b [] c := rfl
    have exit : cpu.step c [] d := rfl
    exact ⟨d,.next add (.next collect (.next finish (.single exit))),rfl,rfl⟩

theorem prepared (symbol x y : Nat) (m : Memory) :
    (IIR.machine (pg symbol)).Path (IIR.initial (pg symbol) (input x y m)) [] (ready symbol x y m) := by
  let s := IIR.initial (pg symbol) (input x y m)
  have pre : (IIR.machine (pg symbol)).Path s [] (ready symbol x y m) := by
    let k : IIR.Frame := .collect 3 block [] []
    let l : IIR.Frame := .collect 2 bin [] [1]
    let r : IIR.Frame := .collect 2 bin [.bits 64 x] []
    let s₁ := {s with ctrl := .eval 2, stack := [k]}
    let s₂ := {s with ctrl := .eval 0, stack := [l,k]}
    let s₃ := {s₂ with ctrl := .apply 0 (localInst 0) []}
    let s₄ := {s₂ with ctrl := .send (.normal (.bits 64 x))}
    let s₅ := {s with ctrl := .eval 1, stack := [r,k]}
    let s₆ := {s₅ with ctrl := .apply 1 (localInst 1) []}
    let s₇ := {s₅ with ctrl := .send (.normal (.bits 64 y))}
    let cpu := IIR.machine (pg symbol)
    have a : cpu.step s [] s₁ := rfl
    have b : cpu.step s₁ [] s₂ := rfl
    have c : cpu.step s₂ [] s₃ := rfl
    have d : cpu.step s₃ [] s₄ := rfl
    have e : cpu.step s₄ [] s₅ := rfl
    have f : cpu.step s₅ [] s₆ := rfl
    have g : cpu.step s₆ [] s₇ := rfl
    have h : cpu.step s₇ [] (ready symbol x y m) := rfl
    exact .next a (.next b (.next c (.next d (.next e (.next f (.next g (.single h)))))))
  exact pre

theorem source_returns (symbol : Nat) (x y : Nat) (m : Memory) :
    (IIR.machine (pg symbol)).Returns (input x y m) (Lower.Function.outcome m (result x y)) := by
  let s := IIR.initial (pg symbol) (input x y m)
  have pre := prepared symbol x y m
  obtain ⟨t,path,fin⟩ := tail symbol x y m
  have trace : (Lower.Function.outcome m (result x y)).trace = [] := by cases result x y <;> rfl
  rw [trace] at path
  refine ⟨t,⟨s,rfl,?_⟩,fin⟩
  rw [trace]
  exact pre.join path

theorem equation (x y : Nat) (hx : x < 2^64) (hy : y < 2^64) :
    result x y = if x+y < 2^64 then some (x+y) else none := by
  have op := Lower.arithmetic .w64 .add false x y
  change result x y =
    (if x % 2^64 + y % 2^64 < 2^64 then some (x % 2^64 + y % 2^64) else none) at op
  simpa only [Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy] using op

end Flurry.Neo.Recorded.Sum
