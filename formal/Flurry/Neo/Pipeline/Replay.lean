import Flurry.Neo.Pipeline.Load
import Flurry.Neo.Pipeline.Finite
import Flurry.Neo.IIR
import Flurry.Neo.Lower.Translate
import Flurry.Neo.FlowOpt
import Flurry.Neo.Mach
import Flurry.Neo.Schedule
import Flurry.Neo.Allocation
import Flurry.Neo.TPDE

/-!
The driver in this file consumes decoded snapshots. It replays structural
and symbolic checks. The Machine diagrams required by Preservation.lean
are deliberately separate. Structural acceptance alone never authorizes
an assertion that two bodies have the same semantics.
-/
namespace Flurry.Neo.Pipeline
open Driver

inductive Failure where
  | malformedIIR | lowering (reason : Lower.Error) | middle
  | wrongRoute | wrongABI | shape | allocation | unexpectedPass
  | directProjection | frame | encode | hydrate | wrongText | schedule
  deriving Repr, DecidableEq

structure Change where
  pass : Pass
  result : Mach.Func

structure Evidence where
  threaded : Bool := false
  selected : Mach.Func
  changes : List Change
  config : Allocation.Config := {}
  fuel : Nat

def allocationPoint : Pass → Bool
  | .allocate _ | .verify => true
  | _ => false

def acceptMach (o : Options) (u : IIR.IirUnit) (g : Flow.Graph) (f : Mach.Func) :
    Except Failure Unit := do
  unless ABI.matchesUnit o.platform u g f do throw .wrongABI
  unless f.checkShape do throw .shape

/-- Only non-trapping scalar templates whose implicit effects are covered
by the scheduling footprints may be reordered. A pinned instruction can
still appear in a block when its order is unchanged. -/
def movable (i : Mach.Inst) : Bool :=
  match i.op with
  | .x86 .mov_rr64 | .x86 .mov_rr32 | .x86 .mov_ri64 | .x86 .mov_ri32
  | .x86 .movsxd_rr | .x86 .movzx_r64_r8 | .x86 .movzx_r64_r16
  | .x86 .lea_disp | .x86 .lea_disp32 | .x86 .lea_sib | .x86 .lea_sib32
  | .arm .mov_rr64 | .arm .mov_rr32 | .arm .sxtw_r64
  | .arm .add_rr64 | .arm .sub_rr64 | .arm .mul_rr64
  | .arm .and_rr64 | .arm .orr_rr64 | .arm .eor_rr64 => true
  | _ => false

def schedulePolicy (ev : Evidence) (phase : Schedule.Phase) : Schedule.Policy :=
  {phase, movable, evex := ev.config.avx512}

def phaseOf : Pass → Option Schedule.Phase
  | .preSchedule => some .preRA
  | .postSchedule => some .postRA
  | _ => none

def scheduleOK (ev : Evidence) (prev : Mach.Func) (c : Change) : Bool :=
  match phaseOf c.pass with
  | none => true
  | some phase => Schedule.validate (schedulePolicy ev phase) prev c.result

def inspect (ev : Evidence) (prev : Mach.Func) (c : Change) : Bool :=
  scheduleOK ev prev c && (c.pass != .verify || c.result == prev) &&
    (!allocationPoint c.pass || (Allocation.infer c.result ev.config ev.fuel).isSome)

def replayMach (o : Options) (u : IIR.IirUnit) (g : Flow.Graph) (ev : Evidence) :
    List Pass → List Change → Mach.Func → Except Failure Mach.Func
  | [], [], prev => .ok prev
  | phase :: ps, c :: cs, prev =>
    if phase = c.pass then
      match acceptMach o u g c.result with
      | .error e => .error e
      | .ok _ =>
        if inspect ev prev c then replayMach o u g ev ps cs c.result
        else .error (if (phaseOf c.pass).isSome then .schedule else .allocation)
    else .error .unexpectedPass
  | _, _, _ => .error .unexpectedPass

def finishMach (o : Options) (u : IIR.IirUnit) (g : Flow.Graph) (ev : Evidence) :
    Except Failure Mach.Func :=
  match acceptMach o u g ev.selected with
  | .error e => .error e
  | .ok _ =>
    match replayMach o u g ev (order o ev.threaded) ev.changes ev.selected with
    | .error e => .error e
    | .ok last =>
      -- Recheck the post-RA schedule even if verifyRA is disabled.
      if (Allocation.infer last ev.config ev.fuel).isSome then .ok last
      else .error .allocation

def directCfg (o : Options) (u : IIR.IirUnit) : TPDE.Config :=
  { arch := o.link.arch
    cc := match o.cc u with
      | .x86Fast | .armFast => .fast
      | .x86Cold | .armCold => .cold
      | _ => .platform }

/-- GP-only, frameless body followed by an architectural return.
The full TPDE frame model can validate spills, but these two entry
machines do not implement a platform frame setup sequence. -/
def registerOnly : TPDE.Inst → Bool
  | .load .. | .store .. | .importWord .. => false
  | _ => true

def directBytes (a : Arch) (p : TPDE.Product) : Except Failure Hydrate.Bytes := do
  unless p.saves.isEmpty && p.spills == 0 && p.code.all registerOnly do throw .frame
  match a with
  | .x86_64 =>
    let some bs := X86.emitTPDE p.code | throw .encode
    return (bs.map fun b => UInt8.ofNat b.val) ++ [0xc3]
  | .aarch64 =>
    let some bs := TPDE.armBody p | throw .encode
    let some ret := ARM.encode (.jump .ret 30) | throw .encode
    return (bs ++ ret).map UInt8.ofNat

inductive PathChoice where
  | direct
  | optimizing (evidence : Evidence)

/-- Adapt the schedule carried by Lower.body to the pure TPDE interface.
Only an unreferenced, inline unit can be erased. No live ID is renumbered.
The control word must describe a scalar return, including on early exits. -/
def forDirect (g : Flow.Graph) : Option Flow.Graph := do
  guard g.valid
  let [root] := g.regions | none
  guard (g.root = 0 ∧ root.kind = .fn_region ∧ root.stateIn = root.stateOut)
  guard (g.sret = none ∧ g.sretBytes = 0)
  let rows ← root.nodes.mapM (TPDE.viewRow g)
  guard (rows.all fun row => TPDE.eligible row.2)
  let (last, ret) :: _ := rows.reverse | none
  let [result] := ret.inputs | none
  guard (ret.op = .early_exit ∧ ret.outputs = [] ∧
    (ret.aux = [] ∨ ret.aux = [0] ∨ ret.aux = [0,0,0,Flow.EarlyExitKind.ret_val.code]))
  guard (root.results = [] ∨ root.results = [result])
  guard (g.valueType result = some ret.ty)
  let refs := TPDE.references g
  let erase := fun (i : Nat) (n : Flow.Node) =>
    n.op == .const_unit && n.packet.isNone && refs i == 0
  let ids := (rows.filter fun row => !erase row.1 row.2).map Prod.fst
  let nodes : List Flow.Node := g.nodes.zipIdx.map fun (n,i) =>
    if i = last then {n with packet := some {inputs := [result]}}
    else if erase i n then {n with flags := {n.flags with dead := true}}
    else n
  let resultGraph : Flow.Graph := {g with nodes, regions := [
    {root with nodes := ids, results := [], stateIn := [], stateOut := []}]}
  guard resultGraph.valid
  return resultGraph

def generate (o : Options) (u : IIR.IirUnit) (g : Flow.Graph)
    (choice : PathChoice) : Except Failure Hydrate.Bytes := do
  unless g.valid do throw .middle
  unless u.symbol == g.symbol do throw .wrongABI
  match route o g, choice with
  | .tpde, .direct =>
    let some body := forDirect g | throw .directProjection
    let some (b, p) := TPDE.certify (directCfg o u) body | throw .directProjection
    unless b.args.length ≤ (directCfg o u).paramRegs.length do throw .frame
    directBytes o.link.arch p
  | .mach, .optimizing ev =>
    let f ← finishMach o u g ev
    let some bs := Load.emit o.link.arch f | throw .encode
    return bs
  | _, _ => throw .wrongRoute

def publishedText (cfg : Hydrate.Config) (code : Hydrate.Bytes) : Option Hydrate.Bytes :=
  let name := if cfg.format == .machO && cfg.entry == "_main" then "main" else cfg.entry
  Load.load cfg [Hydrate.Product.text name code] code.length

def publish (cfg : Hydrate.Config) (code : Hydrate.Bytes) : Except Failure Hydrate.Bytes :=
  match publishedText cfg code with
  | none => .error .hydrate
  | some loaded => if loaded = code then .ok loaded else .error .wrongText

structure Request where
  options : Options
  program : IIR.Program
  depth : Nat
  decisions : FlowOpt.Decisions
  changes : List FlowOpt.Replay.Change
  path : PathChoice

def phases (r : Request) : List FlowOpt.Pass :=
  FlowOpt.midend (r.decisions.withOptions r.options)

def replay (r : Request) : Except Failure Hydrate.Bytes :=
  if IIR.checkProgram r.program then
    match r.program.units[r.program.entry]? with
    | none => .error .malformedIIR
    | some u =>
      match Lower.lowerWith r.program.pool r.depth u with
      | .error e => .error (.lowering e)
      | .ok g =>
        match FlowOpt.Replay.replay (phases r) r.changes g with
        | none => .error .middle
        | some g' =>
          match generate r.options u g' r.path with
          | .error e => .error e
          | .ok code => publish r.options.link code
  else .error .malformedIIR

end Flurry.Neo.Pipeline
