import Flurry.Neo.IIR.Control
import Flurry.Neo.Pipeline.Behavior

namespace Flurry.Neo.IIR

def bindLet (p : Program) (s : State) (u : IirUnit) (i : Inst) (v : Value) : StepM := do
  let guarded := i.a 1 == 1
  let fallback := i.inputs[if guarded then 2 else 1]?
  match bind? u (i.a 0) v with
  | none =>
    if let some j := fallback then evalAt s j else throw .unreachable
  | some bs =>
    let st ← s.bindAll p.pool u bs
    if guarded then push st (.bindGuard fallback) (← need .invalidIR i.inputs[1]?)
    else give st .unit

def aggregateValue (i : Inst) (vs : List Value) : Option Value := do
  if i.op == .anon_record && !i.aux.isEmpty then
    guard (i.aux.length == vs.length)
    let fields := i.aux.zip vs
    let ordered ← (List.range vs.length).mapM fun j => fields.lookup j
    return .aggregate ordered
  if i.op == .variant_unit then return tagged (i.a 1) .unit
  if i.op == .variant_op then
    let payload := match vs with
      | [v] => v
      | _ => Value.aggregate vs
    return tagged (i.a 1) payload
  return .aggregate vs

/-- Source order matters even for an operation with a precomputed bit
representation. All strict operands have already been evaluated here. -/
def applyInst (p : Program) (s : State) (u : IirUnit) (id : Nat) (i : Inst)
    (vs : List Value) : StepM := do
  let first := vs.head?.getD Value.unit
  match i.op with
  | .unit | .lit_bool | .lit_char | .lit_f16 | .lit_bf16 | .lit_f32 | .lit_f64
  | .lit_i64 | .lit_u64 | .lit_str | .lit_sym | .lit_term | .fn_ref =>
    give s (← need .badType (Scalar.literal p.pool i))
  | .local => give s (← s.read p.pool u i.data)
  | .static_addr => give s (.ptr (← need .invalidMemory (p.world.globals.lookup i.data)))
  | .const_addr => give s (.ptr (← need .invalidMemory (p.world.globals.lookup (i.a 0))))
  | .block => give s (if i.a 0 == 1 then vs.getLast?.getD .unit else .unit)
  | .let_local | .assign_local => give (← s.write p.pool u (i.a 0) first) .unit
  | .assign_place => storePlace s p.pool u i vs
  | .let_pattern => bindLet p s u i first
  | .break_op => deliver s (.leave (i.a 0) first)
  | .continue_op => deliver s (.again (i.a 0))
  | .return_op => deliver s (.ret first)
  | .discard_op => give s .unit
  | .unsafe_scope => give s first
  | .call_direct | .call_indirect | .dyn_call => evalCall p s u id i vs
  | .host_op => service p s (.host (i.a 2)) vs
  | .intrinsic_op => service p s (.intrinsic (i.a 0) (i.a 1)) vs
  | .builtin_op => service p s (.builtin (i.a 0) (i.a 1)) vs
  | .dyn_cast => give s (.aggregate [.symbol (i.a 0), .symbol (i.a 4), .aggregate vs])
  | .tuple | .array | .record | .anon_record | .variant_op | .variant_unit | .union_init =>
    give s (← need .invalidIR (aggregateValue i vs))
  | .field | .anon_field => give s (← need .bounds (field? first (i.a 0)))
  | .closure => give s (.aggregate [.symbol s.act.unitIndex, .symbol id, .aggregate vs])
  | .int_neg =>
    let .bits w x := first | throw .badType
    let k ← need .badType (p.pool.kind? i.ty)
    let v ← need .overflow (Scalar.binary 65 w k.signed 0 x)
    give s (.bits w v)
  | .float_neg | .float_binary => service p s (.floating i.op (i.a 0) i.ty) vs
  | .not_op =>
    let .bits w x := first | throw .badType
    give s (.bits w (2 ^ w - 1 - x))
  | .int_binary | .scalar_cmp | .bit_eq | .and_op | .or_op | .bit_index | .bit_concat =>
    evalBinary p s u i vs
  | .unary_conv => service p s (.convert (i.a 0) (← inputType u i 0) i.ty) vs
  | .bit_slice | .bit_window =>
    let .bits w x := first | throw .badType
    let (lo, hi) ← if i.op == .bit_slice then pure (i.a 0, i.a 1) else do
      let lo ← need .badType (bitsAt vs 1)
      let hi ← need .badType (bitsAt vs 2)
      pure (lo, hi)
    if p.pool.width? i.ty != some (hi - lo) then throw .bounds
    give s (← need .bounds (Scalar.slice w x lo hi))
  | .bit_assign | .bit_update => storeBits s p.pool u i vs
  | .read_ptr | .write_ptr | .ptr_field | .ptr_anon_field | .ptr_elem
  | .enum_variant_index | .bit_write_ptr => evalMemory p s u i vs
  | .optional_present => give s (tagged 1 first)
  | .optional_absent => give s (tagged 0 .unit)
  | .error_wrap =>
    let src ← inputType u i 0
    give s (← need .badType (transfer? p.pool i src first))
  | .effect_request => request p s i vs
  | .effect_resume => deliver s (.resume first)
  | .effect_using =>
    let [owner, acq, rel] := vs | throw .invalidIR
    push s (.usingPool owner acq rel) (← need .invalidIR i.inputs[3]?)
  | .drop_call | .drop_call_ptr | .drop_trait_object => evalDrop p s u id i
  | .runtime_check => if ← asBool first then give s .unit else throw .abort
  -- Non-strict forms enter their own continuation directly in enter.
  | .if_op | .match_op | .loop_op | .address_of | .error_elim | .effect_computation
  | .effect_run | .effect_handle | .cleanup_scope => throw .invalidIR

def initial (p : Program) (input : Input) : State :=
  let start : Option State := do
    let u ← p.units[p.entry]?
    let a ← activate p.entry u input.args input.env
    return {ctrl := .eval u.root, mem := input.mem, acts := fun _ => a}
  start.getD {ctrl := .halt (.trapped .badCall), mem := input.mem}

def transition (p : Program) (s : State) : StepM := do
  let u ← need .invalidIR p.units[s.act.unitIndex]?
  match s.ctrl with
  | .eval id => enter p s u id
  | .apply id i vs => applyInst p s u id i vs
  | .send result => advance p s u result
  | .decideAt cursor node => dispatchAt p s u cursor node
  | .halt _ => throw .invalidIR

def final? (s : State) : Option Exit :=
  match s.ctrl with
  | .halt exit => some exit
  | _ => none

def next? (p : Program) (s : State) : Option (Trace × State) :=
  if (final? s).isSome then none
  else match transition p s with
    | .ok pair => some pair
    | .error reason => some ([], {s with ctrl := .halt (.trapped reason)})

def machine (p : Program) : Machine State where
  initial input s := s = initial p input
  step s trace t := next? p s = some (trace, t)
  final s exit mem := final? s = some exit ∧ mem = s.mem

def exec (p : Program) : Nat → State → Option Outcome
  | 0, s => (final? s).map fun exit => ⟨exit, s.mem, []⟩
  | fuel+1, s =>
    match next? p s with
    | none => (final? s).map fun exit => ⟨exit, s.mem, []⟩
    | some (a, t) => (exec p fuel t).map fun o => {o with trace := a ++ o.trace}

def run (p : Program) (fuel : Nat) (input : Input) : Option Outcome :=
  exec p fuel (initial p input)

theorem step_unique {p : Program} {s t u : State} {a b : Trace}
    (h : (machine p).step s a t) (g : (machine p).step s b u) : a = b ∧ t = u := by
  change next? p s = some (a, t) at h
  change next? p s = some (b, u) at g
  exact Prod.mk.inj (Option.some.inj (h.symm.trans g))

theorem final_no_step {p : Program} {s : State} {x : Exit} {m : Memory}
    (h : (machine p).final s x m) : next? p s = none := by
  have he : final? s = some x := h.1
  simp [next?, he]

theorem progress (p : Program) (s : State) : ¬ (machine p).Stuck s := by
  intro h
  cases hx : final? s with
  | some x => exact h.2 ⟨x, s.mem, hx, rfl⟩
  | none =>
    apply h.1
    change ∃ a t, next? p s = some (a, t)
    unfold next?
    rw [hx]
    cases transition p s with
    | error reason => exact ⟨[], _, rfl⟩
    | ok pair => exact ⟨pair.1, pair.2, rfl⟩

private theorem unpackMap {α β : Type} {f : α → β} {x : Option α} {y : β} :
    x.map f = some y ↔ ∃ a, x = some a ∧ f a = y := by
  cases x <;> simp

theorem exec_path {p : Program} {fuel : Nat} {s : State} {o : Outcome}
    (h : exec p fuel s = some o) :
    ∃ t, (machine p).Path s o.trace t ∧ (machine p).final t o.exit o.mem := by
  induction fuel generalizing s o with
  | zero =>
    simp only [exec, unpackMap] at h
    obtain ⟨x, hx, rfl⟩ := h
    exact ⟨s, .nil s, hx, rfl⟩
  | succ n ih =>
    rw [exec] at h
    cases hs : next? p s with
    | none =>
      rw [hs] at h
      simp only [unpackMap] at h
      obtain ⟨x, hx, rfl⟩ := h
      exact ⟨s, .nil s, hx, rfl⟩
    | some pair =>
      rcases pair with ⟨a, t⟩
      rw [hs] at h
      simp only [unpackMap] at h
      obtain ⟨o', ho, rfl⟩ := h
      obtain ⟨u, path, last⟩ := ih ho
      exact ⟨u, .next hs path, last⟩

theorem run_sound {p : Program} {fuel : Nat} {input : Input} {o : Outcome}
    (h : run p fuel input = some o) : (machine p).Returns input o := by
  obtain ⟨t, path, last⟩ := exec_path (p := p) (fuel := fuel) (s := initial p input) h
  exact ⟨t, ⟨initial p input, rfl, path⟩, last⟩

theorem path_exec {p : Program} {s t : State} {events : Trace} {x : Exit} {m : Memory}
    (path : (machine p).Path s events t) (last : (machine p).final t x m) :
    ∃ fuel, exec p fuel s = some ⟨x, m, events⟩ := by
  induction path with
  | nil s =>
    have hx : final? s = some x := last.1
    have hm : m = s.mem := last.2
    exact ⟨0, by simp [exec, hx, hm]⟩
  | @next s t u a b step _ ih =>
    obtain ⟨fuel, h⟩ := ih last
    have hs : next? p s = some (a, t) := step
    exact ⟨fuel+1, by simp [exec, hs, h]⟩

theorem run_iff {p : Program} {i : Input} {o : Outcome} :
    (machine p).Returns i o ↔ ∃ fuel, run p fuel i = some o := by
  constructor
  · rintro ⟨t, ⟨s, init, path⟩, last⟩
    change s = initial p i at init
    subst s
    exact path_exec path last
  · rintro ⟨fuel, h⟩
    exact run_sound h

end Flurry.Neo.IIR
