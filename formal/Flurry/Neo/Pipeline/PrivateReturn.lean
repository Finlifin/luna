import Flurry.Neo.Flow.Graph

/-! Private return ABI computed from the entire pre-rewrite world.
See flow_ir/src/native_return_abi.fl. -/
namespace Flurry.Neo.PrivateReturn
open Flow

structure UnitInfo where
  graph : Graph
  imports : List Nat := []
  fast : Bool := true
  helper : Bool := false
  eligible : Bool := true
  variadic : Bool := false
  weak : Bool := false
  exportC : Bool := false
  noMangle : Bool := false
  testFn : Bool := false
  indirectResult : Bool := true
  resultBytes : Nat := 0

structure World where
  units : List UnitInfo
  rodataTargets : List Nat := []

structure Candidate where
  bytes : Nat
  arity : Nat
  deriving DecidableEq, Repr

def isReturn (n : Node) : Bool :=
  n.op == .early_exit || (n.op == .err_elim && n.aux.head? == some 1)

def exitBytes (n : Node) : Option Nat :=
  match n.op, n.aux with
  | .early_exit, [2, b] => some b
  | .err_elim, [1, _, _, 2, w] => if w ≤ 0x7ffffff0 then some (8+w) else none
  | _, _ => none

def permittedUse (hidden : Val) (bytes : Nat) (n : Node) : Bool :=
  if n.flags.dead || n.packet.isNone then true
  else if isReturn n then
    match n.inputs, exitBytes n with
    | [v, dst], some count => v != hidden && dst == hidden && 8 ≤ count && count ≤ bytes
    | _, _ => false
  else !n.inputs.contains hidden

def definition (u : UnitInfo) : Option Candidate := do
  guard (u.fast && !u.helper && u.eligible && !u.variadic && !u.weak &&
    !u.exportC && !u.noMangle && !u.testFn && u.indirectResult)
  guard (16 < u.resultBytes ∧ u.resultBytes ≤ 32)
  let g := u.graph
  let root ← g.region? g.root
  let some (.arg i) := root.args.head? | none
  guard (g.nodes.all (permittedUse (.arg i) u.resultBytes))
  guard (g.nodes.any fun n => !n.flags.dead && n.packet.isSome && isReturn n)
  guard (g.regions.all fun r => !r.results.contains (.arg i))
  return ⟨u.resultBytes, root.args.length⟩

def uses (g : Graph) : List Val :=
  (g.nodes.flatMap fun n => if n.flags.dead then [] else n.inputs) ++
    g.regions.flatMap Region.results

def privateCall (g : Graph) (n : Node) (c : Candidate) : Bool :=
  match n.inputs, n.aux with
  | .out i :: _, [_, 2] =>
    match g.node? i with
    | none => false
    | some dst =>
      n.inputs.length == c.arity && (uses g).count (.out i) == 1 &&
        dst.op == .stack_slot && !dst.flags.dead && !dst.flags.volatile &&
        dst.data == ((c.bytes + 7) / 8) * 8
  | _, _ => false

inductive Use where
  | unrelated | call | escape
  deriving DecidableEq, Repr

def classify (u : UnitInfo) (sym : Nat) (c : Candidate) (n : Node) : Use :=
  match n.op with
  | .fn_addr | .static_addr | .const_addr =>
    if u.imports[n.data]? = some sym then .escape else .unrelated
  | .apply_direct | .intrinsic_call | .eff_request | .eff_resume | .eff_stack_pool
  | .osdc_drop_call =>
    if n.flags.dead || (n.aux.head?.bind fun i => u.imports[i]?) != some sym then .unrelated
    else if u.fast && n.op == .apply_direct && privateCall u.graph n c then .call
    else .escape
  | _ => .unrelated

def observations (w : World) (sym : Nat) (c : Candidate) : List Use :=
  w.units.flatMap fun u => u.graph.nodes.map (classify u sym c)

def resolve (w : World) (sym : Nat) : Option Candidate :=
  match w.units.filter (fun u => u.graph.symbol == sym) with
  | [u] => definition u
  | _ => none

def admissible (w : World) (sym : Nat) (c : Candidate) : Bool :=
  let refs := observations w sym c
  !w.rodataTargets.contains sym && !refs.contains .escape && refs.contains .call

def plan (w : World) (sym : Nat) : Option Candidate := do
  let c ← resolve w sym
  if admissible w sym c then some c else none

theorem plan_sound {w : World} {sym : Nat} {c : Candidate} (h : plan w sym = some c) :
    resolve w sym = some c ∧ sym ∉ w.rodataTargets ∧
    Use.escape ∉ observations w sym c ∧ Use.call ∈ observations w sym c := by
  unfold plan at h
  cases hr : resolve w sym with
  | none => simp [hr] at h
  | some d =>
    by_cases ok : admissible w sym d = true
    · have eq : d = c := by simpa [hr, ok] using h
      subst d
      have facts : (sym ∉ w.rodataTargets ∧ Use.escape ∉ observations w sym c) ∧
          Use.call ∈ observations w sym c := by simpa [admissible] using ok
      exact ⟨rfl, facts.1.1, facts.1.2, facts.2⟩
    · simp [hr, ok] at h

theorem no_escape {w : World} {sym : Nat} {c : Candidate} (h : plan w sym = some c)
    {u : UnitInfo} (hu : u ∈ w.units) {n : Node} (hn : n ∈ u.graph.nodes) :
    classify u sym c n ≠ .escape := by
  intro bad
  apply (plan_sound h).2.2.1
  exact List.mem_flatMap.mpr ⟨u, hu, List.mem_map.mpr ⟨n, hn, bad⟩⟩

def retargetCall (p : Packet) (idx bytes : Nat) : Packet :=
  { p with inputs := p.inputs.drop 1, aux := [idx, 3, bytes] }

def retargetExit (p : Packet) (bytes : Nat) : Packet :=
  let aux := match p.aux with
    | [2, n] => [3, n, bytes]
    | [1, k, m, 2, n] => [1, k, m, 3, n, bytes]
    | other => other
  { p with inputs := p.inputs.take 1, aux := aux }

def callSite (w : World) (u : UnitInfo) (n : Node) : Option (Nat × Nat × Candidate) := do
  guard (!n.flags.dead && n.op == .apply_direct)
  let idx ← n.aux.head?
  let sym ← u.imports[idx]?
  let c ← plan w sym
  let some (.out slot) := n.inputs.head? | none
  return (slot, idx, c)

def edit (w : World) (u : UnitInfo) (removed : List Nat) (id : Nat) (n : Node) : Node :=
  if n.flags.dead then n
  else if removed.contains id then { n with flags := { n.flags with dead := true } }
  else match n.packet with
  | none => n
  | some p =>
    match callSite w u n with
    | some (_, idx, c) =>
      { n with packet := some (retargetCall p idx c.bytes),
               flags := { n.flags with explicitSret := false } }
    | none =>
      match plan w u.graph.symbol with
      | some c => if isReturn n then { n with packet := some (retargetExit p c.bytes) } else n
      | none => n

/-- Snapshot before dead node compaction. Only the decoded packet is
authoritative after edits. -/
def specialize (w : World) (u : UnitInfo) : Graph :=
  let g := u.graph
  let removed := g.nodes.filterMap fun n => (callSite w u n).map Prod.fst
  let nodes := g.nodes.zipIdx.map fun (n, i) => edit w u removed i n
  if (plan w g.symbol).isSome then
    let regions := g.regions.zipIdx.map fun (r, i) =>
      if i = g.root then { r with args := r.args.drop 1 } else r
    { g with nodes, regions, sret := none, sretBytes := 0 }
  else { g with nodes }

theorem preserves_state (w : World) (u : UnitInfo) (removed : List Nat) (id : Nat) (n : Node) :
    let n' := edit w u removed id n
    n'.stateIn = n.stateIn ∧ n'.stateOut = n.stateOut ∧ n'.outputs = n.outputs := by
  dsimp only
  unfold edit
  split
  · exact ⟨rfl, rfl, rfl⟩
  split
  · exact ⟨rfl, rfl, rfl⟩
  cases p : n.packet with
  | none => exact ⟨rfl, rfl, rfl⟩
  | some pkt =>
    simp only [Node.stateIn, Node.stateOut, Node.outputs, p]
    split
    · exact ⟨rfl, rfl, rfl⟩
    · split
      · split <;> simp [p, retargetExit]
      · simp [p]

theorem direct_arguments (p : Packet) (i b : Nat) :
    let dst : Node := { op := .apply_direct, packet := some (retargetCall p i b) }
    dst.callPorts = some ⟨none, none, p.inputs.drop 1, 3, b⟩ := by
  rfl

theorem packet_size (p : Packet) (i b : Nat) (v : Val) (vs : List Val)
    (hin : p.inputs = v :: vs) (haux : p.aux = [i, 2]) :
    (retargetCall p i b).encode.length = p.encode.length := by
  rw [Packet.encode_length, Packet.encode_length]
  simp [retargetCall, hin, haux]
  <;> omega

/-- Register transport must preserve pointer provenance and dependencies.
The last register can have padding whose contents are unobservable. -/
def pack (src pad : Memory.Bytes) (n reg lane : Nat) : Memory.Octet :=
  let i := reg * 8 + lane
  if i < n then src i else pad i

def unpack (regs : Nat → Nat → Memory.Octet) : Memory.Bytes :=
  fun i => regs (i / 8) (i % 8)

theorem register_lanes (src pad : Memory.Bytes) (n i : Nat) (h : i < n) :
    unpack (pack src pad n) i = src i := by
  unfold unpack pack
  have index : i / 8 * 8 + i % 8 = i := by omega
  simp [index, h]

theorem four_registers (i n : Nat) (limit : n ≤ 32) (h : i < n) :
    i / 8 < 4 ∧ i % 8 < 8 := by omega

theorem same_read (src pad : Memory.Bytes) (n : Nat) :
    Memory.decode (unpack (pack src pad n)) n = Memory.decode src n :=
  Memory.decode_congr (fun i h => register_lanes src pad n i h)

namespace Cases
def producer : UnitInfo :=
  { graph := {
      symbol := 7
      nodes := [{ op := .early_exit, packet := some {
        inputs := [.arg 1, .arg 0], aux := [2,24] } }]
      regions := [{ args := [.arg 0, .arg 1], nodes := [0] }]
      sret := some (.arg 0), sretBytes := 24 }
    resultBytes := 24 }

def consumer (results : List Val) : UnitInfo :=
  { graph := {
      symbol := 9
      nodes := [
        { op := .stack_slot, data := 24 },
        { op := .apply_direct, packet := some {
          inputs := [.out 0, .arg 0], aux := [0,2] }, flags := { explicitSret := true } }]
      regions := [{ args := [.arg 0], nodes := [0,1], results := results }] }
    imports := [7] }

def closed : World := { units := [producer, consumer []] }

example : plan closed 7 = some ⟨24, 2⟩ := by decide
example : plan { closed with rodataTargets := [7] } 7 = none := by decide
example : plan { units := [producer, producer, consumer []] } 7 = none := by decide
example : plan { units := [producer, consumer [.out 0]] } 7 = none := by decide
example : ((specialize closed (consumer [])).nodes[1]?.map Node.aux) =
    some [0, 3, 24] := by decide
example : ((specialize closed producer).nodes[0]?.map Node.inputs) =
    some [.arg 1] := by decide
example : (retargetExit {inputs := [.out 6, .arg 0], aux := [1, 0, 8, 2, 8]} 24).aux =
    [1, 0, 8, 3, 8, 24] := rfl
end Cases
end Flurry.Neo.PrivateReturn
