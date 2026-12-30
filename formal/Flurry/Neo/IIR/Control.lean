import Flurry.Neo.IIR.Operations

namespace Flurry.Neo.IIR

/-- Providers execute once, from left to right, in the outer environment.
The handler frame is installed only after the last provider succeeds. -/
def install (s : State) (body : Nat) (ready : List (Slot × Option Value)) :
    List Slot → StepM
  | [] => push s (.handler s.active ready.reverse) body
  | slot :: rest => do
    if slot.abi == .directPassing then
      let [arm] := slot.arms | throw .unsupported
      if arm.condition.isSome then throw .unsupported
      return ← push s (.install body slot rest ready) arm.body
    install s body ((slot, none) :: ready) rest

def enter (p : Program) (s : State) (u : IirUnit) (id : Nat) : StepM := do
  let i ← need .invalidIR (u.get? id)
  if !i.shape then throw .invalidIR
  let save := u.body.any fun j => j.op == .drop_call_ptr && j.a 0 == id
  let s := if save then {s with stack := .remember id :: s.stack} else s
  let first := i.inputs.head?.getD niche
  match i.op with
  | .if_op => push s (.choose (← need .invalidIR i.inputs[1]?) i.inputs[2]?) first
  | .loop_op => push s (.loopBody (i.a 0) first) first
  | .match_op => push s (.dispatch i) first
  | .error_elim => push s (.catchResult i) first
  | .and_op | .or_op =>
    if i.ty.core == 2 then
      push s (.logic (i.op == .and_op) (← need .invalidIR i.inputs[1]?)) first
    else collect s id i [] i.inputs
  | .closure => collect s id i [] (i.inputs.drop 1)
  | .let_pattern => collect s id i [] [first]
  | .address_of =>
    let target ← need .invalidIR (u.get? first)
    if target.op != .local then throw .unsupported
    let (s', addr) ← s.address p.pool u target.data
    give s' (.ptr addr)
  | .cleanup_scope =>
    let normal := (i.inputs.drop 1).filter fun j => !i.aux.contains j
    push s (.cleanup normal i.aux) first
  | .effect_handle =>
    let (slots, _) ← need .invalidIR i.slots?
    install s first [] slots
  | .effect_computation | .effect_run => evalAt s first
  | .effect_using => collect s id i [] (i.inputs.take 3)
  | _ => collect s id i [] i.inputs

def dispatchAt (p : Program) (s : State) (u : IirUnit) (c : Cursor) (index : Nat) : StepM := do
  let d ← need .invalidIR (decision? u c.tree index)
  let subject ← need .badType (projectPath c.subjects d.path c.subject)
  match d.decision with
  | .fail =>
    if let some (member, payload) := c.miss then deliver s (.propagate member payload)
    else throw .unreachable
  | .leaf id => evalAt s id
  | .bind pat next =>
    let bs ← need .badType (bind? u pat subject)
    decideAt (← s.bindAll p.pool u bs) c next
  | .subject id next => push s (.subject c id next) id
  | .branch cond yes no => push s (.test c yes no) cond
  | .literal bits yes no =>
    let .bits w x := subject | throw .badType
    decideAt s c (if x == bits % 2 ^ w then yes else no)
  | .tags impl _ targets fallback =>
    if impl.isSome then throw .unsupported
    let (tag, _) ← need .badType (untag subject)
    let next ← need .unreachable (targets.lookup tag <|> fallback)
    decideAt s c next

def catchTree (member : Ty) : Nat → List Nat → Option (Option (List Nat))
  | 0, [] => some none
  | n+1, core :: env :: len :: ws => do
    guard (len ≤ ws.length)
    if core == member.core && env == member.env then return some (ws.take len)
    catchTree member n (ws.drop len)
  | _, _ => none

def catchDispatch (p : Program) (s : State) (u : IirUnit) (i : Inst) (v : Value) : StepM := do
  let src ← inputType u i 0
  let .qualified _ row ← need .badType (p.pool.kind? src) | throw .badType
  let (tag, val) ← need .badType (untag v)
  if tag == 0 then return ← give s val
  let member ← need .badType row[tag - 1]?
  if i.a 0 == 0 then return ← deliver s (.propagate member val)
  let trailing ← match optionalId (i.a 2) with
    | none => pure []
    | some pat => do
      let body ← need .invalidIR i.inputs.getLast?
      pure [Frame.trailing pat body v]
  let st := {s with stack := trailing ++ s.stack}
  let tree ← need .invalidIR (catchTree member (i.a 3) (i.aux.drop 4))
  match tree with
  | none => deliver st (.propagate member val)
  | some ws =>
    let tree := {i with op := .match_op, aux := ws}
    decideAt st {tree, subject := val, miss := some (member, val)} (tree.a 0)

def catchValue (p : Program) (s : State) (u : IirUnit) (i : Inst) (v : Value) : StepM := do
  let (tag, payload) ← need .badType (untag v)
  if tag == 0 then return ← give s payload
  if i.a 0 == 1 && i.a 1 != niche then
    let bs ← need .badType (bind? u (i.a 1) v)
    let st ← s.bindAll p.pool u bs
    return ← push st (.catchDispatch i v) (← need .invalidIR i.inputs[3]?)
  catchDispatch p s u i v

def findHandler (op args : Nat) (sig : Ty) :
    List Frame → Option (Nat × Slot × Option Value × List Frame)
  | [] => none
  | .handler owner slots :: rest =>
    match slots.find? (fun (x, _) => x.op == op && x.arity == args && x.signature == sig) with
    | some (slot, cached) => some (owner, slot, cached, rest)
    | none => findHandler op args sig rest
  | _ :: rest => findHandler op args sig rest

/-- The suspended continuation and the arm share the current activation
store. Resumption restores control but never rolls back memory effects. -/
def request (p : Program) (s : State) (i : Inst) (vs : List Value) : StepM := do
  let op := i.a 0
  let sig : Ty := ⟨i.a 4, i.a 5⟩
  let events := [Event.request (i.a 2) op vs]
  let mode ← need .badType (EffectABI.decode (i.a 1))
  let some (owner, slot, cached, outer) := findHandler op (i.a 3) sig s.stack
    | if mode == .directPassing then throw .badCall
      else service p s (.effect op (i.a 1) (i.a 2) sig) vs events
  if slot.abi != mode then throw .badType
  if mode == .directPassing then
    if !vs.isEmpty then throw .badCall
    return ← give s (← need .invalidIR cached)
  if mode == .asyncRequest then
    return ← service p s (.effect op (i.a 1) (i.a 2) sig) vs events
  let u ← need .invalidIR p.units[(s.acts owner).unitIndex]?
  let token := s.nextId
  let xs ← if mode == .capturing then do
    let idx ← need .unsupported slot.captureIndex
    if idx > vs.length then throw .badType
    pure (vs.take idx ++ [.symbol token] ++ vs.drop idx)
  else pure vs
  let subject := Value.aggregate xs
  let [arm] := slot.arms | throw .unsupported
  if arm.condition.isSome then throw .unsupported
  let bs ← need .badType (bind? u arm.pat subject)
  let held : Pending := ⟨s.active, mode, s.stack⟩
  let st := {s with active := owner, stack := .arm token :: outer, nextId := token + 1,
                    pending := (token, held) :: s.pending, ctrl := .eval arm.body}
  return (events, ← st.bindAll p.pool u bs)

def consume (s : State) (token : Nat) : Option (Pending × State) := do
  let k ← s.pending.lookup token
  return (k, {s with pending := s.pending.filter fun e => e.1 != token})

theorem consume_once {s next : State} {token : Nat} {k : Pending}
    (h : consume s token = some (k, next)) : consume next token = none := by
  unfold consume at h
  cases he : s.pending.lookup token with
  | none => simp [he] at h
  | some a =>
    simp [he] at h
    obtain ⟨_, rfl⟩ := h
    have hnone (xs : List (Nat × Pending)) :
        (xs.filter fun e => e.1 != token).lookup token = none := by
      induction xs with
      | nil => rfl
      | cons x xs ih =>
        rcases x with ⟨i, z⟩
        by_cases hi : i = token
        · simp [hi, ih]
        · simp [hi, beq_eq_false_iff_ne.mpr (Ne.symm hi), List.lookup, ih]
    simp [consume, hnone]

def finishArm (s : State) (token : Nat) (result : Signal) : StepM := do
  let (k, st) ← need .badResume (consume s token)
  let resumed := {st with active := k.owner, stack := k.suspended}
  match result with
  | .resume v => give resumed v [.resume token v]
  | .normal v =>
    if k.mode == .capturing then deliver resumed (.abandon v st.stack.length) [.abandon token]
    else give resumed v
  | _ => throw .unsupported

def resultValue (p : Program) (u : IirUnit) (r : Signal) : Except Fault Exit := do
  let row := (p.pool.errorRows.lookup u.errorRow).getD []
  match r with
  | .normal v | .ret v =>
    if row.isEmpty then return .returned v
    let (tag, payload) ← need .badType (untag v)
    if tag == 0 then return .returned payload
    if tag > row.length then throw .badType
    return .error u.errorRow.core tag payload
  | .propagate member v =>
    let j ← need .badType (row.findIdx? (· == member))
    return .error u.errorRow.core (j+1) v
  | _ => throw .invalidIR

def leaveCall (p : Program) (s : State) (u : IirUnit) (caller : Nat) (answer : Ty)
    (r : Signal) : StepM := do
  let st ← s.release
  let st := {st with active := caller}
  if let .abandon _ _ := r then return ← deliver st r
  let exit ← resultValue p u r
  match exit with
  | .returned v =>
    if p.pool.kind? answer matches some (.qualified _ _) then give st (tagged 0 v)
    else give st v
  | .error _ tag payload =>
    let .qualified _ newRow ← need .badType (p.pool.kind? answer) | throw .badType
    let oldRow ← need .badType (p.pool.errorRows.lookup u.errorRow)
    let j ← need .badType (remap? oldRow newRow tag)
    give st (tagged j payload)
  | .trapped reason => halt st (.trapped reason)

def advance (p : Program) (s : State) (u : IirUnit) (result : Signal) : StepM := do
  let frame :: rest := s.stack | do
    let exit ← resultValue p u result
    halt (← s.release) exit
  let st := {s with stack := rest}
  match frame, result with
  | .collect id i doneRev todo, .normal v => collect st id i (v :: doneRev) todo
  | .choose yes no, .normal v =>
    if ← asBool v then evalAt st yes
    else if let some j := no then evalAt st j else give st .unit
  | .logic isAnd rhs, .normal v =>
    if (← asBool v) == isAnd then evalAt st rhs else give st v
  | .loopBody label body, .normal _ => push st (.loopBody label body) body
  | .loopBody label body, .again j =>
    if j == label then push st (.loopBody label body) body else deliver st result
  | .loopBody label _, .leave j v => if j == label then give st v else deliver st result
  | .call caller answer, _ => leaveCall p st u caller answer result
  | .dispatch tree, .normal v => decideAt st {tree, subject := v} (tree.a 0)
  | .test c yes no, .normal v => decideAt st c (if ← asBool v then yes else no)
  | .subject c id next, .normal v =>
    decideAt st {c with subjects := (id, v) :: c.subjects} next
  | .bindGuard fallback, .normal v =>
    if ← asBool v then give st .unit
    else if let some j := fallback then evalAt st j else throw .unreachable
  | .catchResult i, .normal v => catchValue p st u i v
  | .catchDispatch i v, .normal _ => catchDispatch p st u i v
  | .trailing pat body v, .normal _ | .trailing pat body v, .propagate _ _ =>
    let bs ← need .badType (bind? u pat v)
    evalAt (← st.bindAll p.pool u bs) body
  | .cleanup _ unwind, .propagate _ _ | .cleanup _ unwind, .abandon _ _ => drops st result unwind
  | .cleanup normal _, _ => drops st result normal
  | .dropping saved todo, .normal _ => drops st saved todo
  | .dropping _ _, _ => throw .invalidIR
  | .arm token, _ => finishArm st token result
  | .handler _ _, .abandon v depth =>
    if st.stack.length == depth then give st v else deliver st result
  | .install body slot todo ready, .normal v =>
    install st body ((slot, some v) :: ready) todo
  | .remember id, .normal v =>
    let a := st.act
    let computed := (id, v) :: a.computed.filter (fun pair => pair.1 != id)
    let consumed := a.consumed.filter (fun pair => pair.1 != niche + id)
    give (st.setAct {a with computed, consumed}) v
  | _, _ => deliver st result

end Flurry.Neo.IIR
