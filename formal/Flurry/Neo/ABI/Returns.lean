import Flurry.Neo.ABI.Registers

/-!
Physical reception of the private Flow GPRS result. The producer chooses
a list of register IDs and an access for each word. The receiver addresses
bytes by looking up its own, independently chosen register ID. This file
models the target routines after specialization, not the pass itself.
-/
namespace Flurry.Neo.ABI

def Conv.fast : Conv → Bool
  | .x86Fast | .armFast => true
  | _ => false

def privateResultWords (cc : Conv) (total : Nat) : Option Nat :=
  if cc.fast ∧ 16 < total ∧ total ≤ 32 then some ((total + 7) / 8) else none

theorem privateResultWords_range {cc : Conv} {total n : Nat}
    (h : privateResultWords cc total = some n) :
    (cc = .x86Fast ∨ cc = .armFast) ∧ 3 ≤ n ∧ n ≤ 4 ∧
      total ≤ n * 8 ∧ n * 8 < total + 8 := by
  unfold privateResultWords at h
  split at h
  · rename_i guardOk
    cases h
    constructor
    · have fast := guardOk.1
      cases cc <;> simp [Conv.fast] at fast ⊢
    · omega
  · contradiction

theorem privateResultWords_bank {cc : Conv} {total n : Nat}
    (h : privateResultWords cc total = some n) :
    n ≤ cc.regs.gpRets.length := by
  obtain ⟨ccs, _, upper, _⟩ := privateResultWords_range h
  rcases ccs with rfl | rfl <;> exact upper

inductive Fetch where
  | zero
  | load (disp rightShiftBytes : Nat)
  deriving DecidableEq, Repr

def Fetch.readable (active : Nat) : Fetch → Bool
  | .zero => true
  | .load disp sh => decide (disp + 8 ≤ active ∧ sh < 8)

abbrev Byte := Fin 256
abbrev Source := Nat → Byte

/-- Per-byte semantics of an eight-byte little-endian load and logical
right shift by an integral number of octets. -/
def Fetch.lane (src : Source) (i : Nat) : Fetch → Byte
  | .zero => 0
  | .load disp sh => if i + sh < 8 then src (disp + (i + sh)) else 0

/-- The final unaligned 64-bit read ends exactly at the source boundary. -/
def x86Fetch (active off : Nat) : Fetch :=
  if active ≤ off then .zero else
    let disp := min off (active - 8)
    .load disp (off - disp)

/-- The AArch64 propagation path zeros only entirely inactive words. -/
def armPropagateFetch (active off : Nat) : Fetch :=
  if active ≤ off then .zero else .load off 0

theorem x86Fetch_bounded (active off : Nat) (lo : 8 ≤ active) :
    (x86Fetch active off).readable active = true := by
  unfold x86Fetch
  split
  · rfl
  · simp only [Fetch.readable, decide_eq_true_eq]
    omega

theorem armPropagateFetch_bounded (active i : Nat) (ha : active % 8 = 0) :
    (armPropagateFetch active (8 * i)).readable active = true := by
  unfold armPropagateFetch
  split
  · rfl
  · simp only [Fetch.readable, decide_eq_true_eq]
    omega

theorem x86Fetch_lane (src : Source) (active off i : Nat) (lo : 8 ≤ active) (hi : i < 8) :
    (x86Fetch active off).lane src i =
      if off + i < active then src (off + i) else 0 := by
  unfold x86Fetch
  split
  · exact (ite_eq_right (show ¬off + i < active by omega)).symm
  · simp only [Fetch.lane]
    split <;> split
    · congr 1
      omega
    · omega
    · omega
    · rfl

theorem armPropagateFetch_lane (src : Source) (active index i : Nat)
    (ha : active % 8 = 0) (hi : i < 8) :
    (armPropagateFetch active (8 * index)).lane src i =
      if 8 * index + i < active then src (8 * index + i) else 0 := by
  unfold armPropagateFetch
  split
  · exact (ite_eq_right (show ¬8 * index + i < active by omega)).symm
  · rw [ite_eq_left (show 8 * index + i < active by omega)]
    exact ite_eq_left hi

abbrev Bank := Nat → Nat → Option Byte

def emitBank (cc : Conv) (words : Nat) (fetch : Nat → Fetch) (src : Source) : Bank :=
  fun reg lane =>
    let w := cc.regs.gpRets.idxOf reg
    if w < words ∧ lane < 8 then some ((fetch (8 * w)).lane src lane) else none

def receiveByte (cc : Conv) (words : Nat) (bank : Bank) (i : Nat) : Option Byte :=
  if i < 8 * words then
    (cc.regs.gpRets[i / 8]?).bind (fun reg => bank reg (i % 8))
  else none

theorem receive_emit {cc : Conv} {words i : Nat}
    (fit : words ≤ cc.regs.gpRets.length) (hi : i < 8 * words)
    (fetch : Nat → Fetch) (src : Source) :
    receiveByte cc words (emitBank cc words fetch src) i =
      some ((fetch (8 * (i / 8))).lane src (i % 8)) := by
  have hw : i / 8 < words := by omega
  have hr := Nat.lt_of_lt_of_le hw fit
  have idx := cc.distinct_gp.2.idxOf_getElem (i / 8) hr
  rw [receiveByte, ite_eq_left hi, List.getElem?_eq_getElem hr]
  change emitBank cc words fetch src (cc.regs.gpRets[i / 8]'hr) (i % 8) = _
  unfold emitBank
  rw [idx]
  exact ite_eq_left ⟨hw, Nat.mod_lt _ (by decide)⟩

/-- Short error exits preserve every active byte, zeroing even the unused
part of the last register. The sender and receiver use the actual
RAX,RDX,RCX,RSI order. -/
theorem x86_result_bytes {total active n i : Nat}
    (width : privateResultWords .x86Fast total = some n)
    (lo : 8 ≤ active) (_hi : active ≤ total) (within : i < total) (src : Source) :
    receiveByte .x86Fast n (emitBank .x86Fast n (x86Fetch active) src) i =
      some (if i < active then src i else 0) ∧
    (x86Fetch active (8 * (i / 8))).readable active = true := by
  have range := privateResultWords_range width
  have inBank : i < 8 * n := by omega
  refine ⟨?_, x86Fetch_bounded _ _ lo⟩
  rw [receive_emit (privateResultWords_bank width) inBank,
      x86Fetch_lane _ _ _ _ lo (Nat.mod_lt _ (by decide)), Nat.div_add_mod]

theorem arm_propagate_bytes {total active n i : Nat}
    (width : privateResultWords .armFast total = some n)
    (aligned : active % 8 = 0) (_hi : active ≤ total) (within : i < total) (src : Source) :
    receiveByte .armFast n (emitBank .armFast n (armPropagateFetch active) src) i =
      some (if i < active then src i else 0) ∧
    (armPropagateFetch active (8 * (i / 8))).readable active = true := by
  have range := privateResultWords_range width
  have inBank : i < 8 * n := by omega
  refine ⟨?_, armPropagateFetch_bounded _ _ aligned⟩
  rw [receive_emit (privateResultWords_bank width) inBank,
      armPropagateFetch_lane _ _ _ _ aligned (Nat.mod_lt _ (by decide)), Nat.div_add_mod]

/-- Ordinary AArch64 exits in target_aarch64/src/{isel,tpde_control}.fl
read the width from aux[1] and default to three words. Calls use the total
encoded at their own site. Agreement must be established at the boundary. -/
def armExitCount (cc : Conv) (aux : List Nat) : Nat :=
  (privateResultWords cc (aux[1]?.getD 24)).getD 3

def armExitBank (cc : Conv) (aux : List Nat) (src : Source) : Bank :=
  emitBank cc (armExitCount cc aux) (fun off => .load off 0) src

theorem arm_exit_bytes {n i total : Nat}
    (width : privateResultWords .armFast total = some n)
    (within : i < total) (src : Source) :
    receiveByte .armFast n (armExitBank .armFast [3, total, total] src) i = some (src i) := by
  have range := privateResultWords_range width
  have inBank : i < 8 * n := by omega
  have count : armExitCount .armFast [3, total, total] = n := by
    change (privateResultWords .armFast total).getD 3 = n
    rw [width] <;> rfl
  unfold armExitBank
  rw [count, receive_emit (privateResultWords_bank width) inBank]
  simp [Fetch.lane, Nat.mod_lt i (by decide : 0 < 8), Nat.div_add_mod]

/-- Packet-level distinction. This does not assert generation or execution
of these packets in a source program. -/
theorem arm_exit_requires_width_agreement :
    armExitCount .armFast [3, 24, 32] = 3 ∧
    privateResultWords .armFast 32 = some 4 := by
  decide

end Flurry.Neo.ABI
