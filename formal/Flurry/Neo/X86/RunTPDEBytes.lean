import Flurry.Neo.X86.TPDE

/-!
TPDE appends the near return *after* checking the body.  Replaying a
decoder just on that body does not show that the same instruction will
be fetched inside a larger image. These lemmas identify the exact prefix
consumed by each register template, for every possible continuation.
-/
namespace Flurry.Neo.X86.Tpde

def Encoded (i : Insn) : Prop :=
  ∀ bs, i.emit = some bs →
    0 < bs.length ∧ bs.length ≤ 15 ∧ ∀ tail, decode (bs ++ tail) = some (i, tail)

theorem rr_encoded (r : RR) : Encoded (.rr r) := by
  intro bs h
  cases h
  refine ⟨?_, ?_, decode_rr r⟩ <;> simp only [RR.emit, emitRex] <;> split <;> simp

private theorem rex_len (rx : Nat) : (emitRex rx).length ≤ 1 := by
  unfold emitRex
  split <;> simp

private theorem rex_no_branch {rx : Nat} (lo : 64 ≤ rx) (hi : rx < 80)
    {bs : Bytes} (noneB : Branch.decode bs = none) :
    Branch.decode (emitRex rx ++ bs) = none := by
  unfold emitRex
  split
  · exact noneB
  · simp only [List.cons_append, List.nil_append, Branch.decode, oct,
      Nat.mod_eq_of_lt (show rx < 256 by omega)]
    repeat' first | split | omega | rfl

private theorem scalar {rx : Nat} (lo : 64 ≤ rx) (hi : rx < 80)
    {op : Octet} {rest : Bytes} (outside : op.val < 64 ∨ 80 ≤ op.val)
    (noneB : Branch.decode (op :: rest) = none)
    (noneRR : Op.parse op = none) :
    decode (emitRex rx ++ op :: rest) = readScalar (emitRex rx ++ op :: rest) := by
  have no : RR.decode (emitRex rx ++ op :: rest) = none := by
    unfold RR.decode
    rw [readRex_emit lo hi op outside]
    cases rest <;> simp [RR.decodeBody, noneRR]
  simp only [decode, no, rex_no_branch lo hi noneB]

private theorem imm_parse {op : Octet} (lo : 0xb8 ≤ op.val) (hi : op.val < 0xc0) :
    Op.parse op = none := by
  unfold Op.parse
  split <;> first | rfl | omega

private theorem imm_decode (w : Size) (r : Gpr) (x : Nat) (bound : x < w.modulus)
    (tail : Bytes) :
    decode (emitRex (regRex w r 0) ++ oct (0xb8 + r.val % 8) :: (little w.bytes x ++ tail)) =
      some (.imm w r x, tail) := by
  let op := oct (0xb8 + r.val % 8)
  have opVal : op.val = 0xb8 + r.val % 8 := Nat.mod_eq_of_lt (by omega)
  have lo : 0xb8 ≤ op.val := by omega
  have hi : op.val < 0xc0 := by omega
  have off : op.val < 64 ∨ 80 ≤ op.val := by omega
  have nb : Branch.decode (op :: (little w.bytes x ++ tail)) = none := by
    simp only [Branch.decode]
    repeat' first | split | omega | rfl
  obtain ⟨a,b⟩ := regRex_range w r 0
  have hw := (regRex_fields w r 0).1
  have hr : rmField (regRex w r 0) op.val = r := by
    apply Fin.ext
    cases w <;> simp [rmField, regOf, regRex, rex, opVal] <;> omega
  have hx : x < 256 ^ w.bytes := by cases w <;> exact bound
  rw [scalar a b off nb (imm_parse lo hi)]
  unfold readScalar
  rw [readRex_emit a b op off]
  simp only [lo, hi, and_self, ite_true, hw, readLE_little _ _ _ hx, hr]
  rfl

theorem imm_encoded (w : Size) (r : Gpr) (x : Nat) : Encoded (.imm w r x) := by
  intro bs h
  by_cases bound : x < w.modulus
  · simp [Insn.emit, guard, bound] at h
    subst bs
    have len := rex_len (regRex w r 0)
    have bytes : w.bytes ≤ 8 := by cases w <;> decide
    refine ⟨?_, ?_, ?_⟩
    · simp; omega
    · simp only [List.length_append, List.length_cons, little_length]
      omega
    · intro tail
      simp only [List.append_assoc, List.cons_append]
      exact imm_decode w r x bound tail
  · simp [Insn.emit, guard, bound] at h; contradiction

theorem imul_encoded (w : Size) (d s : Gpr) : Encoded (.imul w d s) := by
  intro bs h
  cases h
  have len := rex_len (regRex w s d)
  refine ⟨by simp, by simp; omega, ?_⟩
  intro tail
  simp only [List.append_assoc, List.cons_append, List.nil_append]
  obtain ⟨a,b⟩ := regRex_range w s d
  obtain ⟨hw, hs, hd⟩ := regRex_fields w s d
  rw [scalar a b (by decide) (by rfl) (by rfl)]
  unfold readScalar
  rw [readRex_emit a b _ (by decide)]
  change readExt (regRex w s d) (0xaf :: modRM s d :: tail) = _
  simp [readExt, modRM_reg, guard, hw, hs, hd, show (0xaf : Octet).val = 175 by rfl]

private theorem imul_imm_decode (w : Size) (d s : Gpr) (z : Int)
    (k : Rel) (fits : k.fits z = true) (tail : Bytes) :
    decode (emitRex (regRex w s d) ++ (if k = .rel8 then 0x6b else 0x69) ::
        modRM s d :: (k.encode z ++ tail)) =
      some (.imulImm w d s z, tail) := by
  obtain ⟨a,b⟩ := regRex_range w s d
  obtain ⟨hw, hs, hd⟩ := regRex_fields w s d
  let rx := regRex w s d
  let m := modRM s d
  have read (j : Rel) (ok : j.fits z = true) :
      (do
        guard (192 ≤ m.val)
        let (v,t) ← j.read (j.encode z ++ tail)
        return (Insn.imulImm (sizeOfRex rx) (regField rx m.val) (rmField rx m.val) v, t)) =
      some (.imulImm w d s z, tail) := by
    simp [m, rx, guard, modRM_reg, Rel.read_encode ok, hw, hs, hd]
  cases k <;>
    simp only [ite_true, ite_false, reduceCtorEq] <;>
    rw [scalar a b (by decide) (by rfl) (by rfl)] <;>
    unfold readScalar <;>
    rw [readRex_emit a b _ (by decide)] <;>
    exact read _ fits

theorem imul_imm_encoded (w : Size) (d s : Gpr) (z : Int) : Encoded (.imulImm w d s z) := by
  intro bs h
  by_cases bound : Rel.rel32.fits z = true
  · have len := rex_len (regRex w s d)
    by_cases short : Rel.rel8.fits z = true
    · simp [Insn.emit, guard, bound, short] at h
      subst bs
      refine ⟨by simp [Rel.bytes], by simp [Rel.bytes]; omega, ?_⟩
      intro tail
      simp only [List.append_assoc, List.cons_append]
      exact imul_imm_decode w d s z .rel8 short tail
    · simp [Insn.emit, guard, bound, short] at h
      subst bs
      refine ⟨by simp [Rel.bytes], by simp [Rel.bytes]; omega, ?_⟩
      intro tail
      simp only [List.append_assoc, List.cons_append]
      exact imul_imm_decode w d s z .rel32 bound tail
  · simp [Insn.emit, guard, bound] at h; contradiction

private theorem group_decode {op : Op} {ext : Nat} (code : op.group = some ext) (d : Gpr) :
    Op.fromGroup ((modRM d (regOf ext)).val / 8 % 8) = some op := by
  have ht : ext < 8 := by cases op <;> cases code <;> decide
  have hx : (modRM d (regOf ext)).val / 8 % 8 = ext := by
    simp [modRM, regOf, oct]
    omega
  rw [hx]
  cases op <;> cases code <;> rfl

private theorem ri_decode (w : Size) (op : Op) (d : Gpr) (z : Int)
    {ext : Nat} (code : op.group = some ext)
    (k : Rel) (fits : k.fits z = true) (tail : Bytes) :
    decode (emitRex (regRex w d 0) ++ (if k = .rel8 then 0x83 else 0x81) ::
        modRM d (regOf ext) :: (k.encode z ++ tail)) =
      some (.ri w op d z, tail) := by
  obtain ⟨a,b⟩ := regRex_range w d 0
  have hw := (regRex_fields w d 0).1
  have hd : rmField (regRex w d 0) (modRM d (regOf ext)).val = d := by
    apply Fin.ext
    cases w <;> simp [rmField, regOf, regRex, modRM, oct, rex] <;> omega
  let rx := regRex w d 0
  let m := modRM d (regOf ext)
  have read (j : Rel) (ok : j.fits z = true) :
      (do
        guard (192 ≤ m.val)
        let c ← Op.fromGroup (m.val / 8 % 8)
        let (v,t) ← j.read (j.encode z ++ tail)
        return (Insn.ri (sizeOfRex rx) c (rmField rx m.val) v, t)) =
      some (.ri w op d z, tail) := by
    simp [m, rx, guard, modRM_reg, group_decode code, Rel.read_encode ok, hw, hd]
  cases k <;>
    simp only [ite_true, ite_false, reduceCtorEq] <;>
    rw [scalar a b (by decide) (by rfl) (by rfl)] <;>
    unfold readScalar <;>
    rw [readRex_emit a b _ (by decide)] <;>
    exact read _ fits

theorem ri_encoded (w : Size) (op : Op) (d : Gpr) (z : Int) : Encoded (.ri w op d z) := by
  intro bs h
  by_cases bound : Rel.rel32.fits z = true
  · cases code : op.group with
    | none => simp [Insn.emit, guard, bound, code] at h
    | some ext =>
      have len := rex_len (regRex w d 0)
      by_cases short : Rel.rel8.fits z = true
      · simp [Insn.emit, guard, bound, code, short] at h
        subst bs
        refine ⟨by simp [Rel.bytes], by simp [Rel.bytes]; omega, ?_⟩
        intro tail
        simp only [List.append_assoc, List.cons_append]
        exact ri_decode w op d z code .rel8 short tail
      · simp [Insn.emit, guard, bound, code, short] at h
        subst bs
        refine ⟨by simp [Rel.bytes], by simp [Rel.bytes]; omega, ?_⟩
        intro tail
        simp only [List.append_assoc, List.cons_append]
        exact ri_decode w op d z code .rel32 bound tail
  · simp [Insn.emit, guard, bound] at h; contradiction

end Flurry.Neo.X86.Tpde
