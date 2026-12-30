import Flurry.Neo.Flow.Scalar

namespace Flurry.Neo.Flow

def compatible (a b : Nat) : Bool :=
  let gpr := [3,4,5,11,14,15,16,17,18,19,20,21,22,23,24,25,30,35,36,37,38,39,50,51]
  a == b || [8,9].contains a || [8,9,10].contains b ||
    decide (a ≥ 52 ∨ b ≥ 52) || (gpr.contains a && gpr.contains b)

def Graph.portsFit (g : Graph) (ts : List Nat) (values : List Val) : Bool :=
  ts.length == values.length &&
    (ts.zip values).all fun (t,v) => (g.valueType v).all (compatible t)

def Graph.sameCarrier (g : Graph) (a b : Val) : Bool :=
  (g.valueType a).all fun x => (g.valueType b).all (compatible x)

def Graph.validChains (g : Graph) (ids : List Nat) : Bool :=
  decide ids.Nodup && ids.all fun i => decide (i < g.chains.length)

def Node.preserves : Node → Bool
  | n => match n.op with
    | .mem_store | .bit_mem_write | .atomic_op => true
    | .simd_mem => n.aux.head?.any (fun k => [2,3,5].contains k)
    | _ => false

def Node.linear (g : Graph) (n : Node) : Bool :=
  g.validChains n.stateIn && g.validChains n.stateOut &&
  (n.flags.stateful || (n.stateIn.isEmpty && n.stateOut.isEmpty)) &&
  (!n.preserves || n.stateIn.length == n.stateOut.length) &&
  n.stateOut.all (fun c => n.stateIn.contains c)

theorem Node.no_fabrication {g : Graph} {n : Node} (h : n.linear g = true) :
    ∀ c ∈ n.stateOut, c ∈ n.stateIn := by
  have hout := (Bool.and_eq_true_iff.mp h).2
  simpa using List.all_eq_true.mp hout

def Packet.atomicValid (p : Packet) : Bool :=
  match p.aux with
  | raw :: w :: ord :: rest =>
    let size := [1,2,4,8].contains w
    (AtomicOrdering.decode ord).isSome &&
    match AtomicOp.decode raw with
    | none => false
    | some .load_fence | some .store_fence =>
      w == 0 && ord == (if raw = 9 then 1 else 2) && rest.isEmpty && p.inputs.isEmpty &&
      p.outputs.isEmpty && p.stateIn.length == 1 && p.stateOut == p.stateIn
    | some .fence | some .compiler_fence => true
    | some .load => size && !p.inputs.isEmpty
    | some .cmpxchg | some .cmpxchg_weak =>
      size && decide (p.inputs.length ≥ 3) && rest.head?.all (fun k => (AtomicOrdering.decode k).isSome)
    | _ => size && decide (p.inputs.length ≥ 2)
  | _ => false

structure Switch where
  fallback : Option Nat
  arms : List (Nat × Nat)
  deriving Repr, DecidableEq

def Switch.pairs : List Nat → Option (List (Nat × Nat))
  | [] => some []
  | tag :: rid :: more => (pairs more).map ((tag,rid) :: ·)
  | [_] => none

def Switch.decode (aux : List Nat) : Option Switch := do
  let count :: d :: rest := aux | none
  let arms ← pairs rest
  guard (count = arms.length ∧ (arms.map Prod.fst).Nodup)
  guard (arms.all (fun a => a.2 != 0))
  return ⟨if d = 0 then none else some d, arms⟩

def Switch.select (s : Switch) (w : Nat) (signed : Bool) (x : Nat) : Option Nat :=
  match s.arms.find? (fun a => caseWord w signed a.1 == switchKey w signed x) with
  | some (_,r) => some r
  | none => s.fallback

/-- A definition dominates an ancestor use only before the owner through
    which that ancestor is entered. Node IDs need not be topologically sorted. -/
def Graph.dominatesAux (g : Graph) (v : Val) : Nat → Nat → Nat → Bool
  | 0, _, _ => false
  | k+1, rid, pos =>
    match g.region? rid with
    | none => false
    | some r =>
      let here := match v with
        | .arg _ => r.args.contains v || g.sret == some v
        | .out i => (r.nodes.take pos).contains i
      if here then true else
      match r.parent, r.owner with
      | some parent, some owner =>
        match g.region? parent with
        | some up => up.nodes.contains owner && g.dominatesAux v k parent (up.nodes.idxOf owner)
        | none => false
      | _, _ => false

def Graph.dominates (g : Graph) (rid pos : Nat) (v : Val) : Bool :=
  decide (v.slotIndex < 2^30) && g.dominatesAux v g.regions.length rid pos

def Graph.rooted (g : Graph) : Nat → Nat → Bool
  | 0, _ => false
  | k+1, rid =>
    match g.region? rid with
    | none => false
    | some r =>
      if rid = g.root then r.parent.isNone && r.owner.isNone
      else
        match r.parent, r.owner with
        | some up, some i =>
          (g.region? up).any (fun p => decide (p.purity ≤ r.purity)) &&
          (g.node? i).any (fun n => !n.flags.dead && n.region == up) &&
          g.rooted k up
        | _, _ => false

def Graph.validRegion (g : Graph) (id : Nat) (r : Region) : Bool :=
  g.rooted g.regions.length id &&
  decide (r.purity ≤ 5 ∧ r.args.Nodup ∧ r.nodes.Nodup) &&
  r.args.all (fun v => match v with | .arg i => decide (i < 2^30) | _ => false) &&
  g.validChains r.stateIn && g.validChains r.stateOut &&
  r.stateIn.length == r.stateOut.length && r.stateOut.all r.stateIn.contains &&
  r.nodes.all (fun i => (g.node? i).any (fun n => !n.flags.dead && n.region == id)) &&
  r.results.all (g.dominates id r.nodes.length)

def Graph.exits (g : Graph) (r : Region) : Bool :=
  r.nodes.any fun i => (g.node? i).any fun n => n.op == .early_exit || n.op == .runtime_trap

def Graph.gammaArm (g : Graph) (owner : Nat) (n : Node) (p : Packet) (rid : Nat) : Bool :=
  (g.region? rid).any fun r =>
    r.kind == .gamma && r.owner == some owner && r.parent == some n.region &&
    (r.args.isEmpty || (r.args.length == p.inputs.tail.length &&
      (p.inputs.tail.zip r.args).all (fun (a,b) => g.sameCarrier a b))) &&
    ((g.exits r && r.results.isEmpty) || g.portsFit p.outputs r.results)

def Graph.thetaBody (g : Graph) (owner : Nat) (n : Node) (p : Packet) (rid : Nat) : Bool :=
  (g.region? rid).any fun r =>
    let count := r.args.length
    let outs := if p.outputs.length = count+1 then p.outputs.tail else p.outputs
    r.kind == .theta && r.owner == some owner && r.parent == some n.region &&
    p.inputs.length == count &&
    ((count == 0 && r.results.isEmpty) || r.results.length == count+1) &&
    decide (p.outputs.length ≤ r.results.length) &&
    (p.inputs.zip r.args).all (fun (a,b) => g.sameCarrier a b) &&
    (r.args.zip r.results.tail).all (fun (a,b) => g.sameCarrier a b) &&
    (p.inputs.zip r.results.tail).all (fun (a,b) => g.sameCarrier a b) &&
    (outs.length != count || (g.portsFit outs r.results.tail && g.portsFit outs r.args &&
      g.portsFit outs p.inputs))

def Graph.shape (g : Graph) (i : Nat) (n : Node) (p : Packet) : Bool :=
  match n.op with
  | .gamma_branch =>
    match p.aux with
    | t :: f :: _ =>
      !p.inputs.isEmpty && t != f && g.gammaArm i n p t && g.gammaArm i n p f &&
        (g.region? t).map (fun r => r.args.length) == (g.region? f).map (fun r => r.args.length)
    | _ => false
  | .gamma_switch =>
    !p.inputs.isEmpty && (Switch.decode p.aux).any fun s =>
      s.fallback.all (g.gammaArm i n p) && s.arms.all (fun a => g.gammaArm i n p a.2)
  | .theta_loop | .byte_scan_vec => p.aux.head?.any (g.thetaBody i n p)
  | .region_out =>
    match p.inputs, p.aux with
    | [.out src], k :: _ =>
      !n.flags.stateful && k != 0 && (g.node? src).any fun node =>
        [Op.gamma_branch, .gamma_switch, .theta_loop, .byte_scan_vec].contains node.op &&
        decide (k < node.outputs.length)
    | _, _ => false
  | .early_exit => p.exitKind.any fun k => k != .continue_loop || p.inputs.isEmpty
  | .atomic_op => p.atomicValid
  | .cpu_hint => p.aux.head?.any fun k =>
    (CpuHint.decode k).any fun hint => hint == .pause || !p.inputs.isEmpty
  | .read_cycle_counter => p.aux.isEmpty && p.inputs.isEmpty && p.outputs == [22] &&
      n.ty == 22 && p.stateIn.length == 1 && p.stateIn == p.stateOut
  | .simd_mem =>
    match p.aux with
    | raw :: w :: _ :: _ => (SimdMemMode.decode raw).isSome && [16,32,64].contains w
    | _ => false
  | .simd_op =>
    !n.flags.stateful && decide (p.aux.length ≥ 4) &&
      p.aux.head?.any (fun k => (SimdSubOp.decode k).isSome)
  | .apply_direct | .apply_indirect | .apply_dyn | .osdc_drop_call =>
    n.callPorts.any fun ports => !n.flags.explicitSret || ports.retAbi == 2
  | .int_binary =>
    match p.aux with
    | code :: mode :: _ => (IntBinOp.decode code).isSome && (OverflowMode.decode mode).isSome
    | _ => false
  | _ => true

def Node.inlineAllowed (n : Node) : Bool :=
  match n.op with
  | .const_unit | .const_int | .const_float | .const_term | .const_sym | .const_str
  | .fn_addr | .static_addr | .const_addr | .opt_none | .stack_slot | .osdc_drop_node | .runtime_trap => true
  | _ => false

def Graph.validNode (g : Graph) (i : Nat) (n : Node) : Bool :=
  n.flags.dead || ((g.region? n.region).any fun r =>
    r.nodes.contains i && decide (r.purity ≤ n.flags.purity ∧ n.flags.purity ≤ 5) &&
    n.linear g && (!n.flags.volatile || (n.flags.purity == 0 && n.flags.stateful)) &&
    (n.flags.abi == .inherited || n.op == .apply_direct || n.op == .apply_indirect) &&
    (!n.flags.explicitSret || [Op.apply_direct,.apply_indirect,.apply_dyn].contains n.op) &&
    match n.packet with
    | none => !n.flags.stateful && n.inlineAllowed && decide (n.data < 2^64)
    | some p => p.inputs.all (g.dominates n.region (r.nodes.idxOf i)) &&
      p.encode.all (fun x => decide (x < 2^32)) && g.shape i n p)

/-- Checks the logical graph after packet decoding. This executable safety
    domain requires a rooted region tree, total gamma result ports on
    fallthrough, and a unique live schedule. It is stricter than accepting
    every permissive or partially constructed builder state. -/
def Graph.valid (g : Graph) : Bool :=
  decide (g.nodes.length ≤ 2^30 ∧ g.regions.length < 2^32) &&
  g.chains.head? == some .system_io && (g.region? g.root).isSome &&
  g.regions.zipIdx.all (fun (r,i) => g.validRegion i r) &&
  g.nodes.zipIdx.all (fun (n,i) => g.validNode i n)

end Flurry.Neo.Flow
