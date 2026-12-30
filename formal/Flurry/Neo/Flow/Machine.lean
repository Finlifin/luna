import Flurry.Neo.Flow.Access

namespace Flurry.Neo.Flow

/-- Dynamic state edges are counted per graph activation. Capturing a parent
    value environment never captures an old version of a state edge. -/
abbrev Tokens := Nat → Nat

def Tokens.advance (t : Tokens) (n : Node) : Tokens :=
  fun c => if c ∈ n.stateIn then t c + 1 else t c

theorem Tokens.unrelated (t : Tokens) (n : Node) (c : Nat) (h : c ∉ n.stateIn) :
    t.advance n c = t c := ite_eq_right h

theorem Tokens.fresh {g : Graph} {n : Node} (t : Tokens) (c : Nat)
    (h : n.linear g = true) (hout : c ∈ n.stateOut) :
    t.advance n c = t c + 1 := ite_eq_left (Node.no_fabrication h c hout)

def Env.bindMany : Env → List Val → List Value → Option Env
  | e, [], [] => some e
  | e, v::vs, x::xs => bindMany (e.bind v x) vs xs
  | _, _, _ => none

theorem Env.bindMany_length {e out : Env} {vs : List Val} {xs : List Value}
    (h : bindMany e vs xs = some out) : vs.length = xs.length := by
  induction vs generalizing e xs with
  | nil => cases xs <;> simp_all [bindMany]
  | cons v vs ih =>
    cases xs with
    | nil => contradiction
    | cons x xs =>
      exact congrArg Nat.succ (ih (e := e.bind v x) (xs := xs) h)

structure Cursor where
  rid : Nat
  pending : List Nat
  env : Env
  /-- Structural owners can return additional values via region_out. -/
  ports : Nat → List Value := fun _ => []

def Cursor.publish (c : Cursor) (id : Nat) (xs : List Value) : Cursor :=
  { c with env := c.env.bind (.out id) (xs.head?.getD .unit)
           ports := fun k => if k = id then xs else c.ports k }

theorem Cursor.publish_primary (c : Cursor) (i : Nat) (x : Value) (xs : List Value) :
    (c.publish i (x::xs)).env (.out i) = some x := by
  simp [publish]

theorem Cursor.publish_other (c : Cursor) (i j : Nat) (xs : List Value) (h : j ≠ i) :
    (c.publish i xs).ports j = c.ports j := ite_eq_right h

structure Frame where
  owner : Nat
  parent : Cursor
  loop : Bool
  body : Nat
  carried : List Value
  count : Nat

structure Activation where
  cursor : Cursor
  stack : List Frame := []
  tokens : Tokens := fun _ => 0
  slots : List Ptr := []

structure Caller where
  graph : Graph
  activation : Activation
  destination : Nat
  cleanup : Bool

structure State where
  /-- None denotes the entry graph given to step. -/
  current : Option Graph := none
  active : Activation
  callers : List Caller := []
  mem : Memory
  tick : Nat := 0
  halted : Option Exit := none

/-- Imports, effects and dialect providers are explicit environment choices.
    A closed single graph has no implicit externs or fake intrinsic results. -/
structure Services where
  imports : Nat → Nat → Option Nat := fun _ _ => none
  function : Nat → Option Graph := fun _ => none
  address : Nat → Nat → Option Ptr := fun _ _ => none
  invoke : Nat → List Value → Memory → Option Action := fun _ _ _ => none
  extension : Node → List Value → Memory → Option Action := fun _ _ _ => none
  weakFail : Nat → Bool := fun _ => false
  clock : Nat → Nat := id
  thread : Nat := 0

def activate (g : Graph) (args : List Value) : Option Activation := do
  let root ← g.region? g.root
  let formals := match g.sret with
    | some hidden => if root.args.contains hidden then root.args else hidden :: root.args
    | none => root.args
  let e ← Env.bindMany (fun _ => none) formals args
  return { cursor := { rid := g.root, pending := root.nodes, env := e } }

def start (g : Graph) (input : Input) : State :=
  let initial := activate g (input.args ++ input.env)
  match initial with
  | some a => { active := a, mem := input.mem }
  | none =>
    { active := { cursor := { rid := g.root, pending := [], env := fun _ => none } }
      mem := input.mem, halted := some (.trapped .badCall) }

def finish (s : State) : Option (Exit × Memory) := s.halted.map (fun x => (x,s.mem))

abbrev Transition := Except Fault (Trace × State)

def State.publish (s : State) (i : Nat) (xs : List Value) : State :=
  { s with active := { s.active with cursor := s.active.cursor.publish i xs } }

def State.commit (s : State) (i : Nat) (a : Action) : Trace × State :=
  (a.trace, { s.publish i [a.value] with mem := a.mem })

def State.push (s : State) (g : Graph) (f : Frame) (args : List Value) : Transition := do
  let some r := g.region? f.body | throw .invalidIR
  let some env := f.parent.env.bindMany r.args args | throw .badCall
  let child : Cursor := { rid := f.body, pending := r.nodes, env, ports := f.parent.ports }
  let a := { s.active with cursor := child, stack := f :: s.active.stack }
  return ([],{ s with active := a })

def State.enter (s : State) (g : Graph) (id rid : Nat) (n : Node) (xs : List Value)
    (loop := false) : Transition := do
  let some r := g.region? rid | throw .invalidIR
  let args := if r.args.isEmpty && !loop then [] else xs
  let frame : Frame := ⟨id,s.active.cursor,loop,rid,args,n.outputs.length⟩
  s.push g frame args

def State.pop (s : State) (f : Frame) (tail : List Frame) : State :=
  { s with active := { s.active with cursor := f.parent, stack := tail } }

def State.complete (s : State) (x : Value) : Transition := do
  let some mem := s.active.slots.foldlM Memory.free s.mem | throw .invalidMemory
  match s.callers with
  | [] => return ([],{ s with halted := some (.returned x), mem })
  | c :: rest =>
    let outer := { s with current := some c.graph, active := c.activation, callers := rest, mem }
    let result := if c.cleanup then Value.unit else x
    return ([],outer.publish c.destination [result])

def State.leaveRegion (s : State) (g : Graph) : Transition := do
  let some r := g.region? s.active.cursor.rid | throw .invalidIR
  let some xs := s.active.cursor.env.read r.results | throw .invalidIR
  match s.active.stack with
  | [] =>
    match xs with
    | [] => s.complete .unit
    | [x] => s.complete x
    | _ => s.complete (.aggregate xs)
  | f :: rest =>
    let outer := s.pop f rest
    if !f.loop then return ([], outer.publish f.owner xs)
    -- A loop with no ports is closed only by a control exit.
    if xs.isEmpty then return ← outer.push g f f.carried
    let .bits _ flag :: back := xs | throw .badType
    if flag ≠ 0 then
      outer.push g { f with carried := back } back
    else
      let outs := if f.count = xs.length then xs else back.take f.count
      return ([],outer.publish f.owner outs)

def nearestLoop : List Frame → Option (Frame × List Frame)
  | [] => none
  | f :: rest => if f.loop then some (f,rest) else nearestLoop rest

def State.control (s : State) (g : Graph) (p : Packet) (args : List Value) : Transition := do
  let some kind := p.exitKind | throw .invalidIR
  match kind with
  | .ret_val =>
    match p.aux, args with
    | [2,size], [.ptr src,.ptr dst] =>
      let mem ← checked (s.mem.copyBytes src dst size 1 1)
      ({ s with mem } : State).complete (.ptr dst)
    | [1,16], [.ptr src] =>
      let tag ← checked (s.mem.read src 8 1)
      let payload ← checked (s.mem.read (src.advance 8) 8 1)
      s.complete (.aggregate [.bits 64 tag,.bits 64 payload])
    | [3,readable,declared], [.ptr src] | [4,readable,declared], [.ptr src] =>
      if readable > declared then throw .invalidIR
      let data ← checked (s.mem.read src readable 1)
      s.complete (.bits (8*declared) data)
    | _, [] => s.complete .unit
    | _, [v] => s.complete v
    | _, _ => throw .badCall
  | .err_propagate =>
    let [v] := args | throw .badType
    let (tag,x) ← rowParts s.mem v 0 8
    if tag = 0 then throw .invalidIR
    s.complete (.aggregate [.bits 64 tag,x])
  | .break_loop | .continue_loop =>
    let some (f,rest) := nearestLoop s.active.stack | throw .invalidIR
    let outer := s.pop f rest
    if kind == .continue_loop then outer.push g f f.carried
    else return ([],outer.publish f.owner args)

def State.wrap (s : State) (i : Nat) (n : Node) (args : List Value) : Transition := do
  let [tag,w,size] := n.aux | throw .invalidIR
  if size < 8+w then throw .invalidIR
  let (m,p) ← checked (s.mem.alloc size 8)
  let m ← checked (m.write p size 1 0)
  let m ← checked (m.write p 8 1 tag)
  let dst := p.advance 8
  let m ← match args with
    | [] => if w = 0 then pure m else throw .badType
    | [.ptr src] =>
      if w > 8 then checked (m.copyBytes src dst w 1 1)
      else do pure (← store m dst w 1 false (.ptr src)).mem
    | [v] => do pure (← store m dst w 1 false v).mem
    | _ => throw .badType
  let a := { s.active with slots := p :: s.active.slots }
  let s' := { s with active := a, mem := m }
  return ([],s'.publish i [.ptr p])

def State.eliminate (s : State) (g : Graph) (id : Nat) (n : Node) (args : List Value) :
    Transition := do
  let source :: tail := args | throw .invalidIR
  let propagate :: rid :: ok :: abi :: metadata := n.aux | throw .invalidIR
  let err := metadata.head?.getD ok
  let (tag,v) ← rowParts s.mem source ok err
  if tag = 0 then return ([],s.publish id [v])
  if propagate = 0 then return ← s.enter g id rid n [source]
  if abi = 2 then
    let .ptr src := source | throw .badType
    let [.ptr dst] := tail | throw .badType
    let mem ← checked (s.mem.copyBytes src dst (8+err) 1 1)
    ({ s with mem } : State).complete (.ptr dst)
  else s.complete (.aggregate [.bits 64 tag,v])

def State.call (s : State) (sv : Services) (g : Graph) (id : Nat) (n : Node)
    (xs : List Value) : Transition := do
  let some ports := n.callPorts | throw .badCall
  let (sym,args) ← match ports.callee with
    | none => do
      let some index := n.aux.head? | throw .badCall
      let some sym := sv.imports g.symbol index | throw .badCall
      pure (sym,xs)
    | some _ => do
      let .symbol sym :: args := xs | throw .badCall
      pure (sym,args)
  let cleanup := n.op == .osdc_drop_call
  let events := if cleanup then [Event.cleanup sym] else []
  if let some callee := sv.function sym then
    unless callee.valid do throw .invalidIR
    let some active := activate callee args | throw .badCall
    let frame : Caller := ⟨g,s.active,id,cleanup⟩
    return (events,{ s with current := some callee, active, callers := frame :: s.callers })
  let some action := sv.invoke sym args s.mem | throw .badCall
  let call := Event.external sym args action.value
  return s.commit id { action with trace := events ++ action.trace ++ [call] }

def State.dispatch (s : State) (sv : Services) (g : Graph) (id : Nat) (n : Node)
    (args : List Value) : Transition := do
  match n.op with
  | .gamma_branch =>
    let .bits _ x :: args := args | throw .badType
    let yes :: no :: _ := n.aux | throw .invalidIR
    s.enter g id (if x = 0 then no else yes) n args
  | .gamma_switch =>
    let .bits w x :: args := args | throw .badType
    let some table := Switch.decode n.aux | throw .invalidIR
    let ty := (n.inputs.head?.bind g.valueType).getD 22
    let some rid := table.select w (isSigned ty) x | throw .unreachable
    s.enter g id rid n args
  | .theta_loop | .byte_scan_vec =>
    let some body := n.aux.head? | throw .invalidIR
    s.enter g id body n args true
  | .seq_node | .handle_scope =>
    let some rid := n.aux.head? | throw .invalidIR
    s.enter g id rid n args
  | .lambda_fn =>
    let some sym := n.aux.head? | throw .invalidIR
    return ([],s.publish id [.aggregate (.symbol sym :: args)])
  | .early_exit =>
    let some p := n.packet | throw .invalidIR
    s.control g p args
  | .region_out =>
    let [.out owner] := n.inputs | throw .invalidIR
    let some k := n.aux.head? | throw .invalidIR
    let some x := (s.active.cursor.ports owner)[k]? | throw .invalidIR
    return ([],s.publish id [x])
  | .stack_slot | .osdc_drop_node =>
    let (mem,p) ← checked (s.mem.alloc n.data 16)
    let active := { s.active with slots := p :: s.active.slots }
    let next := { s with active, mem }
    return ([],next.publish id [.ptr p])
  | .static_addr | .const_addr =>
    let some p := sv.address g.symbol n.data | throw .invalidMemory
    return ([],s.publish id [.ptr p])
  | .fn_addr =>
    let some sym := sv.imports g.symbol n.data | throw .badCall
    return ([],s.publish id [.symbol sym])
  | .apply_direct | .apply_indirect | .apply_dyn | .osdc_drop_call =>
    s.call sv g id n args
  | .mem_load | .mem_store | .bit_mem_write | .simd_mem =>
    return s.commit id (← memoryAction s.mem n args)
  | .atomic_op =>
    return s.commit id (← atomicAccess s.mem sv.thread (sv.weakFail s.tick) n args)
  | .field_get =>
    if let [.ptr _] := args then return s.commit id (← memoryAction s.mem n args)
    return ([],s.publish id [← evalPure n args])
  | .read_cycle_counter =>
    let x := Value.bits 64 (sv.clock s.tick % 2^64)
    return ([.system n.op.code [x]],s.publish id [x])
  | .cpu_hint => return ([.system n.op.code args],s.publish id [.unit])
  | .err_wrap => s.wrap id n args
  | .err_elim => s.eliminate g id n args
  | .intrinsic_call | .dialect_ext | .eff_request | .eff_resume | .eff_stack_pool =>
    let some result := sv.extension n args s.mem | throw .unsupported
    return s.commit id result
  | _ => return ([],s.publish id [← evalPure n args])

def advance (sv : Services) (g : Graph) (s : State) : Transition := do
  let a := s.active
  let c := a.cursor
  match c.pending with
  | [] => s.leaveRegion g
  | i :: rest =>
    let some n := g.node? i | throw .invalidIR
    if n.flags.dead || n.region != c.rid || !(n.linear g) then throw .invalidIR
    let some args := c.env.read n.inputs | throw .invalidIR
    let cursor := { c with pending := rest }
    let next := { s with active := { a with cursor, tokens := a.tokens.advance n } }
    next.dispatch sv g i n args

def stepWith (sv : Services) (g : Graph) (s : State) : Option (Trace × State) :=
  if s.halted.isSome then none else
  match advance sv (s.current.getD g) s with
  | .error f => some ([],{ s with halted := some (.trapped f) })
  | .ok (tr,t) => some (tr,{ t with tick := s.tick+1 })

def step (g : Graph) (s : State) : Option (Trace × State) := stepWith {} g s

def machineWith (sv : Services) (g : Graph) : Machine State where
  initial input s := g.valid = true ∧ start g input = s
  step s tr t := stepWith sv g s = some (tr,t)
  final s x m := finish s = some (x,m)

def machine (g : Graph) : Machine State := machineWith {} g

theorem deterministic {sv : Services} {g : Graph} {s a b tr₁ tr₂}
    (h₁ : (machineWith sv g).step s tr₁ a) (h₂ : (machineWith sv g).step s tr₂ b) :
    tr₁ = tr₂ ∧ a = b := Prod.mk.inj (Option.some.inj (Eq.trans (Eq.symm h₁) h₂))

theorem halted_no_step {sv : Services} {g : Graph} {s : State} {x m}
    (h : (machineWith sv g).final s x m) :
    stepWith sv g s = none := by
  change finish s = some (x,m) at h
  unfold finish at h
  cases he : s.halted with
  | none => simp [he] at h
  | some => simp [stepWith, he]

theorem progress (sv : Services) (g : Graph) (s : State) :
    (∃ tr t, (machineWith sv g).step s tr t) ∨ (∃ x m, (machineWith sv g).final s x m) := by
  cases h : s.halted with
  | some x =>
    right
    exact ⟨x,s.mem,by simp [machineWith,finish,h]⟩
  | none =>
    left
    cases ha : advance sv (s.current.getD g) s with
    | error f => exact ⟨[],{ s with halted := some (.trapped f) },by simp [machineWith,stepWith,h,ha]⟩
    | ok result =>
      rcases result with ⟨tr,t⟩
      exact ⟨tr,{ t with tick := s.tick + 1 },by simp [machineWith,stepWith,h,ha]⟩

end Flurry.Neo.Flow
