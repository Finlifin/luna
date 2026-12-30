import Flurry.Neo.TPDE.ArmRunEntry
import Flurry.Neo.Pipeline.Refinement

namespace Flurry.Neo.TPDE.ArmRun

open Pipeline

variable {p : Product} {b : Body} {g : Flow.Graph} {bs : Hydrate.Bytes}
  {c : Config} {P : Input → Prop}

theorem transport_bytes {code : List ARM.Inst} {bytes : List Nat}
    (enc : ARM.assemble code = some bytes) :
    Load.armBytes (bytes.map UInt8.ofNat) = bytes := by
  induction code generalizing bytes with
  | nil => cases enc; rfl
  | cons i is ih =>
    obtain ⟨a,b,head,tail,rfl⟩ := ARM.assemble_cons enc
    obtain ⟨rfl,_⟩ := ARM.encoded_bytes head
    have eq : Load.armBytes ((ARM.le32 (ARM.word i)).map UInt8.ofNat) = ARM.le32 (ARM.word i) := by
      simp [Load.armBytes, ARM.le32, show 2^8 = 256 by decide]
    rw [List.map_append]
    unfold Load.armBytes at *
    rw [List.map_append,eq,ih tail]

def ret := ARM.Inst.jump .ret 30

theorem emitted (emit : directBytes .aarch64 p = .ok bs) :
    p.code.all registerOnly = true ∧
    ∃ chunks, p.code.mapM (armTemplate p.frame.total) = some chunks ∧
      ARM.assemble (chunks.flatten ++ [ret]) = some (Load.armBytes bs) := by
  have encode_ret : ARM.encode ret = some [192,3,95,214] := by decide
  have final : ARM.assemble [ret] = some [192,3,95,214] := by decide
  unfold directBytes at emit
  by_cases frame : (p.saves.isEmpty && p.spills == 0 && p.code.all registerOnly) = true
  · have regs := (Bool.and_eq_true_iff.mp frame).2
    cases chunks : p.code.mapM (armTemplate p.frame.total) with
    | none => simp [frame, armBody, chunks] at emit
    | some is =>
      cases body : ARM.assemble is.flatten with
      | none => simp [frame, armBody, chunks,body] at emit
      | some bytes =>
        have whole : ARM.assemble (is.flatten ++ [ret]) = some (bytes ++ [192,3,95,214]) := by
          simp [ARM.assemble_append, body, final]
        have eq : (bytes ++ [192,3,95,214]).map UInt8.ofNat = bs := by
          simp [frame, armBody, chunks, body, ← show ret = ARM.Inst.jump .ret 30 from rfl,
            encode_ret] at emit
          simpa using (Except.ok.inj emit)
        exact ⟨regs, is, rfl, by rw [← eq,transport_bytes whole, whole]⟩
  · simp [frame] at emit; contradiction

theorem complete {s t : ARM.State} {m : Memory} {v : Nat} {f : File Nat}
    {code : List ARM.Inst} (asm : ARM.assemble (code ++ [ret]) = some (Load.armBytes bs))
    (pc : s.pc = 0) (steps : Walk code s t) (post : Match m f t)
    (result : f (.reg 0) = some v) :
    (ARM.machine (Load.armBytes bs) 0).Complete s
      {exit := .returned (.bits 64 v), mem := m} := by
  have path := steps.path (pre := []) (suffix := [ret]) asm pc
  have endpc : t.pc = 4 * code.length := by rw [steps.finish,pc,Nat.zero_add]
  have here : (code ++ [ret])[code.length]? = some ret := by simp
  let u := {t with done := some (.returned (.bits 64 v))}
  have link : t.zr 30 = ARM.retAddr := post.link
  have output : t.result = .bits 64 v := by
    simp [ARM.State.result,post.noOrigin,ARM.State.zr,(post.known 0 v result).1]
  have one : (ARM.machine (Load.armBytes bs) 0).step t [] u := by
    change ARM.step _ t = some ([],u)
    rw [ARM.step_assembled asm post.live endpc here]
    simp only [ret, ARM.execute, link, ite_true, output, u]
  exact ⟨u, path.join (.single one), rfl, post.mem⟩

/-- For every legal TPDE register program, including repeated writes
and coincident inputs and outputs, successful AArch64 emission discharges
the byte-execution obligation with no instruction count or fuel bound. -/
theorem legal_product (arm : c.arch = .aarch64)
    (legal : p.legal c b.args.length = true) (domain : Admits P b)
    (bound : b.args.length ≤ c.paramRegs.length)
    (emit : directBytes .aarch64 p = .ok bs) :
    ImplementsProduct (ARM.machine (Load.armBytes bs) 0) P c b.args.length p := by
  refine ⟨Witness.armDet _, ?_, ?_⟩
  · intro i ok
    obtain ⟨args, m, rfl⟩ := domain i ok
    obtain ⟨s,init,_⟩ := entry_state arm b.args bound args m
    exact ⟨s,init⟩
  · intro ports count args m v run s init
    obtain ⟨s',start,pc,ok⟩ := entry_state arm ports (count ▸ bound) args m
    have eq : s' = s := Option.some.inj (start.symm.trans init)
    subst s'
    rw [count] at ok
    obtain ⟨regs,chunks,selected,assembly⟩ := emitted emit
    have legalCode := (Bool.and_eq_true_iff.mp legal).2
    obtain ⟨t,path,post⟩ := ok.code arm args p.code legalCode regs selected
    exact complete assembly pc path post run

theorem implements_product (arm : c.arch = .aarch64)
    (accepted : certify c g = some (b,p)) (domain : Admits P b)
    (bound : b.args.length ≤ c.paramRegs.length)
    (emit : directBytes .aarch64 p = .ok bs) :
    ImplementsProduct (ARM.machine (Load.armBytes bs) 0) P c b.args.length p :=
  legal_product arm (certified_flow accepted (fun _ => 0) Memory.empty).2.1 domain bound emit

theorem flow_to_bytes (arm : c.arch = .aarch64)
    (accepted : certify c g = some (b,p)) (domain : Admits P b)
    (bound : b.args.length ≤ c.paramRegs.length)
    (emit : directBytes .aarch64 p = .ok bs) :
    (atFlow P g).Refines ((ARM.machine (Load.armBytes bs) 0).onInputs P) :=
  certified_product accepted domain (implements_product arm accepted domain bound emit)

/-- Driver-facing type, preserving the calling convention selected by
the request. The machine receives the platform, fast, or cold argument
prefix proved in entry_state. -/
theorem native_product {o : Driver.Options} {u : IIR.IirUnit}
    (arm : o.link.arch = .aarch64)
    (accepted : certify (directCfg o u) g = some (b,p)) (domain : Admits P b)
    (bound : b.args.length ≤ (directCfg o u).paramRegs.length)
    (emit : directBytes o.link.arch p = .ok bs) :
    ImplementsProduct (Load.native o.link.arch (o.cc u) bs)
      P (directCfg o u) b.args.length p := by
  rw [arm] at emit ⊢
  exact implements_product arm accepted domain bound emit

/-- Every output computed by a legal body is observable in byte execution.
The witness uses only the word-level target evaluator and the actual
emitted bytes, even for products supplied independently of the compiler. -/
theorem returns {v : Nat} (args : Nat → Nat) (m : Memory)
    (arm : c.arch = .aarch64)
    (legal : p.legal c b.args.length = true)
    (bound : b.args.length ≤ c.paramRegs.length)
    (emit : directBytes .aarch64 p = .ok bs)
    (run : target c b.args.length p (concrete args) = some v) :
    (ARM.machine (Load.armBytes bs) 0).Returns (arguments b args m)
      {exit := .returned (.bits 64 v), mem := m} := by
  have domain : Admits (fun i => i = arguments b args m) b :=
    fun _ equal => ⟨args,m,equal⟩
  have impl := legal_product arm legal domain bound emit
  obtain ⟨s, init⟩ := impl.start _ rfl
  obtain ⟨t, path, final⟩ := impl.execute b.args rfl args m v run s init
  exact ⟨t,⟨s,init,path⟩,final⟩

namespace Example
open TPDE.Examples

def plusBytes : Hydrate.Bytes :=
  [0x41,0x05,0x80,0xd2, 0x02,0x00,0x01,0x8b,
   0xe0,0x03,0x02,0xaa, 0xc0,0x03,0x5f,0xd6]

theorem plus_emitted : directBytes .aarch64 armCode = .ok plusBytes := by
  have immediate : ARM.encode (.wide .movz .w64 1 0 42) = some [0x41,0x05,0x80,0xd2] := by
    decide
  have add : ARM.encode (.reg .add .w64 2 0 1) = some [0x02,0x00,0x01,0x8b] := by decide
  have move : ARM.encode (.reg .orr .w64 0 31 2) = some [0xe0,0x03,0x02,0xaa] := by decide
  have assembly : armBody armCode = some
      [0x41,0x05,0x80,0xd2, 0x02,0x00,0x01,0x8b, 0xe0,0x03,0x02,0xaa] := by
    have list : armCode.code.mapM (armTemplate armCode.frame.total) = some
        [[.wide .movz .w64 1 0 42], [.reg .add .w64 2 0 1], [.reg .orr .w64 0 31 2]] := rfl
    unfold armBody
    rw [list]
    change ARM.assemble [.wide .movz .w64 1 0 42, .reg .add .w64 2 0 1, .reg .orr .w64 0 31 2] = _
    simp [ARM.assemble,immediate,add,move]
  have link : ARM.encode (.jump .ret 30) = some [192,3,95,214] := by decide
  simp only [directBytes,assembly,link]
  rfl

/-- Traverse MOVZ, ADD, MOV and RET, including modular wraparound. -/
theorem plus_returns (x : Nat) (m : Memory) :
    (ARM.machine (Load.armBytes plusBytes) 0).Returns {args := [.bits 64 (word x)], mem := m}
      {exit := .returned (.bits 64 (Alu.add.run (word x) 42)), mem := m} :=
  returns (b := plus42Body) (fun _ => x) m rfl
    (certified_flow accepted_arm (fun _ => x) m).2.1 (by decide) plus_emitted rfl

theorem plus_refines :
    let domain := fun i : Input => ∃ x m, i = {args := [.bits 64 (word x)], mem := m}
    (atFlow domain plus42).Refines
      ((ARM.machine (Load.armBytes plusBytes) 0).onInputs domain) := by
  apply flow_to_bytes rfl accepted_arm _ (by decide) plus_emitted
  rintro i ⟨x,m,eq⟩
  exact ⟨fun _ => x,m,eq⟩

example : Product.legal arm 1 {armCode with code := [.mov 30 0]} = false := rfl

example : Product.legal arm 1 {armCode with code := [.mov 0 1]} = false := rfl

end Example
end Flurry.Neo.TPDE.ArmRun
