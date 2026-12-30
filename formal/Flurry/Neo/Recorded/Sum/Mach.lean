import Flurry.Neo.Recorded.Sum.Proof

namespace Flurry.Neo.Recorded.Sum
open Pipeline Machine
open Witness (input output overflow)
set_option maxRecDepth 8192
set_option maxHeartbeats 2500000

inductive Stage where
  | selection | allocation | elision

def row : Arch → Stage → RecordedMach.Row
  | .x86_64,.selection => (false,AMD64.mach0)
  | .x86_64,.allocation => (true,AMD64.mach1)
  | .x86_64,.elision => (true,AMD64.mach2)
  | .aarch64,.selection => (false,ARM64.mach0)
  | .aarch64,.allocation => (true,ARM64.mach1)
  | .aarch64,.elision => (true,ARM64.mach2)

def body (a : Arch) (k : Stage) :=
  (RecordedMach.decoder (row a k).1 (row a k).2).get (by cases a <;> cases k <;> decide)

def argState (x y : Nat) (m : Memory) : Mach.State :=
  {mem := m,args := [.bits 64 x,.bits 64 y]}

def before : Stage → Nat
  | .elision => 2
  | _ => 4

def replay (f : Mach.Func) (n : Nat) (s : Mach.State) :=
  Mach.replay (fun _ => none) f n s

def atAdd (a : Arch) (k : Stage) (x y : Nat) (m : Memory) :=
  ((replay (body a k) (before k) (argState x y m)).getD ([],argState x y m)).2

def instruction (a : Arch) (k : Stage) :=
  ((body a k).blocks[0]?.bind fun b => b.insts[before k]?).get
    (by cases a <;> cases k <;> decide)

def args (a : Arch) (k : Stage) (x y : Nat) :=
  let l := if k matches .elision then x % 2^64 else x % 2^64 % 2^64
  let r := if k matches .elision then y % 2^64 else y % 2^64 % 2^64
  match a with
  | .x86_64 => [l,r,64,0]
  | .aarch64 => [l,r,1]

def dest : Stage → Nat
  | .selection => 4
  | _ => 0

theorem columns (a : Arch) (k : Stage) (x y : Nat) (m : Memory) :
    let s := atAdd a k x y m
    let i := instruction a k
    Mach.init (body a k) (input x y m) = some (argState x y m) ∧
    replay (body a k) (before k) (argState x y m) = some ([],s) ∧
    Mach.fetch (body a k) s = some i ∧ s.exit = none ∧ s.frame = [] ∧ s.mem = m ∧
    i.defs = [dest k] ∧ i.inputs.mapM (Mach.readInput (body a k) s.regs) = some (args a k x y) := by
  cases a <;> cases k <;> exact ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl⟩

def resultWord (x y : Nat) : Except Fault Nat :=
  if x+y < 2^64 then .ok (x+y) else .error .overflow

theorem checked (x y : Nat) (hx : x < 2^64) (hy : y < 2^64) :
    Mach.checkedResult .add 64 x y false = resultWord x y := by
  simp [Mach.checkedResult,Mach.CheckOp.compute,Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy,
    Mach.word,resultWord]
  split <;> simp_all
  · rename_i h
    rw [ite_eq_left (by omega),Int.emod_eq_of_lt h.1 h.2]
    congr 1
  · omega

def exceptional (op : Mach.Opcode) (xs : List Nat) : Option Nat :=
  match Mach.exceptionalALU op xs with
  | some (.ok v) => some (Mach.registerResult op xs v)
  | some (.error _) => none
  | none => Mach.evalVector op xs

theorem pure_x86 (x y w sign : Nat) :
    Mach.evalPure (.x86 .add_checked) [x,y,w,sign] = exceptional (.x86 .add_checked) [x,y,w,sign] := rfl

theorem pure_arm (x y c : Nat) :
    Mach.evalPure (.arm .adds_checked) [x,y,c] = exceptional (.arm .adds_checked) [x,y,c] := rfl

theorem alu (a : Arch) (k : Stage) (x y : Nat) (hx : x < 2^64) (hy : y < 2^64) :
    Mach.exceptionalALU (instruction a k).op (args a k x y) = some (resultWord x y) ∧
    Mach.evalPure (instruction a k).op (args a k x y) = (resultWord x y).toOption := by
  have opcode : (instruction a k).op =
      (match a with | .x86_64 => Mach.Opcode.x86 .add_checked | .aarch64 => .arm .adds_checked) := by
    cases a <;> cases k <;> rfl
  have values : args a k x y = (match a with
      | .x86_64 => [x,y,64,0] | .aarch64 => [x,y,1]) := by
    cases a <;> cases k <;> simp [args,Nat.mod_eq_of_lt hx,Nat.mod_eq_of_lt hy]
  have raw : Mach.exceptionalALU (instruction a k).op (args a k x y) =
      some (resultWord x y) := by
    rw [opcode,values]
    cases a <;> exact congrArg some (checked x y hx hy)
  have pure : Mach.evalPure (instruction a k).op (args a k x y) =
      exceptional (instruction a k).op (args a k x y) := by
    rw [opcode,values]
    cases a
    · exact pure_x86 _ _ _ _
    · exact pure_arm _ _ _
  refine ⟨raw,?_⟩
  rw [pure,exceptional,raw,opcode,values]
  cases resultWord x y <;> cases a <;> rfl

def next (a : Arch) (k : Stage) (s : Mach.State) (z : Nat) :=
  Mach.pureNext s (instruction a k) (Mach.writeReg s.regs (dest k) z)

def stopped (a : Arch) (k : Stage) (s : Mach.State) (z : Nat) :=
  let t := next a k s z
  ((replay (body a k) (if k matches .elision then 1 else 2) t).getD ([],t)).2

theorem finish (a : Arch) (k : Stage) (x y z : Nat) (m : Memory) (hz : z < 2^64) :
    let s := atAdd a k x y m
    let v := stopped a k s z
    (Mach.machine (body a k)).Path (next a k s z) [] v ∧
      (Mach.machine (body a k)).final v (.returned (.bits 64 z)) m := by
  intro s v
  constructor
  · apply Mach.replay_sound (n := if k matches .elision then 1 else 2)
    cases a <;> cases k <;> rfl
  · constructor
    · cases k with
      | elision =>
        cases a <;> change some (Exit.returned (.bits 64 (z % 2^64))) = _ <;>
          rw [Nat.mod_eq_of_lt hz]
      | selection | allocation =>
        cases a <;> change some (Exit.returned (.bits 64 (z % 2^64 % 2^64))) = _ <;>
          simp only [Nat.mod_eq_of_lt hz]
    · cases a <;> cases k <;> exact Mach.Release.nil m

theorem mach_returns (a : Arch) (k : Stage) (x y : Nat) (m : Memory)
    (hx : x < 2^64) (hy : y < 2^64) :
    (Mach.machine (body a k)).Returns (input x y m) (answer x y m) := by
  let f := body a k
  let s := atAdd a k x y m
  let i := instruction a k
  obtain ⟨init,pre,fetch,live,frame,mem,defs,values⟩ := columns a k x y m
  obtain ⟨fault,eval⟩ := alu a k x y hx hy
  have path : (Mach.machine f).Path (argState x y m) [] s := Mach.replay_sound pre
  have pureOp : Mach.runPure f i s.regs =
      (resultWord x y).toOption.map (Mach.writeReg s.regs (dest k)) := by
    simp only [Mach.runPure,f,i,s,defs,values,Option.bind_eq_bind,Option.bind_some,eval]
    cases resultWord x y <;> rfl
  rw [answer,equation x y hx hy]
  by_cases fit : x+y < 2^64
  · rw [ite_eq_left fit]
    rw [resultWord,ite_eq_left fit] at pureOp
    have add : (Mach.machine f).step s [] (next a k s (x+y)) :=
      Mach.step_pure (i := i) live fetch pureOp
    obtain ⟨post,done⟩ := finish a k x y (x+y) m fit
    exact ⟨_,⟨_,init,path.join (.next add post)⟩,done⟩
  · rw [ite_eq_right fit]
    rw [resultWord,ite_eq_right fit] at pureOp fault
    have fail : Mach.runPure f i s.regs = none := pureOp
    have trap : (Mach.machine f).step s [] (s.finish (.trapped .overflow)) := by
      refine ⟨live,i,fetch,?_⟩
      have fence : Mach.fenceEvent i = none := by cases a <;> cases k <;> rfl
      have atomic : Mach.decodeAtomic s i = none := by cases a <;> cases k <;> rfl
      have load : Mach.memOp i.op = none := by cases a <;> cases k <;> rfl
      have call : Mach.invocation s i = none := by cases a <;> cases k <;> rfl
      unfold Mach.execute
      rw [fail]
      change i.inputs.mapM (Mach.readInput f s.regs) = _ at values
      change Mach.exceptionalALU i.op _ = _ at fault
      simp only [fence,atomic,load,call,values,Option.bind_eq_bind,Option.bind_some,fault]
      rfl
    refine ⟨_,⟨_,init,path.join (.single trap)⟩,rfl,?_⟩
    change Mach.Release (.trapped .overflow) (atAdd a k x y m).frame (atAdd a k x y m).mem m
    rw [frame,mem]
    exact .nil _

theorem all_snapshots (a : Arch) (r : RecordedMach.Row)
    (member : r ∈ RecordedMach.stages (path a)) :
    ∃ f, RecordedMach.decoder r.1 r.2 = some f ∧
      ∀ x y m, x < 2^64 → y < 2^64 →
        (Mach.machine f).Returns (input x y m) (answer x y m) := by
  have existsRow : ∃ k, r = row a k := by
    cases a <;>
      simp only [RecordedMach.stages,path,AMD64.path,ARM64.path,RecordedMach.outputs,
        Bool.false_or,Bool.true_or,List.mem_cons,List.not_mem_nil,or_false] at member <;>
      simp only [or_self,or_self_left] at member <;>
      rcases member with rfl | rfl | rfl
    all_goals first | exact ⟨.selection,rfl⟩ | exact ⟨.allocation,rfl⟩ | exact ⟨.elision,rfl⟩
  obtain ⟨k,rfl⟩ := existsRow
  exact ⟨body a k,by cases a <;> cases k <;> rfl,mach_returns a k⟩

end Flurry.Neo.Recorded.Sum
