import Flurry.Neo.Flow.Columns

/-!
The instrumented Neo driver reads `FlowNodeFlags.to_u16` from the hot
column. The declaration order in flow_ir/src/ops.fl, starting with the
three purity bits, is least-significant bit first. The four reserved bits
also belong to the logical flags after `Image.resolveNode`.
-/
namespace Flurry.Neo.Flow.Columns

def Hot.fromPacked (opcode word region ty data : Nat) : Hot :=
  let high := word / 4096
  { opcode, region, ty, data, isPacket := word.testBit 3, reserved := high
    flags := {
      purity := word % 8, stateful := word.testBit 4, noTrap := word.testBit 5
      terminates := word.testBit 6, cold := word.testBit 7, volatile := word.testBit 8
      vectorHint := word.testBit 9, dialect := word.testBit 10, dead := word.testBit 11
      tailCall := high.testBit 0, explicitSret := high.testBit 1, abi := CallAbi.ofReserved high } }

/-- Rebuild the wire word from the logical fields only, including the
actual calling convention and both call-site flags. -/
def flagWord (f : Flags) (packet : Bool) : Nat :=
  f.purity + 8 * packet.toNat + 16 * f.stateful.toNat + 32 * f.noTrap.toNat +
    64 * f.terminates.toNat + 128 * f.cold.toNat + 256 * f.volatile.toNat +
    512 * f.vectorHint.toNat + 1024 * f.dialect.toNat + 2048 * f.dead.toNat +
    4096 * f.reserved

private theorem high_exact :
    ∀ hi : Fin 16,
      (CallAbi.ofReserved hi.val).high +
        (if hi.val.testBit 1 then 2 else 0) + (if hi.val.testBit 0 then 1 else 0) = hi.val := by
  decide

theorem Hot.reserved_exact (op w reg ty d : Nat) (bound : w < 65536) :
    (fromPacked op w reg ty d).flags.reserved = w / 4096 :=
  high_exact ⟨w / 4096, by omega⟩

private theorem bit_value (w i : Nat) :
    (w.testBit i).toNat = w / 2^i % 2 := by
  rw [Nat.testBit_eq_decide_div_mod_eq]
  rcases Nat.mod_two_eq_zero_or_one (w / 2^i) with h | h <;> simp [h]

theorem Hot.packed_exact (op w reg ty d : Nat) (bound : w < 65536) :
    flagWord (fromPacked op w reg ty d).flags (fromPacked op w reg ty d).isPacket = w := by
  unfold flagWord
  rw [reserved_exact _ _ _ _ _ bound]
  simp only [fromPacked, bit_value]
  omega

theorem Hot.flags_injective {op reg ty d w v : Nat} (hw : w < 65536) (hv : v < 65536)
    (flags : (fromPacked op w reg ty d).flags = (fromPacked op v reg ty d).flags)
    (packet : (fromPacked op w reg ty d).isPacket = (fromPacked op v reg ty d).isPacket) :
    w = v := by
  have same := congr (congrArg flagWord flags) packet
  rwa [packed_exact _ _ _ _ _ hw, packed_exact _ _ _ _ _ hv] at same

/-- After packet, origin and dialect resolution, all bits can still be
recovered from the logical node alone. -/
theorem Image.resolved_flag_word {img : Image} {i op w reg ty d : Nat} {n : Node}
    (row : img.hot[i]? = some (Hot.fromPacked op w reg ty d))
    (decoded : img.resolveNode i = some n) :
    flagWord n.flags n.packet.isSome = w := by
  simp only [Image.resolveNode, row, Option.bind_eq_bind, Option.bind_some] at decoded
  simp only [Option.bind_eq_some_iff] at decoded
  obtain ⟨_, _, _, _, _, _, _, _, _, bound, read⟩ := decoded
  have width : w < 65536 := by
    simp [Hot.fromPacked, guard] at bound
    omega
  have exactWord := Hot.packed_exact op w reg ty d width
  split at read
  · rename_i isPkt
    simp only [Option.bind_eq_some_iff, Option.pure_def, Option.some.injEq] at read
    obtain ⟨_, _, _, rfl, rfl⟩ := read
    rw [isPkt] at exactWord
    exact exactWord
  · rename_i notPkt
    simp only [Option.pure_def, Option.bind_some, Option.some.injEq] at read
    subst n
    rw [Bool.eq_false_iff.mpr notPkt] at exactWord
    exact exactWord

private theorem mapM_index {f : α → Option β} {xs : List α} {ys : List β}
    (ok : xs.mapM f = some ys) {i : Nat} {x : α} (atX : xs[i]? = some x) :
    ∃ y, ys[i]? = some y ∧ f x = some y := by
  induction xs generalizing ys i with
  | nil => simp at atX
  | cons h t ih =>
    cases hh : f h <;> cases ht : t.mapM f <;> simp [List.mapM_cons, hh, ht] at ok
    subst ys
    cases i with
    | zero =>
      simp at atX
      subst x
      exact ⟨_, rfl, hh⟩
    | succ k => exact ih ht (i := k) atX

/-- Checking cannot drop or permute hot rows, even when marked dead.
The witness is the node at the same index in the accepted graph. -/
theorem Image.checked_flag_word {img : Image} {g : Graph} {i op w reg ty d : Nat}
    (ok : img.checkedGraph = some g)
    (row : img.hot[i]? = some (Hot.fromPacked op w reg ty d)) :
    ∃ n, g.node? i = some n ∧ flagWord n.flags n.packet.isSome = w := by
  have idx := (List.getElem?_eq_some_iff.mp row).1
  have resolve := (Image.checked_valid ok).1
  simp only [Image.resolve, Option.bind_eq_bind, Option.bind_eq_some_iff] at resolve
  obtain ⟨_, _, _, _, _, _, _, _, _, _, _, rows, result⟩ := resolve
  obtain ⟨node, atNode, decoded⟩ := mapM_index rows (List.getElem?_range idx)
  refine ⟨node, ?_, Image.resolved_flag_word row decoded⟩
  split at result
  · cases result
    exact atNode
  · simp only [Option.bind_eq_some_iff, Option.pure_def, Option.some.injEq] at result
    obtain ⟨_, _, _, _, rfl⟩ := result
    exact atNode

example : (Hot.fromPacked 16 101 0 8 0).flags = {} := rfl
example : (Hot.fromPacked 6 0xb06d 0 22 0).flags =
    { tailCall := true, explicitSret := true, abi := .flurry_fast } := rfl
example : (Hot.fromPacked 7 0x406d 0 22 0).flags.abi = .platform := rfl
example : (Hot.fromPacked 10 109 0 22 0).isPacket = true := rfl

end Flurry.Neo.Flow.Columns
