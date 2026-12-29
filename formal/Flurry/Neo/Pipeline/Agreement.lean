import Flurry.Neo.ABI.Extracted
import Flurry.Neo.ABI.Delivery
import Flurry.Neo.Pipeline.Replay

namespace Flurry.Neo.Pipeline
open Driver

/-- TPDE uses an independent mapping from logical argument numbers.
Check it against the extracted Neo register descriptors for each target. -/
theorem direct_registers (o : Options) (u : IIR.IirUnit) :
    (directCfg o u).paramRegs = (ABI.extracted (o.cc u)).gpArgs := by
  unfold directCfg Options.cc ABI.physicalConvention Options.platform
  cases o.link.arch <;> cases o.link.format <;> cases u.link.callConv <;> rfl

theorem direct_args (o : Options) (u : IIR.IirUnit) :
    (directCfg o u).paramRegs = (o.cc u).regs.gpArgs := by
  rw [ABI.agrees_with_register_tables, direct_registers]

/-- RBP addresses the caller's argument area above saved RBP and the
return address. The AArch64 import number counts eight-byte words.
A negative displacement is local storage and never denotes an argument. -/
def decodeIncoming (a : Arch) : TPDE.Place → Option ABI.Location
  | .reg r => some (.gp r)
  | .frame disp =>
    if a = .x86_64 ∧ 16 ≤ disp ∧ disp % 8 = 0 then
      some (.stack (disp.toNat - 16))
    else none
  | .incoming i => if a = .aarch64 then some (.stack (8*i)) else none

theorem slot_agreement (o : Options) (u : IIR.IirUnit) (i : Nat) :
    decodeIncoming o.link.arch ((directCfg o u).incoming i) =
      some (ABI.gpLocation (o.cc u) i) := by
  unfold TPDE.Config.incoming ABI.gpLocation
  rw [direct_args]
  cases h : (o.cc u).regs.gpArgs[i]? with
  | some r => rfl
  | none =>
    let j := i - (o.cc u).regs.gpArgs.length
    change decodeIncoming o.link.arch
      (match o.link.arch with
       | .x86_64 => .frame (Int.ofNat (16 + 8*j))
       | .aarch64 => .incoming j) = some (.stack (j*8))
    cases o.link.arch with
    | aarch64 => simp [decodeIncoming, Nat.mul_comm]
    | x86_64 =>
      have ok : 16 ≤ Int.ofNat (16 + 8*j) ∧ Int.ofNat (16 + 8*j) % 8 = 0 := by omega
      simp [decodeIncoming, ok.1, ok.2, Nat.mul_comm]

def receivePorts (o : Options) (u : IIR.IirUnit) (n : Nat) : Option (List ABI.Location) :=
  (List.range n).mapM fun i => decodeIncoming o.link.arch ((directCfg o u).incoming i)

private theorem ports_aux (o : Options) (u : IIR.IirUnit) (ids : List Nat) :
    (ids.mapM fun i => decodeIncoming o.link.arch ((directCfg o u).incoming i)) =
      some (ids.map (ABI.gpLocation (o.cc u))) := by
  induction ids with
  | nil => rfl
  | cons i rest ih => simp [slot_agreement, ih]

theorem receive_ports (o : Options) (u : IIR.IirUnit) (n : Nat) :
    receivePorts o u n = some (ABI.wordPorts (o.cc u) n) :=
  ports_aux o u (List.range n)

/-- All ordered GP words, including stack arguments. This concerns the
port mapping. Frame setup, alignment and stack ownership are separate. -/
theorem caller_to_direct (o : Options) (u : IIR.IirUnit) (before : ABI.Frame)
    (args : List Value) :
    let written := ABI.marshal before (ABI.wordPorts (o.cc u) args.length) args
    (receivePorts o u args.length).bind (ABI.unmarshal written) = some args := by
  rw [receive_ports]
  exact ABI.word_call (o.cc u) before args

theorem mismatched_convention :
    ABI.gpLocation .x86Fast 6 = .gp 10 ∧
    ABI.gpLocation .sysv64 6 = .stack 0 ∧
    decodeIncoming .x86_64 (.frame 8) = none ∧
    decodeIncoming .aarch64 (.frame 16) = none := by decide

end Flurry.Neo.Pipeline
