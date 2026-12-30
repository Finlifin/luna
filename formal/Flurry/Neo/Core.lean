import Flurry.Neo.Memory

namespace Flurry.Neo

inductive Arch where
  | x86_64 | aarch64
  deriving DecidableEq, Repr, Inhabited

inductive Value where
  | unit
  | bits (width value : Nat)
  | ptr (p : Ptr)
  | aggregate (fields : List Value)
  | symbol (id : Nat)
  deriving Repr, Inhabited

inductive Fault where
  | invalidIR | badType | bounds | overflow | divisionByZero | invalidMemory
  | unreachable | badCall | badResume | unsupported | abort
  deriving DecidableEq, Repr, Inhabited

inductive Event where
  | external (symbol : Nat) (args : List Value) (result : Value)
  | request (effect op : Nat) (args : List Value)
  | resume (token : Nat) (arg : Value)
  | abandon (token : Nat)
  | cleanup (id : Nat)
  | volatileRead (p : Ptr) (width value : Nat)
  | volatileWrite (p : Ptr) (width value : Nat)
  | atomic (thread object op order oldValue newValue : Nat)
  | system (id : Nat) (args : List Value)
  deriving Repr, Inhabited

abbrev Trace := List Event

inductive Exit where
  | returned (v : Value)
  | error (row tag : Nat) (payload : Value)
  | trapped (reason : Fault)
  deriving Repr, Inhabited

structure Input where
  args : List Value := []
  mem : Memory := Memory.empty
  env : List Value := []

structure Outcome where
  exit : Exit
  mem : Memory
  trace : Trace := []

/-- A transition can emit zero, one or several observations. -/
structure Machine (σ : Type) where
  initial : Input → σ → Prop
  step : σ → Trace → σ → Prop
  final : σ → Exit → Memory → Prop

end Flurry.Neo
