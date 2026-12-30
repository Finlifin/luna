import Flurry.Neo.Select.Proof
import Flurry.Neo.Flow.Machine
import Flurry.Neo.Mach.Machine
import Flurry.Neo.Pipeline.Behavior

/-! Lifting the pure fragment to a silent region prefix. The continuation,
outer callers, stack slots, memory and control tokens may all be nonempty. -/
namespace Flurry.Neo.Select

def Local (g : Flow.Graph) (rid : Nat) (ids : List Nat) : Prop :=
  ∀ i ∈ ids, ∀ n, g.node? i = some n → n.region = rid

structure At (s : Flow.State) (g : Flow.Graph) (rid : Nat)
    (pending : List Nat) (e : Flow.Env) : Prop where
  active : s.halted = none
  graph : s.current.getD g = g
  region : s.active.cursor.rid = rid
  work : s.active.cursor.pending = pending
  values : s.active.cursor.env = e

def nextFlow (s : Flow.State) (todo : List Nat) (i z : Nat) : Flow.State :=
  let c := { s.active.cursor with pending := todo }
  let t := { s with active := { s.active with cursor := c } }
  { t.publish i [.bits 64 z] with tick := s.tick + 1 }

theorem no_tokens (g : Flow.Graph) (t : Flow.Tokens)
    {n : Flow.Node} {c : Capture} (h : capture n = some c) :
    n.linear g = true ∧ t.advance n = t := by
  obtain ⟨op,_,_,_,_,si,so,_,_,_⟩ := capture_valid h
  constructor
  · simp [Flow.Node.linear, Flow.Node.preserves, op, Flow.Graph.validChains, si, so]
  · funext k
    simp [Flow.Tokens.advance, si]

theorem advance_flow (sv : Flow.Services) {g : Flow.Graph} {s : Flow.State}
    {rid i : Nat} {todo : List Nat} {e : Flow.Env}
    {n : Flow.Node} {c : Capture} {a b z : Nat}
    (atNode : At s g rid (i :: todo) e)
    (lookup : g.node? i = some n) (region : n.region = rid)
    (decoded : capture n = some c)
    (left : e c.x = some (.bits 64 a)) (right : e c.y = some (.bits 64 b))
    (value : Flow.evalInt c.op.flow c.mode 64 false a b = some z) :
    (Flow.machineWith sv g).step s [] (nextFlow s todo i z) ∧
    At (nextFlow s todo i z) g rid todo (Flow.Env.bind e (.out i) (.bits 64 z)) := by
  obtain ⟨op,_,inputs,_,_,_,_,_,_,alive⟩ := capture_valid decoded
  obtain ⟨linear, tokens⟩ := no_tokens g s.active.tokens decoded
  have read : s.active.cursor.env.read n.inputs = some [.bits 64 a, .bits 64 b] := by
    simp [atNode.values, Flow.Env.read, inputs, left, right]
  have dispatch (state : Flow.State) :
      state.dispatch sv g i n [.bits 64 a, .bits 64 b] =
        .ok ([],state.publish i [.bits 64 z]) := by
    unfold Flow.State.dispatch
    rw [op]
    change (do
      let v ← Flow.evalPure n [.bits 64 a,.bits 64 b]
      pure ([],state.publish i [v])) = _
    rw [eval_node decoded value] <;> rfl
  constructor
  · change Flow.stepWith sv g s = _
    simp [Flow.stepWith, atNode.active, atNode.graph, Flow.advance, atNode.work, lookup,
      alive, region, atNode.region, linear, read, tokens, dispatch, nextFlow]
  · refine ⟨atNode.active, atNode.graph, atNode.region, rfl, ?_⟩
    change Flow.Env.bind s.active.cursor.env (.out i) (.bits 64 z) = _
    rw [atNode.values]

theorem Executes.path (sv : Flow.Services) {g : Flow.Graph}
    {rid : Nat} {ids suffix : List Nat} {e out : Flow.Env} {s : Flow.State}
    (exec : Executes g ids e out) (locality : Local g rid ids)
    (here : At s g rid (ids ++ suffix) e) :
    ∃ t, (Flow.machineWith sv g).Path s [] t ∧ At t g rid suffix out ∧
      t.tick = s.tick + ids.length ∧ t.mem = s.mem ∧ t.active.tokens = s.active.tokens ∧
      t.active.slots = s.active.slots ∧ t.callers = s.callers ∧ t.active.stack = s.active.stack := by
  induction exec generalizing s with
  | nil => exact ⟨s, .nil _, here, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | @cons i rest e out n c a b z lookup decoded left right value _ ih =>
    obtain ⟨step, afterStep⟩ := advance_flow sv (todo := rest ++ suffix) here lookup
      (locality i (by simp) n lookup) decoded left right value
    have restLocal : Local g rid rest :=
      fun k hk => locality k (List.mem_cons_of_mem i hk)
    obtain ⟨t,path,atEnd,time,mem,tokens,slots,callers,stack⟩ := ih restLocal afterStep
    refine ⟨t, Machine.Path.next step path, atEnd, ?_, mem, tokens, slots, callers, stack⟩
    change t.tick = s.tick + 1 + rest.length at time
    rw [List.length_cons]
    omega

/-- State reconstruction includes the flags invalidation and provenance
tracking performed by Mach.pureNext. Fetch, branches and terminators are
outside this straight-line block rule. -/
def runBody (f : Mach.Func) : List Mach.Inst → Mach.State → Option Mach.State
  | [], s => some s
  | i :: rest, s => do
    let r ← Mach.runPure f i s.regs
    runBody f rest (Mach.pureNext s i r)

theorem commit_body (f : Mach.Func) (code : List Mach.Inst) (s : Mach.State)
    {r : Mach.RegFile} (exec : execute f code s.regs = some r) :
    ∃ t, runBody f code s = some t ∧ t.regs = r ∧ t.mem = s.mem ∧
      t.pos = s.pos + code.length ∧ t.block = s.block ∧ t.exit = s.exit ∧
      t.frame = s.frame ∧ t.phys = s.phys := by
  induction code generalizing s with
  | nil =>
    exact ⟨s, rfl, Option.some.inj exec, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | cons i rest ih =>
    cases h : Mach.runPure f i s.regs with
    | none => simp [execute, h] at exec
    | some mid =>
      rw [execute, h] at exec
      obtain ⟨t,run,regs,mem,pos,block,ex,frame,phys⟩ := ih (Mach.pureNext s i mid) exec
      refine ⟨t, ?_, regs, mem, ?_, block, ex, frame, phys⟩
      · simp [runBody, h, run]
      · change t.pos = s.pos + 1 + rest.length at pos
        rw [List.length_cons]
        omega

theorem region_prefix (sv : Flow.Services) (target : Arch) (f : Mach.Func)
    {g : Flow.Graph} {rid : Nat} {ids suffix : List Nat} {e out : Flow.Env}
    {src : Flow.State} {dst : Mach.State}
    (exec : Executes g ids e out) (locality : Local g rid ids)
    (here : At src g rid (ids ++ suffix) e)
    (same : Agree e dst.regs) (mem : src.mem = dst.mem) :
    ∃ code s t, select target g ids = some code ∧
      (Flow.machineWith sv g).Path src [] s ∧ At s g rid suffix out ∧
      runBody f code dst = some t ∧ Agree out t.regs ∧ s.mem = t.mem ∧
      t.pos = dst.pos + code.length ∧ s.tick = src.tick + ids.length := by
  obtain ⟨s, path, atEnd, time, unchanged, _⟩ := exec.path sv locality here
  obtain ⟨code,r,selected,run,endRegs⟩ := select_correct target f exec same
  obtain ⟨t,body,regs,mem',pos,_⟩ := commit_body f code dst run
  rw [← regs] at endRegs
  exact ⟨code,s,t,selected,path,atEnd,body,endRegs,unchanged.trans (mem.trans mem'.symm),pos,time⟩

/-- Actual fetch at every position, permitting a live prefix and suffix
in the same target block. No target execution facts are required. -/
def Installed (f : Mach.Func) (s : Mach.State) (code : List Mach.Inst) : Prop :=
  ∀ (k : Nat) i, code[k]? = some i →
    Mach.fetch f { s with pos := s.pos + k } = some i

theorem installed_tail {f : Mach.Func} {s : Mach.State} {i : Mach.Inst}
    {rest : List Mach.Inst} (h : Installed f s (i :: rest)) (r : Mach.RegFile) :
    Installed f (Mach.pureNext s i r) rest := by
  intro k j lookup
  have atSucc := h (k+1) j (by simpa using lookup)
  have offset : s.pos + (k+1) = s.pos + 1 + k := by omega
  rw [offset] at atSucc
  exact atSucc

theorem run_path {f : Mach.Func} {s t : Mach.State} {code : List Mach.Inst}
    (running : s.exit = none) (installed : Installed f s code)
    (run : runBody f code s = some t) : (Mach.machine f).Path s [] t := by
  induction code generalizing s with
  | nil =>
    have same : s = t := Option.some.inj run
    subst t
    exact .nil _
  | cons i rest ih =>
    cases h : Mach.runPure f i s.regs with
    | none => simp [runBody, h] at run
    | some mid =>
      have fetch : Mach.fetch f s = some i := installed 0 i rfl
      have step := Mach.step_pure running fetch h
      have more : runBody f rest (Mach.pureNext s i mid) = some t := by
        simpa [runBody, h] using run
      exact Machine.Path.next step (ih (s := Mach.pureNext s i mid) running (installed_tail installed mid) more)

/-- Simulation of a region prefix in both operational machines. Exit
delivery and the register allocation boundary remain separate obligations. -/
theorem both_paths (sv : Flow.Services) (target : Arch) (f : Mach.Func)
    {g : Flow.Graph} {rid : Nat} {ids suffix : List Nat} {e out : Flow.Env}
    {src : Flow.State} {dst : Mach.State} {code : List Mach.Inst}
    (exec : Executes g ids e out) (locality : Local g rid ids)
    (here : At src g rid (ids ++ suffix) e)
    (same : Agree e dst.regs) (mem : src.mem = dst.mem)
    (running : dst.exit = none) (selected : select target g ids = some code)
    (installed : Installed f dst code) :
    ∃ s t, (Flow.machineWith sv g).Path src [] s ∧ At s g rid suffix out ∧
      (Mach.machine f).Path dst [] t ∧ Agree out t.regs ∧ s.mem = t.mem ∧
      t.pos = dst.pos + code.length ∧ s.tick = src.tick + ids.length := by
  obtain ⟨generated, s, t, result, path, done, body, related, memory, endPos, time⟩ :=
    region_prefix sv target f exec locality here same mem
  have eq : generated = code := Option.some.inj (result.symm.trans selected)
  subst generated
  exact ⟨s, t, path, done, run_path running installed body, related, memory, endPos, time⟩

end Flurry.Neo.Select
