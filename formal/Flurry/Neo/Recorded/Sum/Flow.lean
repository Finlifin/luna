import Flurry.Neo.Recorded.Sum.Source

namespace Flurry.Neo.Recorded.Sum
open Machine Pipeline
open Witness (input output overflow)
set_option maxRecDepth 8192
set_option maxHeartbeats 2500000

def sym : Arch → Nat
  | .x86_64 => AMD64.source.symbol
  | .aarch64 => ARM64.source.symbol

def op := {Lower.Function.middle .add false with span := (70,5)}
def g (a : Arch) (post : Bool) : Flow.Graph :=
  {nodes := [{op := .const_unit,ty := 8,flags := {dead := post}},op,
              Lower.scalarExit 0 none 22 .ret_val (some (.out 1))]
   regions := [{kind := .fn_region,purity := 4,args := [.arg 0,.arg 1],
                results := [.out 1],nodes := if post then [1,2] else [0,1,2],
                stateIn := [0],stateOut := [0]}]
   argTypes := [some 22,some 22],epoch := if post then 11 else 0,symbol := sym a,
   physicalKey := (unit (sym a)).physicalKey.erased}

def rows : Arch → Bool → Flow.Columns.Image
  | .x86_64, false => AMD64.lowered
  | .x86_64, true => AMD64.optimized
  | .aarch64, false => ARM64.lowered
  | .aarch64, true => ARM64.optimized

theorem capture (a : Arch) (post : Bool) : Capture.graphOf (rows a post) = some (g a post) := by
  cases a <;> cases post <;> rfl

def seed (a : Arch) (post : Bool) (x y : Nat) (m : Memory) : Flow.State :=
  let s := Flow.start (g a post) (input x y m)
  if post then s else ((Flow.step (g a post) s).getD ([],s)).2

def consume (s : Flow.State) : Flow.State :=
  let a := s.active
  {s with active := {a with cursor := {a.cursor with pending := a.cursor.pending.tail},
                            tokens := a.tokens.advance op}}

def exec (s : Flow.State) (r : Except Fault Value) : Flow.Transition := do
  let z ← r
  return ([],s.publish 1 [z])

theorem calculated (a : Arch) (post : Bool) (x y : Nat) (m : Memory) :
    Flow.advance {} (g a post) (seed a post x y m) =
      exec (consume (seed a post x y m)) (Lower.checkedValue 64 (result x y)) := by
  have sem : Flow.evalPure op [.bits 64 x,.bits 64 y] = Lower.checkedValue 64 (result x y) :=
    Lower.packet_simulation .w64 .add false x y 0 (some 2) (.arg 0) (.arg 1)
  rw [← sem]
  cases post <;> rfl

theorem flow_returns (a : Arch) (post : Bool) (x y : Nat) (m : Memory) :
    (Flow.machine (g a post)).Returns (input x y m) (Lower.Function.outcome m (result x y)) := by
  let s := seed a post x y m
  let cpu := Flow.machine (g a post)
  have valid : (g a post).valid = true := by cases post <;> rfl
  have pre : cpu.Reaches (input x y m) [] s := by
    refine ⟨_,⟨valid,rfl⟩,?_⟩
    cases post
    · exact .single rfl
    · exact .nil _
  have current : s.current.getD (g a post) = g a post := by cases post <;> rfl
  have compute : Flow.advance {} (g a post) s =
      exec (consume s) (Lower.checkedValue 64 (result x y)) := calculated a post x y m
  obtain ⟨u,start,path⟩ := pre
  cases h : result x y with
  | none =>
    let v := {s with halted := some (Exit.trapped .overflow)}
    have fail : cpu.step s [] v := by
      change Flow.stepWith {} (g a post) s = _
      rw [Flow.stepWith,current,compute,h]
      cases post <;> rfl
    exact ⟨v,⟨u,start,path.join (.single fail)⟩,by cases post <;> rfl⟩
  | some z =>
    let t := {(consume s).publish 1 [.bits 64 z] with tick := s.tick + 1}
    let v := ((Flow.step (g a post) t).getD ([],t)).2
    have add : cpu.step s [] t := by
      change Flow.stepWith {} (g a post) s = _
      rw [Flow.stepWith,current,compute,h]
      cases post <;> rfl
    have ret : cpu.step t [] v := by cases post <;> rfl
    exact ⟨v,⟨u,start,path.join (.next add (.single ret))⟩,by cases post <;> rfl⟩

end Flurry.Neo.Recorded.Sum
