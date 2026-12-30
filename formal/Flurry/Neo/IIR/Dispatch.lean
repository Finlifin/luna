import Flurry.Neo.IIR.Packet

namespace Flurry.Neo.IIR

inductive Decision where
  | fail
  | leaf (body : Nat)
  | bind (pattern next : Nat)
  | subject (inst next : Nat)
  | branch (condition yes no : Nat)
  | literal (bits yes no : Nat)
  | tags (impl : Option Nat) (domain : Nat) (targets : List (Nat × Nat)) (fallback : Option Nat)
  deriving Repr

structure Branch where
  path : List Nat
  pattern : Option Nat
  decision : Decision
  deriving Repr

/-- Decode dispatch.fl's local postorder decision graph. Branch operands
are packet-relative indices. The scrutinee itself is operand zero. -/
def decision? (u : IirUnit) (i : Inst) (index : Nat) : Option Branch := do
  let n := i.a 1
  guard (i.op == .match_op && n == i.a 0 + 1 && index < n && n + 3 ≤ i.aux.length)
  let start := i.a (3 + index)
  let stop := if index + 1 == n then i.aux.length else i.a (4 + index)
  guard (n + 3 ≤ start && start + 5 ≤ stop && stop ≤ i.aux.length)
  let kind :: f :: b :: pid :: size :: words := (i.aux.drop start).take (stop - start) | none
  guard ((f == niche || f < index) && (b == niche || b < index))
  guard (size ≤ words.length && (pid == niche || pid < u.patterns.length))
  let path := words.take size
  let d : Option Decision := match kind, words.drop size with
    | 0, [] => do
      guard (f == niche && b == niche)
      return Decision.fail
    | 1, [arg] => do
      guard (f == niche && b == niche)
      return Decision.leaf (← i.inputs[arg]?)
    | 2, args => do
      guard (b == niche && f < index)
      let pat ← u.patterns[pid]?
      if pat.op == 20 then
        let [arg] := args | none
        return Decision.subject (← i.inputs[arg]?) f
      guard args.isEmpty
      return Decision.bind pid f
    | 3, [arg] => do
      guard (f < index && b < index)
      let cond ← i.inputs[arg]?
      guard ((← u.ty? cond).core == 2)
      return Decision.branch cond f b
    | 4, [lo, hi] => do
      guard (pid != niche && f < index && b < index)
      return Decision.literal (hi * 2 ^ 32 + lo) f b
    | 5, impl :: domain :: k :: rest => do
      guard (pid != niche && f == niche && k > 0 && rest.length == 2*k)
      guard ((domain != 0 && k == domain) == (b == niche))
      let targets ← (List.range k).mapM fun j => do
        let tag ← rest[2*j]?
        let next ← rest[2*j + 1]?
        guard (next < index && (domain == 0 || tag < domain))
        return (tag, next)
      guard ((targets.map Prod.fst).eraseDups.length == k)
      return Decision.tags (optionalId impl) domain targets (optionalId b)
    | _, _ => none
  return ⟨path, optionalId pid, ← d⟩

def validSwitch (u : IirUnit) (i : Inst) : Bool :=
  i.a 2 ≤ 1 && i.a 1 == i.a 0 + 1 && i.a 1 + 3 ≤ i.aux.length &&
    match (List.range (i.a 1)).mapM (decision? u i) with
    | none => false
    | some branches =>
      (branches.any fun b => match b.decision with | .fail => true | _ => false) == (i.a 2 == 0)

/-- Logical aggregate encoding. The layout and ABI can still use a
niche or an out-of-band discriminant. -/
def tagged (tag : Nat) (payload : Value) : Value := .aggregate [.bits 32 tag, payload]

def untag : Value → Option (Nat × Value)
  | .aggregate [.bits 32 tag, payload] => some (tag, payload)
  | _ => none

@[simp] theorem untag_tagged (t : Nat) (v : Value) :
    untag (tagged t v) = some (t, v) := rfl

def field? (v : Value) (j : Nat) : Option Value :=
  match v with
  | .aggregate fields => fields[j]?
  | _ => none

def projectPath (subjects : List (Nat × Value)) : List Nat → Value → Option Value
  | [], v => some v
  | j :: rest, v => do
    if j != niche then return ← projectPath subjects rest (← field? v j)
    let k :: owner :: tag :: field :: tail := rest | none
    let x ← match k with
      | 20 => subjects.lookup owner
      | 3 | 6 | 10 | 11 => do
        let (t, payload) ← untag v
        guard (t == tag || tag == niche)
        if field == niche then some payload else field? payload field
      | 12 | 13 => field? v field
      | _ => none
    projectPath subjects tail x

def updateField (value : Value) : List Nat → Value → Option Value
  | [], _ => some value
  | j :: rest, .aggregate xs => do
    let child ← xs[j]?
    let updated ← updateField value rest child
    return .aggregate (xs.set j updated)
  | _ :: _, _ => none

def stepsToFields : List Nat → Option (List Nat)
  | [] => some []
  | _ :: idx :: tail => List.cons idx <$> stepsToFields tail
  | [_] => none

abbrev Bindings := List (Nat × Value)

def bindPattern (u : IirUnit) : Nat → Nat → Value → Option Bindings
  | 0, _, _ => none
  | fuel+1, pid, v => do
    let p ← u.patterns[pid]?
    let low := p.data % 2 ^ 32
    let high := p.data / 2 ^ 32
    match p.op, v with
    | 0, _ | 1, .unit => return []
    | 2, _ =>
      guard ((← untag v).1 == 0)
      return []
    | 3, _ =>
      let (tag, payload) ← untag v
      guard (tag == 1)
      bindPattern u fuel low payload
    | 4, _ | 5, _ =>
      guard (low < u.locals.length && high < pid)
      return (low, v) :: (← bindPattern u fuel high v)
    | 7, .bits _ bits =>
      guard (bits == p.data)
      return []
    | 14, .aggregate fields =>
      guard (low == fields.length && p.extra.length == low)
      let children ← (p.extra.zip fields).mapM fun (id, x) => do
        guard (id < pid)
        bindPattern u fuel id x
      return children.flatten
    | 18, _ =>
      guard (low < pid && high < pid)
      bindPattern u fuel low v <|> bindPattern u fuel high v
    | _, _ => none

def bind? (u : IirUnit) (pat : Nat) (v : Value) : Option Bindings :=
  bindPattern u u.patterns.length pat v

/-- Row transport uses full member identity, retaining runtime environments.
The success tag is zero. Error tags start at one. -/
def remap? (oldRow newRow : List Ty) (tag : Nat) : Option Nat := do
  if tag == 0 then return 0
  let member ← oldRow[tag - 1]?
  let j ← newRow.findIdx? (fun t => t == member)
  return j + 1

def transfer? (p : Pool) (i : Inst) (src : Ty) (v : Value) : Option Value := do
  match i.a 0, i.a 1 with
  | 0, 1 =>
    let .qualified _ row ← p.kind? i.ty | none
    let j ← row.findIdx? (fun t => t == src)
    return tagged (j + 1) v
  | 1, _ =>
    let (tag, _) ← untag v
    return .bits 1 (if tag == 0 then 0 else 1)
  | 2, _ =>
    let (0, payload) ← untag v | none
    return payload
  | 3, 0 => return tagged 0 v
  | 3, 2 =>
    let (tag, payload) ← untag v
    let .qualified _ oldRow ← p.kind? src | none
    let .qualified _ newRow ← p.kind? i.ty | none
    return tagged (← remap? oldRow newRow tag) payload
  | _, _ => none

theorem remap_success (a b : List Ty) : remap? a b 0 = some 0 := rfl
example : remap? [⟨64, 1⟩, ⟨64, 2⟩] [⟨64, 2⟩, ⟨64, 1⟩] 1 = some 2 := by decide
example : remap? [⟨64, 1⟩] [⟨64, 2⟩] 1 = none := by decide

end Flurry.Neo.IIR
