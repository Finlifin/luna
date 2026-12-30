import Flurry.Neo.Mach.Atomic

namespace Flurry.Neo.Mach

def init (f : Func) (input : Input) : Option State := do
  let entry ← f.blocks[f.entry]?
  let (frame, mem) ← makeFrame f.slots input.mem
  let args := input.args ++ input.env
  let s : State := { block := f.entry, mem, frame, args }
  if entry.params.isEmpty then return s
  else s.bindArgs entry.params args

/-- A rejected packet or unsupported instruction has no successor.
    Runtime traps make an explicit transition into a terminal state. -/
def execute (host : Host) (f : Func) (s : State) (i : Inst) : Option (Trace × State) := do
  if let some r := runPure f i s.regs then return ([], pureNext s i r)
  if let some e := fenceEvent i then return ([e], s.advance)
  if let some a := decodeAtomic s i then return ← atomicStep s i a
  if let some op := memOp i.op then
    match accessStep s i op with
    | some t => return ([], t)
    | none => return ([], s.finish (.trapped .invalidMemory))
  if let some call := invocation s i then return ← invoke host s i call
  let xs ← i.inputs.mapM (readInput f s.regs)
  if let some (.error e) := exceptionalALU i.op xs then
    return ([], s.finish (.trapped e))
  return ([], ← controlStep f s i xs)

def machineWith (host : Host) (f : Func) : Machine State where
  initial input s := init f input = some s
  step s tr t := s.exit = none ∧
    ∃ i, fetch f s = some i ∧ execute host f s i = some (tr, t)
  final s x m := s.exit = some x ∧ Release x s.frame s.mem m

def machine (f : Func) : Machine State := machineWith (fun _ => none) f

theorem step_pure {f : Func} {s : State} {i : Inst} {r : RegFile}
    (hs : s.exit = none) (hfetch : fetch f s = some i) (hp : runPure f i s.regs = some r) :
    (machine f).step s [] (pureNext s i r) := by
  refine ⟨hs, i, hfetch, ?_⟩
  unfold execute
  rw [hp]
  rfl

theorem deterministic {host : Host} {f : Func} {s t u : State} {a b : Trace}
    (h : (machineWith host f).step s a t) (k : (machineWith host f).step s b u) :
    a = b ∧ t = u := by
  obtain ⟨_, i, hi, hstep⟩ := h
  obtain ⟨_, j, hj, kstep⟩ := k
  have eq := Option.some.inj (hi.symm.trans hj)
  subst j
  exact Prod.mk.inj (Option.some.inj (hstep.symm.trans kstep))

theorem final_no_step {host : Host} {f : Func} {s t : State} {x : Exit} {m : Memory}
    (done : (machineWith host f).final s x m) (a : Trace) :
    ¬(machineWith host f).step s a t := by
  intro h
  have impossible := done.1.symm.trans h.1
  contradiction

theorem step_pure_frame {f : Func} {s : State} {i : Inst} {r : RegFile} {v : Nat}
    (hp : runPure f i s.regs = some r) (fresh : v ∉ i.defs) :
    (pureNext s i r).regs v = s.regs v ∧ (pureNext s i r).origins v = s.origins v ∧
    (pureNext s i r).mem = s.mem := by
  exact ⟨runPure_frame hp fresh, by simp [pureNext, fresh], rfl⟩

theorem step_pure_inversion {host : Host} {f : Func} {s t : State} {i : Inst}
    {r : RegFile} {a : Trace} (hfetch : fetch f s = some i)
    (hp : runPure f i s.regs = some r) (step : (machineWith host f).step s a t) :
    a = [] ∧ t = pureNext s i r := by
  apply deterministic step
  refine ⟨step.1, i, hfetch, ?_⟩
  unfold execute
  rw [hp]
  rfl

end Flurry.Neo.Mach
