import Flurry.Neo.ARM.Encoding

namespace Flurry.Neo.ARM

private theorem shape (op : RegOp) (w : Width) :
    let b := w.sf + op.base
    b % 1024 = 0 ∧ b / 65536 % 32 = 0 ∧
    b + 2097152 ≤ 4294967296 ∧
    (w = .w32 ∧ b + 2097152 ≤ 2147483648 ∨ w = .w64 ∧ 2147483648 ≤ b) ∧
    dataKey b = op.base ∧ regOp? op.base = some op := by
  cases op <;> cases w <;> decide

/-- No validity hypothesis on the decoder. Legal three-register instructions
always pass translation validation, even when all three registers alias. -/
theorem decode_reg (op : RegOp) (w : Width) {d n m : Nat}
    (hd : d < 32) (hn : n < 32) (hm : m < 32) :
    let i := Inst.reg op w d n m
    word i < 4294967296 ∧ decode (word i) = some i := by
  let b := w.sf + op.base
  let v := three b d n m
  obtain ⟨modulo, gap, bound, size, key, table⟩ := shape op w
  change b % 1024 = 0 at modulo
  change b / 65536 % 32 = 0 at gap
  change b + 2097152 ≤ 4294967296 at bound
  have eq : v = b + 65536 * m + 32 * n + d := rfl
  have hv : v < 4294967296 := by omega
  have hw : sfOf v = w := by
    change w = .w32 ∧ b + 2097152 ≤ 2147483648 ∨ w = .w64 ∧ 2147483648 ≤ b at size
    unfold sfOf
    rcases size with ⟨hw, hb⟩ | ⟨hw, hb⟩
    · rw [ite_eq_left (by omega), hw]
    · rw [ite_eq_right (by omega), hw]
  have hk : dataKey v = op.base := by
    calc
      dataKey v = dataKey b := by unfold dataKey; omega
      _ = op.base := key
  have hd' : v % 32 = d := by omega
  have hn' : v / 32 % 32 = n := by omega
  have hm' : v / 65536 % 32 = m := by omega
  change v < 4294967296 ∧ decode v = some (.reg op w d n m)
  refine ⟨hv, ?_⟩
  simp only [decode, ite_eq_left hv, hk, table, hw, hd', hn', hm']

theorem encode_reg (op : RegOp) (w : Width) {d n m : Nat}
    (hd : d < 32) (hn : n < 32) (hm : m < 32) :
    let i := Inst.reg op w d n m
    encode i = some (le32 (word i)) :=
  ite_eq_left (decode_reg op w hd hn hm)

theorem fetch_reg (op : RegOp) (w : Width) {d n m : Nat}
    (hd : d < 32) (hn : n < 32) (hm : m < 32) (tail : List Nat) :
    fetch (le32 (word (.reg op w d n m)) ++ tail) 0 = some (.reg op w d n m) :=
  fetch_encoded tail (encode_reg op w hd hn hm)

/-- Unsuccessful assembly cannot return a truncated successful prefix. -/
theorem assemble_append (xs ys : List Inst) :
    assemble (xs ++ ys) = (do
      let a ← assemble xs
      let b ← assemble ys
      return a ++ b) := by
  induction xs with
  | nil => simp [assemble]
  | cons i xs ih =>
    cases e : encode i <;> cases ex : assemble xs <;> cases ey : assemble ys <;>
      simp [assemble, ih, e, ex, ey, List.append_assoc]

/-- Equality of sealed bytes implies equality of the instruction streams. -/
theorem assemble_injective {xs ys : List Inst} {bytes : List Nat}
    (hx : assemble xs = some bytes) (hy : assemble ys = some bytes) : xs = ys := by
  apply List.ext_getElem?
  intro k
  rw [← fetch_index hx k, ← fetch_index hy k]

example : encode (.reg .add .w64 0 1 2) = some [0x20, 0x00, 0x02, 0x8b] := by decide
example : encode (.jump .ret 30) = some [0xc0, 0x03, 0x5f, 0xd6] := by decide
example : encode (.access true 3 1 2 9 true) = none := by decide
example : encode (.b false 3) = none := by decide
example : encode (.wide .movz .w32 0 2 1) = none := by decide
example : fetch [32, 0, 2] 0 = none := by decide
example : fetch [32, 0, 258, 139] 0 = none := by decide

end Flurry.Neo.ARM
