import Flurry.Neo.Runtime.Stack
import Flurry.Neo.ABI.Registers

/-!
Effect request port, with the evidence and argument conventions in
flow_ir/src/native_lower_calls.fl. Calls return through explicit addresses.
The declaration/term hasher is an input. No injectivity principle for
truncated hashes is used. The source operation and hash have separate roles.
-/
namespace Flurry.Neo.Runtime

inductive Mode where
  | direct | passing | capturing | spawn
  deriving DecidableEq, Repr

def Mode.decode : Nat → Option Mode
  | 0 => some .direct
  | 1 => some .passing
  | 2 => some .capturing
  | 3 => some .spawn
  | _ => none

def Mode.captures : Mode → Bool
  | .capturing => true
  | _ => false

def key (digest : Nat) : Nat :=
  let low := digest % (2^64)
  if low = 0 then 1 else low

theorem key_range (digest : Nat) : 0 < key digest ∧ key digest < 2^64 := by
  have := Nat.mod_lt digest (show 0 < 2^64 by decide)
  dsimp only [key]
  split <;> omega

structure Operation where
  decl : Nat
  args : Nat
  deriving DecidableEq, Repr

structure Binding where
  address : Nat
  operation : Operation
  tag : Nat
  entry : Nat
  env : Nat
  outer : Nat
  owner : Nat
  deriving DecidableEq, Repr

/-- A mismatch here is a validation failure even if native lookup by tag
would succeed. Check this on the transitive evidence reachable at a site. -/
def Faithful (digest : Operation → Nat) (ops : List Operation) : Prop :=
  ∀ i ∈ ops, ∀ j ∈ ops, key (digest i) = key (digest j) → i = j

def find (tag : Nat) : List Binding → Option Binding
  | [] => none
  | b :: bs => if b.tag = tag then some b else find tag bs

def findDecl (op : Operation) : List Binding → Option Binding
  | [] => none
  | b :: bs => if b.operation = op then some b else findDecl op bs

theorem lookup_correct (digest : Operation → Nat) (op : Operation) (bs : List Binding)
    (hk : ∀ b ∈ bs, b.tag = key (digest b.operation))
    (hf : Faithful digest (op :: bs.map Binding.operation)) :
    find (key (digest op)) bs = findDecl op bs := by
  induction bs with
  | nil => rfl
  | cons b bs ih =>
    have hb := hk b (by simp)
    have ht : b.tag = key (digest op) ↔ b.operation = op := by
      rw [hb]
      exact ⟨hf b.operation (by simp) op (by simp), fun h => by rw [h]⟩
    have hsub : ∀ o ∈ op :: bs.map Binding.operation, o ∈ op :: (b :: bs).map Binding.operation := by
      intro o h
      simp only [List.map_cons, List.mem_cons] at h ⊢
      exact Or.imp_right Or.inr h
    have he := ih (fun i hi => hk i (by simp [hi]))
      (fun i hi j hj => hf i (hsub i hi) j (hsub j hj))
    simp only [find, findDecl, ht, he]

/-- A local binding cache must stop at a context change. A miss transfers
control to dynamic lookup with the complete evidence head. -/
def localLookup (ctx tag : Nat) : List Binding → Option Binding
  | [] => none
  | b :: bs =>
    if b.owner ≠ ctx then none
    else if b.tag = tag then some b else localLookup ctx tag bs

theorem local_hit (ctx tag : Nat) (bs suffix : List Binding) (b : Binding)
    (h : localLookup ctx tag bs = some b) :
    find tag (bs ++ suffix) = some b := by
  induction bs with
  | nil => simp [localLookup] at h
  | cons x xs ih =>
    by_cases hc : x.owner = ctx
    · by_cases ht : x.tag = tag
      · simpa [localLookup, hc, ht, find] using h
      · simpa [find, ht] using ih (by simpa [localLookup, hc, ht] using h)
    · simp [localLookup, hc] at h

structure Arg where
  bytes : Nat
  value : Value

inductive Cell where
  | uninitialized
  | stored (n : Nat) (v : Value)
  | address (v : Value)

def cell (a : Arg) : Cell :=
  if a.bytes > 8 then .address a.value
  else if a.bytes = 0 then .uninitialized
  else .stored a.bytes a.value

def unpack : Cell → Value
  | .uninitialized => .unit
  | .stored _ v | .address v => v

def canonicalArg (a : Arg) : Value := if a.bytes = 0 then .unit else a.value

theorem cell_roundtrip (a : Arg) : unpack (cell a) = canonicalArg a := by
  by_cases h : a.bytes = 0
  · simp [h, cell, unpack, canonicalArg]
  · by_cases k : a.bytes > 8 <;> simp [h, k, cell, unpack, canonicalArg]

theorem pack_order (args : List Arg) :
    (args.map cell).map unpack = args.map canonicalArg := by
  induction args with
  | nil => rfl
  | cons a args ih => simp only [List.map_cons, cell_roundtrip, ih]

/-- The word shortcut in lowering is available only for one lexical
direct argument. The array slot is allocated even for arity zero. -/
inductive Packed where
  | word (v : Value)
  | array (slotBytes : Nat) (cells : List Cell)

def pack (mode : Mode) (lexicalWord : Bool) (args : List Arg) : Option Packed :=
  if mode = .direct ∧ lexicalWord = true then
    match args with
    | [a] => some (.word a.value)
    | _ => none
  else some (.array (8 * max 1 args.length) (args.map cell))

structure Arm where
  entry : Nat
  env : Nat
  context : Nat
  arguments : Nat
  contCell : Nat
  output : Nat
  visibleHead : Nat
  savedHead : Nat
  deriving DecidableEq, Repr

def Arm.words (a : Arm) : List Nat :=
  [a.env, a.context, a.arguments, a.contCell, a.output]

def armLocations (cc : ABI.Conv) : List ABI.Location :=
  (List.range 5).map (ABI.gpLocation cc)

theorem arm_call_registers (p : ABI.Platform) :
    armLocations (p.resolve .flurryFast) = armLocations (p.resolve .cAbi) ∧
    ABI.gpStackSize (p.resolve .flurryFast) 5 = 0 := by
  cases p <;> decide

structure Request where
  effect : Nat
  operation : Operation
  digest : Nat
  mode : Mode
  args : List Arg
  argsPtr : Nat
  output : Nat
  answerBytes : Nat

def Request.event (r : Request) : Event :=
  .request r.effect r.operation.decl (r.args.map canonicalArg)

inductive Delivery where
  | load (address bytes : Nat)
  | call (arm : Arm)
  | suspend (context argsPtr slot bytes opKey : Nat)
  | missing
  deriving DecidableEq, Repr

def invokeArm (b : Binding) (ctx head args token out : Nat) : Arm :=
  ⟨b.entry, b.env, ctx, args, token, out, b.outer, head⟩

def dispatch (ctx head : Nat) (bindings : List Binding) (r : Request) : Delivery :=
  if r.mode.captures then .suspend ctx r.argsPtr r.output r.answerBytes (key r.digest)
  else match find (key r.digest) bindings with
    | none => .missing
    | some b =>
      if r.mode = .passing then .load b.entry r.answerBytes
      else .call (invokeArm b ctx head r.argsPtr 0 r.output)

theorem spawn_without_capture {r : Request} (h : r.mode = .spawn)
    {bs : List Binding} {b : Binding} (hit : find (key r.digest) bs = some b) (ctx head : Nat) :
    dispatch ctx head bs r = .call (invokeArm b ctx head r.argsPtr 0 r.output) := by
  simp [dispatch, h, Mode.captures, hit]

theorem passing_reads_entry {r : Request} (h : r.mode = .passing)
    {bs : List Binding} {b : Binding} (hit : find (key r.digest) bs = some b) (ctx head : Nat) :
    dispatch ctx head bs r = .load b.entry r.answerBytes := by
  simp [dispatch, h, Mode.captures, hit]

inductive CaptureDispatch where
  | done
  | trap
  | forward (ctx k : Nat)
  | localArm (arm : Arm)
  deriving DecidableEq, Repr

def captureDispatch (ctx head k tokenSlot args out tag : Nat)
    (bs : List Binding) : CaptureDispatch :=
  if k = 0 then .done
  else if k = 1 then .trap
  else match find tag bs with
    | none => .trap
    | some b =>
      if b.owner = ctx then .localArm (invokeArm b ctx head args tokenSlot out)
      else .forward ctx k

/-- The first word records preparation for continue. The second word is
the schedule's affine obligation. Moving a token does not prepare it. -/
structure TokenSlot where
  retained : Nat
  owned : Bool
  deriving DecidableEq, Repr

inductive SlotExit where
  | drive | abort | transferred
  deriving DecidableEq, Repr

def onArmExit (t : TokenSlot) : SlotExit :=
  if t.retained = 0 then .drive else if t.owned then .abort else .transferred

theorem unprepared_transfer {k : Nat} (h : k ≠ 0) :
    onArmExit ⟨k, false⟩ = .transferred ∧ onArmExit ⟨k, true⟩ = .abort := by
  simp [onArmExit, h]

theorem prepared_priority (owned : Bool) : onArmExit ⟨0, owned⟩ = .drive := rfl

end Flurry.Neo.Runtime
