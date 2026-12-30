import Flurry.Neo.Pipeline.PrivateReturn
import Flurry.Neo.ABI.Packet
import Flurry.Neo.IIR.Syntax
import Flurry.Neo.Hydrate.Product

namespace Flurry.Neo.Driver

inductive Backend where
  | auto | tpde | maxOpt
  deriving DecidableEq, Repr
inductive Profile where
  | debug | o1 | small | safe | maxOpt
  deriving DecidableEq, Repr
inductive Allocator where
  | chordal | hybrid (autoSelect : Bool)
  deriving DecidableEq, Repr
inductive Route where
  | tpde | mach
  deriving DecidableEq, Repr

structure Options where
  link : Hydrate.Config := {}
  backend : Backend := .auto
  level : Nat := 0
  size : Nat := 0
  avx2 : Bool := false
  verifyRA : Bool := false
  joint : Option Allocator := none
  deriving Repr

def Options.platform (o : Options) : ABI.Platform :=
  match o.link.arch, o.link.format with
  | .x86_64, _ => .sysv64
  | .aarch64, .elf => .aapcs64
  | .aarch64, .machO => .darwin

def Options.cc (o : Options) (u : IIR.IirUnit) : ABI.Conv :=
  ABI.physicalConvention o.platform u

def callCompatible (o : Options) (caller callee : IIR.IirUnit) (n : Flow.Node) : Bool :=
  decide (ABI.forCall o.platform (o.cc caller) (ABI.siteConvention n.flags.abi) = o.cc callee)

def Options.direct (o : Options) : Bool :=
  o.backend == .tpde || (o.backend == .auto && o.level == 0)

def Options.profile (o : Options) : Profile :=
  if o.direct || o.level == 0 then .debug
  else if o.size > 0 then .small
  else if o.level == 1 then .o1
  else if o.level == 2 then .safe
  else .maxOpt

def liveVector (n : Flow.Node) : Bool :=
  !n.flags.dead && (n.op == .simd_op || n.op == .simd_mem)

/-- native_pipeline_codegen.fl dispatches per unit after optimization. -/
def route (o : Options) (g : Flow.Graph) : Route :=
  if o.direct || (o.link.arch == .x86_64 && !o.avx2 && g.nodes.any liveVector)
  then .tpde else .mach

theorem baseline_mach_scalar {o : Options} {g : Flow.Graph}
    (arch : o.link.arch = .x86_64) (base : o.avx2 = false) (mach : route o g = .mach) :
    ∀ n ∈ g.nodes, liveVector n = false := by
  intro n hn
  cases hv : liveVector n with
  | false => rfl
  | true =>
    have hv' : g.nodes.any liveVector = true := List.any_eq_true.mpr ⟨n, hn, hv⟩
    simp [route, arch, base, hv'] at mach

inductive Pass where
  | propagateCopies | foldMasks | dce | threadJoins | sinkGuards | sinkFrame
  | rematerialize | preSchedule | allocate (mode : Allocator)
  | verify | postSchedule | elideMoves
  deriving DecidableEq, Repr

def prepare (a : Arch) (threaded : Bool) : List Pass :=
  match a with
  | .aarch64 => [.propagateCopies, .dce, .rematerialize]
  | .x86_64 =>
    [.propagateCopies, .foldMasks, .dce, .threadJoins] ++
    (if threaded then [.dce] else []) ++ [.sinkGuards, .sinkFrame, .rematerialize]

def Options.mode (o : Options) : Allocator :=
  o.joint.getD (if o.profile == .maxOpt then .hybrid true else .chordal)

def order (o : Options) (threaded : Bool) : List Pass :=
  let pre := o.profile == .safe || o.profile == .maxOpt
  let verify := if o.verifyRA then [Pass.verify] else []
  prepare o.link.arch threaded ++
    (if pre then [.preSchedule] else []) ++ [.allocate o.mode] ++ verify ++
    (if o.profile == .maxOpt then [.postSchedule] else []) ++ [.elideMoves] ++ verify

def allocations : List Pass → List Allocator
  | [] => []
  | .allocate a :: ps => a :: allocations ps
  | _ :: ps => allocations ps

theorem one_allocation (o : Options) (t : Bool) :
    allocations (order o t) = [o.mode] := by
  unfold order
  cases o.link.arch <;> cases t <;> cases o.profile <;> cases o.verifyRA <;> rfl

example : route {level := 3} {nodes := [{op := .simd_mem}]} = .tpde := rfl
example : route {level := 3} {nodes := [{op := .simd_mem, flags := {dead := true}}]} =
    .mach := rfl
example : route {level := 3, link := {arch := .aarch64}} {nodes := [{op := .simd_op}]} =
    .mach := rfl
end Flurry.Neo.Driver
