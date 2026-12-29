import Flurry.Neo.Runtime.Stack

/-!
The list spine is the checked, acyclic projection of the DropNode.prev chain.
It is ordered from cleanup_head down. Native assembly stops on null and skips
a null thunk. The fallible library helper has a different missing-stop rule.
We expose callback invocations before interpreting the callback bodies.
-/
namespace Flurry.Neo.Runtime

inductive Kind where
  | drop | boundary | barrier | unknown (raw : Nat)
  deriving DecidableEq, Repr

def decodeKind : Nat → Kind
  | 0 => .drop
  | 1 => .boundary
  | 2 => .barrier
  | n => .unknown n

structure Node where
  addr : Nat
  kind : Kind
  thunk : Nat := 0
  frame : Nat := 0
  mask : Nat := 0
  deriving DecidableEq, Repr

def readNode (m : Memory) (p : Ptr) : Option (Nat × Node) := do
  let prev ← loadField m p .drop 0
  let thunk ← loadField m p .drop 1
  let frame ← loadField m p .drop 2
  let mask ← loadField m p .drop 3
  let kind ← loadField m p .drop 4
  return (prev, ⟨p.addr, decodeKind kind, thunk, frame, mask⟩)

/-- Explicit representation check for the intrusive spine, including absence
of cycles. The supplied pointer list is a certificate of generation identity. -/
def chainAt (m : Memory) (head : Nat) (ps : List Ptr) : Option (List Node) := do
  guard (ps.map Ptr.addr).Nodup
  let rows ← ps.mapM (readNode m)
  let addresses := ps.map Ptr.addr
  guard (head :: rows.map Prod.fst = addresses ++ [0])
  return rows.map Prod.snd

/-- One invocation contains the exact three machine arguments and the address
of the record whose live mask was consumed. -/
structure Invocation where
  node : Nat
  target : Nat
  frame : Nat
  mask : Nat
  context : Nat
  deriving DecidableEq, Repr

def Node.call (n : Node) (ctx : Nat) : Invocation :=
  ⟨n.addr, n.thunk, n.frame, n.mask, ctx⟩

def Node.live (n : Node) : Bool := decide (n.mask ≠ 0 ∧ n.thunk ≠ 0)

def Node.calls (n : Node) (ctx : Nat) : List Invocation :=
  if n.live then [n.call ctx] else []

inductive Stop where
  | finished | boundary | barrier
  deriving DecidableEq, Repr

structure Walk where
  cleared : List Node
  calls : List Invocation
  rest : List Node
  reason : Stop
  deriving DecidableEq, Repr

def Walk.prepend (x : Walk) (n : Node) (ctx : Nat) : Walk :=
  {x with cleared := {n with mask := 0} :: x.cleared, calls := n.calls ctx ++ x.calls}

/-- Emits the primitive's ordered obligations. A trapped walk keeps the
already popped part. No drops are replayed when a later barrier traps. -/
def walk (ctx : Nat) (stop : Option Nat) : List Node → Walk
  | [] => ⟨[], [], [], .finished⟩
  | n :: ns =>
    if stop = some n.addr then ⟨[], [], n :: ns, .finished⟩
    else match n.kind with
      | .drop => (walk ctx stop ns).prepend n ctx
      | .boundary => ⟨[], [], n :: ns, .boundary⟩
      | .barrier | .unknown _ => ⟨[], [], n :: ns, .barrier⟩

theorem walk_partition (ctx : Nat) (stop : Option Nat) (ns : List Node) :
    (walk ctx stop ns).cleared.map Node.addr ++ (walk ctx stop ns).rest.map Node.addr =
      ns.map Node.addr := by
  induction ns with
  | nil => rfl
  | cons n ns ih =>
    by_cases h : stop = some n.addr
    · simp [walk, h]
    · cases hk : n.kind <;> simp [walk, h, hk, Walk.prepend, ih]

theorem walk_clears (ctx : Nat) (stop : Option Nat) (ns : List Node) :
    ∀ n ∈ (walk ctx stop ns).cleared, n.mask = 0 := by
  induction ns with
  | nil => simp [walk]
  | cons n ns ih =>
    by_cases h : stop = some n.addr
    · simp [walk, h]
    · cases hk : n.kind <;> simp [walk, h, hk, Walk.prepend, ih]

/-- Every invocation is selected exactly in chain order, and the remainder
cannot include its node when the input is a valid intrusive chain. -/
theorem walk_sublist (ctx : Nat) (stop : Option Nat) (ns : List Node) :
    List.Sublist ((walk ctx stop ns).calls.map Invocation.node ++
      (walk ctx stop ns).rest.map Node.addr) (ns.map Node.addr) := by
  induction ns with
  | nil => exact .slnil
  | cons n ns ih =>
    by_cases h : stop = some n.addr
    · simpa [walk, h] using List.Sublist.refl ((n :: ns).map Node.addr)
    · cases hk : n.kind with
      | drop =>
        by_cases hl : n.live = true
        · simpa [walk, h, hk, Walk.prepend, Node.calls, hl, Node.call] using
            List.Sublist.cons_cons n.addr ih
        · simpa [walk, h, hk, Walk.prepend, Node.calls, hl] using List.Sublist.cons n.addr ih
      | _ => simpa [walk, h, hk] using List.Sublist.refl ((n :: ns).map Node.addr)

theorem callback_once {ns : List Node} (unique : (ns.map Node.addr).Nodup)
    (ctx : Nat) (stop : Option Nat) :
    ((walk ctx stop ns).calls.map Invocation.node ++
      (walk ctx stop ns).rest.map Node.addr).Nodup :=
  unique.sublist (walk_sublist ctx stop ns)

theorem walk_drops (ctx : Nat) (ns tail : List Node)
    (hd : ∀ n ∈ ns, n.kind = .drop) :
    walk ctx none (ns ++ tail) =
      { walk ctx none tail with
        cleared := ns.map (fun n => {n with mask := 0}) ++ (walk ctx none tail).cleared
        calls := ns.flatMap (fun n => n.calls ctx) ++ (walk ctx none tail).calls } := by
  induction ns with
  | nil => simp
  | cons n ns ih =>
    have hn := hd n (by simp)
    have hs : ∀ i ∈ ns, i.kind = .drop := fun i hi => hd i (by simp [hi])
    simp [walk, hn, ih hs, Walk.prepend, List.append_assoc]

theorem barrier_retained (ctx : Nat) (ns tail : List Node) (b : Node)
    (hd : ∀ n ∈ ns, n.kind = .drop) (hb : b.kind = .barrier) :
    let w := walk ctx none (ns ++ b :: tail)
    w.reason = .barrier ∧ w.rest = b :: tail ∧ w.calls = ns.flatMap (fun n => n.calls ctx) := by
  simp [walk_drops ctx ns (b :: tail) hd, walk, hb]

/-- Writes required before a callback can reenter the context.
The caller supplies the checked head and its predecessor, including null. -/
def unlink (m : Memory) (ctx node : Ptr) (prev : Nat) : Option Memory := do
  guard ((← loadField m ctx .context 0) = node.addr)
  guard ((← loadField m node .drop 0) = prev)
  guard ((← loadField m node .drop 4) = 0)
  let m' ← storeField m ctx .context 0 prev
  storeField m' node .drop 3 0

def invokeAll (invoke : Invocation → Memory → Option (Memory × Trace)) :
    List Invocation → Memory → Option (Memory × Trace)
  | [], m => some (m, [])
  | i :: rest, m => do
    let (m', t) ← invoke i m
    let (m'', u) ← invokeAll invoke rest m'
    return (m'', Event.cleanup i.node :: (t ++ u))

structure OwnedStack where
  token : Nat
  innerContext : Nat
  lease : Lease
  nodes : List Node
  deriving DecidableEq, Repr

inductive CancelAction where
  | drop (call : Invocation)
  | retire (token : Nat) (snapshot : Lease)
  deriving DecidableEq, Repr

structure Cancellation where
  actions : List CancelAction
  trapped : Bool
  deriving DecidableEq, Repr

def retireOne (s : OwnedStack) : Cancellation :=
  let w := walk s.innerContext none s.nodes
  let drops := w.calls.map CancelAction.drop
  if w.reason = .barrier then ⟨drops, true⟩
  else ⟨drops ++ [.retire s.token s.lease], false⟩

def Cancellation.thenDo (x y : Cancellation) : Cancellation :=
  if x.trapped then x else ⟨x.actions ++ y.actions, y.trapped⟩

/-- synth_flurry_cont_cancel receives outermost first. Child cancellation is
a call before unwind of the current inner context, including on failure. -/
def cancel : List OwnedStack → Cancellation
  | [] => ⟨[], false⟩
  | s :: children => (cancel children).thenDo (retireOne s)

theorem child_trap_stops_parent (s : OwnedStack) {children : List OwnedStack}
    (h : (cancel children).trapped = true) :
    cancel (s :: children) = cancel children := by simp [cancel, Cancellation.thenDo, h]

def CancelAction.retired : CancelAction → List Nat
  | .drop _ => []
  | .retire k _ => [k]

theorem drops_no_retire (xs : List Invocation) :
    (xs.map CancelAction.drop).flatMap CancelAction.retired = [] := by
  induction xs with
  | nil => rfl
  | cons _ _ ih => simp [CancelAction.retired, ih]

theorem success_order (ss : List OwnedStack) (ok : (cancel ss).trapped = false) :
    (cancel ss).actions.flatMap CancelAction.retired = ss.reverse.map OwnedStack.token := by
  induction ss with
  | nil => rfl
  | cons s ss ih =>
    cases hc : (cancel ss).trapped with
    | true => simp [cancel, Cancellation.thenDo, hc] at ok
    | false =>
      have order := ih hc
      by_cases barrier : (walk s.innerContext none s.nodes).reason = .barrier
      · simp [cancel, Cancellation.thenDo, hc, retireOne, barrier] at ok
      · simp [cancel, Cancellation.thenDo, hc, retireOne, barrier, List.flatMap_append,
          order, drops_no_retire, CancelAction.retired]

theorem successful_retirements_unique (ss : List OwnedStack)
    (ok : (cancel ss).trapped = false) (fresh : (ss.map OwnedStack.token).Nodup) :
    ((cancel ss).actions.flatMap CancelAction.retired).Nodup := by
  rw [success_order ss ok, List.map_reverse]
  unfold List.Nodup at *
  exact List.pairwise_reverse.mpr (List.Pairwise.imp (fun h => Ne.symm h) fresh)

end Flurry.Neo.Runtime
