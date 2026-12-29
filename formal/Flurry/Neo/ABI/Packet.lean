import Flurry.Neo.ABI.Returns
import Flurry.Neo.Flow.Graph
import Flurry.Neo.Mach.Model
import Flurry.Neo.IIR.Syntax

/-!
Boundary adapters for the decoded IR views. The Flow and target decoders
accept some legacy/defaulted words. A proof using a particular convention
must additionally check agreement with the selected callee and platform.
-/
namespace Flurry.Neo.ABI

def linkConvention : IIR.CallConv → LinkConv
  | .flurry_fast => .flurryFast
  | .cold_cc => .cold
  | .c_abi => .cAbi
  | .sysv64 => .sysv64
  | .win64 => .win64
  | .system_abi => .systemAbi
  | .stdcall => .stdcall

def physicalConvention (p : Platform) (u : IIR.IirUnit) : Conv :=
  p.resolve (linkConvention u.link.callConv)

def siteConvention : Flow.CallAbi → CallSite
  | .inherited => .inherited
  | .platform => .platform
  | .flurry_fast => .flurryFast
  | .cold_cc => .cold

def toMach : Conv → Mach.MachCallConv
  | .sysv64 => .sysv64
  | .x86Fast | .armFast | .armOsdc => .flurry_fast
  | .x86Cold | .armCold => .cold_cc
  | .aapcs64 | .darwin => .c_abi

def matchesUnit (p : Platform) (u : IIR.IirUnit) (g : Flow.Graph) (m : Mach.Func) : Bool :=
  let arch := if p = .sysv64 then Mach.TargetArch.x86_64 else .aarch64
  decide (u.symbol = g.symbol ∧ g.symbol = m.name ∧ m.arch = arch ∧
    m.callConv = toMach (physicalConvention p u))

theorem matchesUnit_conv {p : Platform} {u : IIR.IirUnit} {g : Flow.Graph} {m : Mach.Func}
    (h : matchesUnit p u g m = true) :
    u.symbol = m.name ∧ m.callConv = toMach (physicalConvention p u) := by
  unfold matchesUnit at h
  dsimp only at h
  have facts := of_decide_eq_true h
  exact ⟨facts.1.trans facts.2.1, facts.2.2.2⟩

/-- A Mach physical register and a stack argument offset are separate
namespaces. Outgoing argument offset is not a Mach spill slot ID. -/
def Location.preg : Location → Option Mach.PReg
  | .gp r => if r < 32 then some r else none
  | .fp r => if r < 32 then some (32 + r) else none
  | .stack _ => none

theorem gp_is_mach (r : Nat) (h : r < 32) :
    (Location.gp r).preg = some r ∧ Mach.RegClass.gpr64.accepts r = true := by
  have ht : r / 32 = 0 := Nat.div_eq_of_lt h
  simp [Location.preg, Mach.RegClass.accepts, Mach.RegClass.bank, Mach.PReg.valid,
    h, ht, show r < 72 by omega]

theorem fp_is_mach (r : Nat) (h : r < 32) :
    (Location.fp r).preg = some (32 + r) ∧ Mach.RegClass.vec128.accepts (32 + r) = true := by
  have ht : (32 + r) / 32 = 1 := by omega
  simp [Location.preg, Mach.RegClass.accepts, Mach.RegClass.bank, Mach.PReg.valid,
    h, ht, show 32 + r < 72 by omega]

def pairMagic : Nat := 0x53565032
def argMagic : Nat := 0x53564132

structure PairMask where
  lowFP : Bool
  highFP : Bool
  deriving DecidableEq, Repr

def PairMask.encode (m : PairMask) : Nat :=
  (if m.lowFP then 1 else 0) + (if m.highFP then 2 else 0)

def PairMask.decode : Nat → Option PairMask
  | 0 => some ⟨false, false⟩
  | 1 => some ⟨true, false⟩
  | 2 => some ⟨false, true⟩
  | 3 => some ⟨true, true⟩
  | _ => none

def PairMask.mode (m : PairMask) : ResultMode :=
  match m.lowFP, m.highFP with
  | true, true => .fp .f64 2
  | false, false => .gp 2
  | low, _ => .mixed low

def sysvReturnPair : List Nat → Option PairMask
  | 4 :: magic :: mask :: _ => if magic = pairMagic then PairMask.decode mask else none
  | _ => none

theorem pair_inverse (m : PairMask) (tail : List Nat) :
    sysvReturnPair (4 :: pairMagic :: m.encode :: tail) = some m := by
  rcases m with ⟨lo, hi⟩
  cases lo <;> cases hi <;> rfl

inductive SysvArg where
  | gp | xmm | pair (layout : PairMask)
  deriving Repr, DecidableEq

/-- The parameter codes and the return mask use different bit orders. -/
def SysvArg.code : SysvArg → Nat
  | .gp => 0
  | .xmm => 1
  | .pair ⟨false, false⟩ => 2
  | .pair ⟨false, true⟩ => 3
  | .pair ⟨true, false⟩ => 4
  | .pair ⟨true, true⟩ => 5

def SysvArg.read : Nat → SysvArg
  | 1 => .xmm
  | 2 => .pair ⟨false, false⟩
  | 3 => .pair ⟨false, true⟩
  | 4 => .pair ⟨true, false⟩
  | 5 => .pair ⟨true, true⟩
  | _ => .gp

@[simp] theorem SysvArg.read_code (a : SysvArg) : read a.code = a := by
  cases a with
  | gp | xmm => rfl
  | pair m =>
    obtain ⟨lo, hi⟩ := m
    cases lo <;> cases hi <;> rfl

def encodeArgs (xs : List SysvArg) : List Nat :=
  argMagic :: xs.length :: xs.map SysvArg.code

def decodeArgs : List Nat → List SysvArg
  | x :: xs =>
    match xs with
    | [] => []
    | n :: rest =>
      if x = argMagic then (rest.take (min n 16)).map SysvArg.read else decodeArgs xs
  | [] => []

theorem decodeArgs_inverse (xs : List SysvArg) (h : xs.length ≤ 16) :
    decodeArgs (encodeArgs xs) = xs := by
  unfold encodeArgs
  change (if argMagic = argMagic then
    ((xs.map SysvArg.code).take (min xs.length 16)).map SysvArg.read
    else decodeArgs (xs.length :: xs.map SysvArg.code)) = xs
  have hl : (xs.map SysvArg.code).length = xs.length := List.length_map
  rw [if_pos rfl, Nat.min_eq_left h, List.take_of_length_le (Nat.le_of_eq hl)]
  clear h hl
  induction xs with
  | nil => rfl
  | cons x xs ih => simp only [List.map_cons, SysvArg.read_code, ih]

/-- Target AArch64 uses the same physical half lane for f16 and bf16. -/
def FPKind.packet : FPKind → Nat
  | .f64 => 0
  | .f32 => 1
  | .vec128 => 2
  | .f16 | .bf16 => 3
  | .vec64 => 4

def FPKind.ofPacket : Nat → FPKind
  | 1 => .f32
  | 2 => .vec128
  | 3 => .f16
  | 4 => .vec64
  | _ => .f64

def hfaAux (n k : Nat) : Homogeneous := ⟨FPKind.ofPacket k, min (max n 1) 4⟩

theorem hfaAux_shape (k : FPKind) (n : Nat) (lo : 1 ≤ n) (hi : n ≤ 4) :
    (hfaAux n k.packet).count = n ∧ (hfaAux n k.packet).elem.bytes = k.bytes := by
  constructor
  · change min (max n 1) 4 = n
    omega
  · cases k <;> rfl

def returnLocations (p : Platform) (cc : Conv) (scalarFp : Bool)
    (words : List Nat) : Option (List Location) :=
  let regs := cc.regs
  match words with
  | [] | 0 :: _ =>
    if scalarFp then fpBank regs.fpRets 0 1 else gpBank regs.gpRets 0 1
  | 1 :: _ => gpBank regs.gpRets 0 2
  | 2 :: _ => if p.echoSret then gpBank regs.gpRets 0 1 else some []
  | 3 :: total :: _ => do
    let count ← privateResultWords cc total
    gpBank regs.gpRets 0 count
  | 4 :: n :: k :: _ =>
    if p = .sysv64 then do
      let pair ← sysvReturnPair words
      pair.mode.outbound regs
    else fpBank regs.fpRets 0 (hfaAux n k).count
  | _ => none

structure ResolvedCall where
  cc : Conv
  ports : Flow.CallPorts
  results : List Location
  deriving DecidableEq, Repr

/-- Nonvoid calls. Drop witnesses obey the no-result rule in Node.callPorts.
Only caller-visible return words are decoded here. The callee's ordinary
exit and propagation packets use different auxiliary indices. -/
def resolveCall (p : Platform) (ambient : Conv) (scalarFp : Bool)
    (node : Flow.Node) : Option ResolvedCall := do
  let ports ← node.callPorts
  let cc := forCall p ambient (siteConvention node.flags.abi)
  let raw := if ports.callee.isSome then node.aux else node.aux.drop 1
  let locs ← if node.op = .osdc_drop_call then some []
    else returnLocations p cc scalarFp raw
  return ⟨cc, ports, locs⟩

def directPacket (importIndex : Nat) (args : List Flow.Val) (aux : List Nat)
    (site : Flow.CallAbi) : Flow.Node :=
  {op := .apply_direct, flags := {abi := site},
   packet := some {inputs := args, aux := importIndex :: aux}}

theorem private_gp_four (i : Nat) :
    (resolveCall .sysv64 .x86Fast false (directPacket i [] [3, 32] .flurry_fast)).map
      ResolvedCall.results = some [.gp 0, .gp 2, .gp 1, .gp 6] ∧
    (resolveCall .aapcs64 .armFast false (directPacket i [] [3, 32] .flurry_fast)).map
      ResolvedCall.results = some [.gp 0, .gp 1, .gp 2, .gp 3] := by
  exact ⟨rfl, rfl⟩

theorem platform_rejects_private_words (p : Platform) (i : Nat) :
    resolveCall p (p.resolve .flurryFast) false (directPacket i [] [3, 24] .platform) = none := by
  cases p <;> rfl

theorem direct_hidden_echo (i : Nat) (dst : Flow.Val) :
    (resolveCall .sysv64 .x86Fast false (directPacket i [dst] [2] .inherited)).map
      ResolvedCall.results = some [.gp 0] ∧
    (resolveCall .aapcs64 .armFast false (directPacket i [dst] [2] .inherited)).map
      ResolvedCall.results = some [] := by
  exact ⟨rfl, rfl⟩

end Flurry.Neo.ABI
