import Flurry.Neo.Runtime.Async
import Flurry.Neo.IIR.Packet
import Flurry.Neo.ABI.Delivery
import Flurry.Neo.Pipeline.Simulation

/-!
Boundary validation for one effect request. Actual values have been evaluated
in input order. Pointers in the register-level model are addresses, never
a licence to read from the pointed-to region. An arm implementation sees
the original memory and must check its own accesses.
-/
namespace Flurry.Neo.Runtime

def requestMode : IIR.EffectABI → Mode
  | .direct => .direct
  | .directPassing => .passing
  | .capturing => .capturing
  | .asyncRequest => .spawn

theorem mode_agreement (n : Nat) (h : n ≤ 3) :
    Mode.decode n = (IIR.EffectABI.decode n).map requestMode := by
  have : n = 0 ∨ n = 1 ∨ n = 2 ∨ n = 3 := by omega
  rcases this with rfl | rfl | rfl | rfl <;> rfl

/-- A validation adapter. The supplied allowed row has already been
instantiated, including the signature environment. The allowed row slot is
independent of the monomorphized operation's term arguments. -/
structure RequestSite where
  request : Request
  signature : IIR.Ty
  slot : Nat

def lowerRequest (digest : Operation → Nat) (i : IIR.Inst)
    (row : List (Nat × IIR.Ty)) (actuals : List Arg)
    (argsPtr outPtr width : Nat) : Option RequestSite := do
  guard (i.op == .effect_request && i.shape && i.inputs.length == actuals.length)
  let mode ← Mode.decode (i.a 1)
  let slot := i.a 2
  let (effect, expected) ← row[slot]?
  let signature : IIR.Ty := ⟨i.a 4, i.a 5⟩
  guard (signature == expected)
  let op : Operation := ⟨i.a 0, i.a 3⟩
  let r : Request := ⟨effect, op, digest op, mode, actuals, argsPtr, outPtr, width⟩
  return ⟨r, signature, slot⟩

def Arm.operands (a : Arm) : List Value := a.words.map (Value.bits 64)

/-- Physical register handoff for the five private thunk arguments. -/
def Arm.roundtrip (a : Arm) (p : ABI.Platform) (f : ABI.Frame) : Option (List Value) :=
  let sender := armLocations (p.resolve .flurryFast)
  let receiver := armLocations (p.resolve .cAbi)
  ABI.unmarshal (ABI.marshal f sender a.operands) receiver

theorem arm_preserves_ports (a : Arm) (p : ABI.Platform) (f : ABI.Frame) :
    a.roundtrip p f = some a.operands := by
  unfold Arm.roundtrip
  rw [← (arm_call_registers p).1]
  exact ABI.word_call (p.resolve .flurryFast) f a.operands

/-- Source lookup compares declaration and argument term, unlike the
runtime loop, which compares exactly one canonical low word. -/
def sourceDispatch (ctx head : Nat) (bs : List Binding) (r : Request) : Delivery :=
  match r.mode with
  | .capturing => .suspend ctx r.argsPtr r.output r.answerBytes (key r.digest)
  | .passing =>
    match findDecl r.operation bs with
    | none => .missing
    | some b => .load b.entry r.answerBytes
  | .direct | .spawn =>
    match findDecl r.operation bs with
    | none => .missing
    | some b => .call (invokeArm b ctx head r.argsPtr 0 r.output)

structure Site where
  ctx : Nat
  head : Nat
  evidence : List Binding
  request : Request
  platform : ABI.Platform
  regs : ABI.Frame

structure Coherent (site : Site) (digest : Operation → Nat) : Prop where
  requestKey : site.request.digest = digest site.request.operation
  bindingKeys : ∀ b ∈ site.evidence, b.tag = key (digest b.operation)
  faithful : Faithful digest (site.request.operation :: site.evidence.map Binding.operation)

def Site.source (s : Site) := sourceDispatch s.ctx s.head s.evidence s.request
def Site.host (s : Site) := dispatch s.ctx s.head s.evidence s.request

theorem same_delivery {s : Site} {digest : Operation → Nat} (ok : Coherent s digest) :
    s.host = s.source := by
  have found := lookup_correct digest s.request.operation s.evidence ok.bindingKeys ok.faithful
  unfold Site.host Site.source dispatch sourceDispatch
  rw [ok.requestKey, found]
  cases s.request.mode <;> cases findDecl s.request.operation s.evidence <;> rfl

/-- Handler semantics is common to both call conventions. The statement
is parametric in the returned trace, memory, traps and errors. A missing
operation always traps. -/
structure Handlers where
  arm : Nat → Nat → List Value → Memory → Outcome → Prop
  load : Nat → Nat → Memory → Outcome → Prop
  suspend : Nat → Nat → Nat → Nat → Nat → Memory → Outcome → Prop

def perform (handlers : Handlers) (operands : Arm → Option (List Value))
    (m : Memory) (o : Outcome) : Delivery → Prop
  | .call a => ∃ args, operands a = some args ∧ handlers.arm a.entry a.visibleHead args m o
  | .load p n => handlers.load p n m o
  | .suspend ctx arg slot n tag => handlers.suspend ctx arg slot n tag m o
  | .missing => o = ⟨.trapped .badCall, m, []⟩

inductive Boundary where
  | request (m : Memory)
  | delivered (o : Outcome)

def boundaryMachine (s : Site) (handlers : Handlers) (d : Delivery)
    (operands : Arm → Option (List Value)) : Machine Boundary where
  initial i state := state = .request i.mem
  step state trace next := ∃ m o, state = .request m ∧ next = .delivered o ∧
    trace = s.request.event :: o.trace ∧ perform handlers operands m o d
  final state exit mem := ∃ o, state = .delivered o ∧ exit = o.exit ∧ mem = o.mem

def specMachine (s : Site) (handlers : Handlers) : Machine Boundary :=
  boundaryMachine s handlers s.source (fun a => some a.operands)

def hostMachine (s : Site) (handlers : Handlers) : Machine Boundary :=
  boundaryMachine s handlers s.host (fun a => a.roundtrip s.platform s.regs)

theorem request_preservation {s : Site} {digest : Operation → Nat}
    (ok : Coherent s digest) (handlers : Handlers) :
    (specMachine s handlers).Refines (hostMachine s handlers) := by
  have ports : (fun a : Arm => a.roundtrip s.platform s.regs) = (fun a => some a.operands) :=
    funext fun a => arm_preserves_ports a s.platform s.regs
  unfold hostMachine specMachine
  rw [same_delivery ok, ports]
  exact Machine.Refines.refl _

/-- An OSDC callback is allowed to run a typed destructor only through
the memory ledger. Its body is free to emit arbitrary observable events.
The address map restores a pointer's allocation identity supplied by the
registration record. It never reconstructs a generation from an integer. -/
structure DropBinding where
  node : Nat
  subject : Ptr
  token : Nat
  thunk : Nat
  frame : Nat
  mask : Nat
  children : List (Ptr × Nat)

def TypedCallback (body : Nat → Ptr → Memory → Trace → Memory → Prop)
    (d : DropBinding) (i : Invocation) (m : Memory) (trace : Trace) (m' : Memory) : Prop :=
  i.node = d.node ∧ i.target = d.thunk ∧ i.frame = d.frame ∧ i.mask = d.mask ∧
    Memory.Cleanup body ((d.subject, d.token) :: d.children) m trace m'

theorem callback_requires_live_registration
    {body : Nat → Ptr → Memory → Trace → Memory → Prop}
    {d : DropBinding} {i : Invocation} {m m' : Memory} {t : Trace}
    (h : TypedCallback body d i m t m') :
    ∃ entered fnId, m.startDrop d.subject d.token = some (entered, fnId) := by
  have run := h.2.2.2.2
  generalize d.children = children at run
  cases run with
  | invoke started _ _ _ _ _ => exact ⟨_, _, started⟩

end Flurry.Neo.Runtime
