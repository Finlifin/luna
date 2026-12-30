import Flurry.Neo.IIR.Syntax

namespace Flurry.Neo.IIR

/-- Mirrors unit.fl's hot columns. The packed data field is an immediate
or start + (length << 32), measured in extra words, never byte offsets. -/
structure Hot where
  op : Nat
  data : Nat
  ty : Nat
  deriving Repr

structure RawBody where
  hot : List Hot
  extra : List Nat
  envs : List Nat := []
  deriving Repr

def decodePacket : List Nat → Option (List Nat × List Nat)
  | [] => none
  | count :: ws =>
    if count ≤ ws.length then some (ws.take count, ws.drop count) else none

def Inst.packet (i : Inst) : List Nat := i.inputs.length :: (i.inputs ++ i.aux)

@[simp] theorem decode_packet (i : Inst) :
    decodePacket i.packet = some (i.inputs, i.aux) := by
  simp [decodePacket, Inst.packet]

def RawBody.decodeAt (r : RawBody) (idx : Nat) : Option Inst := do
  let h ← r.hot[idx]?
  let op ← Op.decode h.op
  let e ← if r.envs.isEmpty then some 0 else r.envs[idx]?
  guard (h.ty < niche && e < niche && h.data < 2 ^ 64)
  let ty : Ty := ⟨h.ty, e⟩
  if !op.isPacket then return {op, data := h.data, ty}
  let start := h.data % 2 ^ 32
  let size := h.data / 2 ^ 32
  guard (start + size ≤ r.extra.length)
  let (inputs, aux) ← decodePacket ((r.extra.drop start).take size)
  guard (inputs.all fun j => j < idx)
  return {op, ty, inputs, aux}

def RawBody.decode (r : RawBody) : Option (List Inst) := do
  guard (r.hot.length ≤ niche && r.extra.length ≤ niche)
  guard (r.envs.isEmpty || r.envs.length == r.hot.length)
  guard (r.extra.all fun w => w ≤ niche)
  (List.range r.hot.length).mapM r.decodeAt

def RawBody.push (r : RawBody) (i : Inst) : Option RawBody := do
  let ws := if i.op.isPacket then i.packet else []
  guard (r.hot.length < niche && r.extra.length + ws.length ≤ niche)
  guard (r.envs.length == r.hot.length)
  guard (i.inputs.all fun j => j < r.hot.length)
  guard (i.aux.all fun w => w ≤ niche)
  guard (i.ty.core < niche && i.ty.env < niche && i.data < 2 ^ 64)
  let d := if i.op.isPacket then r.extra.length + ws.length * 2 ^ 32 else i.data
  return ⟨r.hot ++ [⟨i.op.code, d, i.ty.core⟩], r.extra ++ ws, r.envs ++ [i.ty.env]⟩

theorem unpack_start (start size : Nat) (hs : start < 2 ^ 32) :
    (start + size * 2 ^ 32) % 2 ^ 32 = start := by
  rw [Nat.add_mul_mod_self_right, Nat.mod_eq_of_lt hs]

theorem unpack_length (start size : Nat) (hs : start < 2 ^ 32) :
    (start + size * 2 ^ 32) / 2 ^ 32 = size := by
  rw [Nat.add_mul_div_right _ _ (by decide), Nat.div_eq_of_lt hs, Nat.zero_add]

def Inst.a (i : Inst) (j : Nat) : Nat := i.aux[j]?.getD niche

def Inst.packed? (i : Inst) : Option (Nat × Nat) := do
  let width ← i.aux[1]?
  let limbs := i.aux.drop 2
  guard (limbs.length == (width + 31) / 32)
  let bits := limbs.foldr (fun w v => w + 2 ^ 32 * v) 0
  guard (bits < 2 ^ width)
  return (width, bits)

/-- Arity and structural checks from views.fl, before pool and scope checks. -/
def Inst.shape (i : Inst) : Bool :=
  let n := i.inputs.length
  let m := i.aux.length
  let indexOk : Bool := i.a 0 < niche
  let scalar := n == 0 && m == 0
  match i.op with
  | .unit | .optional_absent => scalar && i.data == 0
  | .lit_bool => scalar && i.data ≤ 1
  | .lit_char | .lit_str | .lit_sym | .local | .fn_ref | .static_addr | .lit_term =>
    scalar && i.data < niche
  | .lit_f16 | .lit_bf16 | .lit_f32 | .lit_f64 | .lit_i64 | .lit_u64 => scalar
  | .const_addr | .let_local | .assign_local | .field | .anon_field
  | .ptr_anon_field | .runtime_check => n == 1 && indexOk
  | .ptr_field => n == 1 && indexOk && (m == 1 || (m == 2 && i.a 1 != niche))
  | .block => i.a 0 ≤ 1 && i.a 0 ≤ n
  | .let_pattern | .match_op => n ≥ 1 && indexOk
  | .if_op => n == 2 || n == 3
  | .loop_op => n == 1 && m ≥ 2 && indexOk
  | .break_op => n ≤ 1 && indexOk
  | .continue_op => n == 0 && indexOk
  | .return_op => n ≤ 1
  | .discard_op | .unsafe_scope | .int_neg | .float_neg | .not_op
  | .address_of | .read_ptr | .optional_present | .effect_resume => n == 1
  | .enum_variant_index => n == 1 && m == 0
  | .dyn_cast =>
    n > 0 && m ≥ 6 && i.a 3 ≤ 1 && m == 5 + 2 * i.a 5 + n &&
      indexOk && i.a 1 != niche && i.a 2 != niche && i.a 4 != niche
  | .dyn_call =>
    n > 0 && m ≥ 3 + n && i.a 2 ≤ 1 && i.a 3 != 0 && indexOk && i.a 1 != niche
  | .call_direct => indexOk
  | .intrinsic_op | .builtin_op => indexOk && m == 3 && i.a 1 != niche && i.a 2 ≤ 1
  | .host_op => indexOk && m == 4 && i.a 1 != niche && i.a 3 ≤ 1
  | .variant_unit => indexOk && m == 2 && n == 0
  | .variant_op => indexOk && m == 2 && n > 0
  | .union_init => indexOk && m == 1 && n == 1
  | .call_indirect | .closure | .effect_computation | .effect_run => n ≥ 1
  | .effect_handle => n ≥ 1 && m ≥ 2 && i.a 0 * 7 + i.a 1 * 2 + 2 ≤ m
  | .cleanup_scope => n ≥ 2 && m < n
  | .tuple | .array | .anon_record => true
  | .record => indexOk && (m == 1 || i.packed?.isSome)
  | .unary_conv =>
    n == 1 && indexOk && (m == 1 || ([0, 1, 3].contains (i.a 0) && i.packed?.isSome))
  | .int_binary | .float_binary | .scalar_cmp | .bit_eq | .and_op | .or_op
  | .bit_index | .bit_concat | .write_ptr | .ptr_elem => n == 2 && m ≥ 2
  | .bit_slice => n == 1 && m == 2 && i.a 0 < i.a 1
  | .bit_window => n == 3
  | .assign_place => n ≥ 1 && indexOk
  | .bit_assign => n == 1 && indexOk && m == 6 + 2 * i.a 3
  | .bit_update => n ≥ 1 && indexOk && m ≥ 5 + 2 * i.a 3
  | .bit_write_ptr => n ≥ 2
  | .error_wrap => n == 1 && m == 2 && i.a 0 ≤ 3 && i.a 1 ≤ 2
  | .error_elim =>
    n ≥ 3 && ((m == 1 && i.a 0 == 0 && n == 3) || (m ≥ 4 && i.a 0 == 1))
  | .effect_request =>
    m == 6 && indexOk && i.a 1 ≤ 3 && i.a 2 ≤ 0xffffff && i.a 4 != niche && i.a 5 != niche
  | .drop_call | .drop_trait_object | .drop_call_ptr =>
    n == 0 && m ≥ 7 && (m == 7 || i.op == .drop_call_ptr || i.a 1 == i.a 7) &&
      indexOk && i.a 2 ≤ 1 && i.a 4 ≤ 1 && i.a 5 + i.a 6 ≤ niche
  | .effect_using => n == 4 && m == 0

inductive Passing where
  | value | reference | noRebind
  deriving Repr, BEq

structure Argument where
  source : Nat
  parameter : Nat
  passing : Passing
  defaulted : Bool
  deriving Repr

structure Invocation where
  args : List Argument
  environments : List Nat
  bindings : List Nat
  instanceTypes : List Ty
  runtime : Nat
  deliveries : Nat × Nat
  deriving Repr

def parseArgument (count : Nat) (srcFlag : Nat × Nat) : Option Argument := do
  let (src, flag) := srcFlag
  let dest := flag / 256
  guard (dest < count && flag % 256 < 8)
  let mode ← match flag % 4 with
    | 0 => some Passing.value
    | 1 => some Passing.reference
    | 2 => some Passing.noRebind
    | _ => none
  return ⟨src, dest, mode, flag % 256 ≥ 4⟩

def Inst.invocation? (i : Inst) : Option Invocation := do
  let (ids, words) ← match i.op with
    | .call_direct => some (i.inputs, i.aux.drop 1)
    | .call_indirect => some (i.inputs.drop 1, i.aux)
    | _ => none
  let ordinary :: environment :: bound :: payload := words | none
  guard (ordinary + environment == ids.length)
  guard (ordinary + bound < payload.length)
  let args ← ((ids.take ordinary).zip (payload.take ordinary)).mapM (parseArgument ordinary)
  let positions := args.map Argument.parameter
  guard (positions.eraseDups.length == ordinary)
  let bindings := (payload.drop ordinary).take bound
  let k :: rest := payload.drop (ordinary + bound) | none
  guard (rest.length == k * 2 + 1 || rest.length == k * 2 + 3)
  let types ← (List.range k).mapM fun j => do
    let c ← rest[j * 2]?
    let e ← rest[j * 2 + 1]?
    guard (c < niche && e < niche)
    return Ty.mk c e
  let runtime :: ds := rest.drop (k * 2) | none
  guard (runtime < niche)
  let deliveries ← match ds with
    | [] => some (0, 0)
    | [start, size] => if start + size ≤ niche then some (start, size) else none
    | _ => none
  return ⟨args, ids.drop ordinary, bindings, types, runtime, deliveries⟩

/-- Source evaluation produces a list in source order. Only now put each
value at its formal position, preserving defaulted argument effects. -/
def Invocation.arrange (call : Invocation) (vs : List Value) : Option (List Value × List Value) := do
  let n := call.args.length
  guard (vs.length == n + call.environments.length)
  let pairs := (call.args.map Argument.parameter).zip (vs.take n)
  let ordered ← (List.range n).mapM fun j => pairs.lookup j
  return (ordered, vs.drop n)

structure Capture where
  slot : Nat
  ty : Ty
  initial : Option Nat
  deriving Repr

def Inst.closure? (i : Inst) : Option (List Nat × List Capture) := do
  guard (i.op == .closure)
  let n :: ws := i.aux | none
  let k :: rest := ws.drop n | none
  guard (rest.length == k * 4)
  let captures ← (List.range k).mapM fun j => do
    let slot ← rest[j * 4]?
    let c ← rest[j * 4 + 1]?
    let e ← rest[j * 4 + 2]?
    let pos ← rest[j * 4 + 3]?
    guard (pos != 0 && (pos == niche || pos < i.inputs.length))
    return Capture.mk slot ⟨c, e⟩ (if pos == niche then none else some (pos - 1))
  return (ws.take n, captures)

inductive EffectABI where
  | direct | directPassing | capturing | asyncRequest
  deriving Repr, BEq, DecidableEq

def EffectABI.decode (w : Nat) : Option EffectABI :=
  match w with
  | 0 => some .direct
  | 1 => some .directPassing
  | 3 => some .asyncRequest
  | _ => if w % 256 == 2 then some .capturing else none

structure Arm where
  pat : Nat
  condition : Option Nat
  body : Nat
  deriving Repr

structure Slot where
  op : Nat
  arity : Nat
  abi : EffectABI
  captureIndex : Option Nat
  fallback : Option Nat
  signature : Ty
  arms : List Arm
  deriving Repr

def optionalId (n : Nat) : Option Nat := if n == niche then none else some n

def parseSlots (inputs : List Nat) : Nat → List Nat → Option (List Slot)
  | 0, [] => some []
  | n+1, op :: arity :: abi :: fb :: core :: env :: k :: ws => do
    guard (k * 3 ≤ ws.length && op < niche && core < niche && env < niche)
    let mode ← EffectABI.decode abi
    let arms ← (List.range k).mapM fun j => do
      let pat ← ws[j * 3]?
      let check ← ws[j * 3 + 1]?
      let branch ← ws[j * 3 + 2]?
      guard (check != 0 && branch != 0)
      let condition ← if check == niche then some none else some <$> inputs[check]?
      let body ← inputs[branch]?
      return Arm.mk pat condition body
    let tail ← parseSlots inputs n (ws.drop (k * 3))
    let idx := if abi < 256 then none else some (abi / 256 - 1)
    return ⟨op, arity, mode, idx, optionalId fb, ⟨core, env⟩, arms⟩ :: tail
  | _, _ => none

def Inst.slots? (i : Inst) : Option (List Slot × List (Nat × Nat)) := do
  guard (i.op == .effect_handle)
  let n :: forwarded :: ws := i.aux | none
  guard (7 * n + 2 * forwarded ≤ ws.length)
  let pos := ws.length - 2 * forwarded
  let slots ← parseSlots i.inputs n (ws.take pos)
  let links ← (List.range forwarded).mapM fun j => do
    let src ← ws[pos + 2 * j]?
    let dst ← ws[pos + 2 * j + 1]?
    return (src, dst)
  return (slots, links)

end Flurry.Neo.IIR
