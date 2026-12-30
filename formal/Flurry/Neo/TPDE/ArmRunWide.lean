import Flurry.Neo.TPDE.ArmBody
import Flurry.Neo.ARM.Whole

namespace Flurry.Neo.TPDE.ArmRun

/-- An empty-trace sequence, with its actual PC progression. This relation
also records that each instruction fetch starts in a running state. -/
inductive Walk : List ARM.Inst → ARM.State → ARM.State → Prop where
  | nil (s) : Walk [] s s
  | cons {i is s t u} (live : s.done = none) (step : ARM.execute s i = ([],t))
      (pc : t.pc = s.pc + 4) (tail : Walk is t u) : Walk (i :: is) s u

theorem Walk.join {a b s t u} (ha : Walk a s t) (hb : Walk b t u) :
    Walk (a ++ b) s u := by
  induction ha with
  | nil => exact hb
  | cons live step pc _ ih => exact .cons live step pc (ih hb)

theorem Walk.finish {is s t} (h : Walk is s t) : t.pc = s.pc + 4 * is.length := by
  induction h with
  | nil => simp
  | cons _ _ pc _ ih => rw [List.length_cons]; omega

theorem Walk.path {is s t} (h : Walk is s t) {pre suffix : List ARM.Inst} {bs : List Nat}
    (assembled : ARM.assemble (pre ++ is ++ suffix) = some bs)
    (pc : s.pc = 4 * pre.length) :
    (ARM.machine bs 0).Path s [] t := by
  induction h generalizing pre with
  | nil => exact .nil _
  | @cons i is s t u live step inc _ ih =>
    have found : (pre ++ i :: is ++ suffix)[pre.length]? = some i := by
      simp [List.append_assoc]
    have one : (ARM.machine bs 0).step s [] t :=
      (ARM.step_assembled assembled live pc found).trans (congrArg some step)
    have next : t.pc = 4 * (pre ++ [i]).length := by
      simp only [List.length_append, List.length_singleton]; omega
    exact .next one (ih (by simpa [List.append_assoc] using assembled) next)

/-- Effect of writing one raw word. Only the selected register loses its
origin. A materialized constant can require several such writes. -/
structure Writes (is : List ARM.Inst) (s t : ARM.State) (d x : Nat) : Prop where
  walk : Walk is s t
  live : t.done = none
  mem : t.mem = s.mem
  value : t.regs d = x
  origin : t.origin d = none
  other : ∀ k, k ≠ d → t.regs k = s.regs k ∧ t.origin k = s.origin k

theorem Writes.join {a b s t u d x y} (ha : Writes a s t d x) (hb : Writes b t u d y) :
    Writes (a ++ b) s u d y := by
  refine ⟨ha.walk.join hb.walk, hb.live, hb.mem.trans ha.mem, hb.value, hb.origin, ?_⟩
  intro k ne
  exact ⟨(hb.other k ne).1.trans (ha.other k ne).1,
    (hb.other k ne).2.trans (ha.other k ne).2⟩

theorem writes_word {s : ARM.State} {i : ARM.Inst} {d x : Nat}
    (live : s.done = none) (hd : d < 31)
    (sem : ARM.execute s i = ([], s.next.write .w64 d x)) :
    Writes [i] s (s.next.write .w64 d x) d (x % ARM.u64) := by
  have eq : s.next.write .w64 d x = s.next.put d (x % ARM.u64) := by
    unfold ARM.State.write
    rw [ite_eq_right (by omega : d ≠ 31)]
    rfl
  rw [eq] at sem ⊢
  refine ⟨.cons live sem rfl (.nil _), live, rfl, ?_, ?_, ?_⟩
  · simp [ARM.State.put]
  · simp [ARM.State.put]
  · intro k ne
    simp [ARM.State.put, ne, ARM.State.next]

abbrev Chunk := Nat × Nat

def patch (x : Nat) (p : Chunk) : Nat :=
  ARM.movWide .movk .w64 x p.1 p.2 % ARM.u64

def digit (v i : Nat) : Chunk := (i, v / 65536 ^ i % 65536)

def base (inv : Bool) := if inv then ARM.u64 - 1 else 0

def skip (inv : Bool) := if inv then 65535 else 0

def first (d : Nat) (inv : Bool) (p : Chunk) : ARM.Inst :=
  if inv then .wide .movn .w64 d p.1 (65535 - p.2) else .wide .movz .w64 d p.1 p.2

theorem start_patch (inv : Bool) (p : Chunk) (part : p.1 < 4) (imm : p.2 < 65536) :
    ARM.movWide (if inv then .movn else .movz) .w64 0 p.1
      (if inv then 65535 - p.2 else p.2) % ARM.u64 = patch (base inv) p := by
  have cases4 : p.1 = 0 ∨ p.1 = 1 ∨ p.1 = 2 ∨ p.1 = 3 := by omega
  rcases cases4 with h|h|h|h <;> cases inv <;>
    simp only [patch, base, ARM.movWide, ARM.u64, ARM.modulus, ARM.Width.bits, h,
      Bool.false_eq_true, ite_true, ite_false] <;> omega

/-- After lane i-1 is installed the low lanes agree with v, and higher
lanes retain MOVZ's zeros or MOVN's ones. -/
def prefixValue (inv : Bool) (v i : Nat) : Nat :=
  v % 65536 ^ i + if inv then ARM.u64 - 65536 ^ i else 0

set_option maxRecDepth 8192 in
theorem patch_step (inv : Bool) (v i : Nat) (bound : i < 4) :
    (if (digit v i).2 = skip inv then prefixValue inv v i
     else patch (prefixValue inv v i) (digit v i)) = prefixValue inv v (i+1) := by
  have cases4 : i = 0 ∨ i = 1 ∨ i = 2 ∨ i = 3 := by omega
  cases inv <;> split <;> rename_i eq <;>
    unfold digit skip at eq <;> unfold prefixValue <;>
    simp only [ARM.u64, Bool.false_eq_true, ite_true, ite_false] at eq ⊢ <;>
    rcases cases4 with h|h|h|h <;> subst i <;> try omega
  all_goals simp only [patch, ARM.movWide, ARM.u64, digit]
  all_goals omega

def lanes (inv : Bool) (v : Nat) (ids : List Nat) : List Chunk :=
  (ids.map (digit v)).filter (fun p => p.2 != skip inv)

theorem lanes_step (inv : Bool) (v i : Nat) (bound : i < 4) (ids : List Nat) :
    (lanes inv v (i :: ids)).foldl patch (prefixValue inv v i) =
      (lanes inv v ids).foldl patch (prefixValue inv v (i+1)) := by
  rw [← patch_step inv v i bound]
  by_cases eq : (digit v i).2 = skip inv <;> simp [lanes, eq]

theorem reconstruct (inv : Bool) (v : Nat) :
    (lanes inv v (List.range 4)).foldl patch (base inv) = word v := by
  rw [show List.range 4 = [0,1,2,3] from rfl,
    show base inv = prefixValue inv v 0 by cases inv <;> simp [base, prefixValue, Nat.mod_one],
    lanes_step inv v 0 (by decide), lanes_step inv v 1 (by decide),
    lanes_step inv v 2 (by decide), lanes_step inv v 3 (by decide)]
  cases inv <;> simp [lanes, prefixValue, ARM.u64, word] <;> rfl


theorem patch_tail {d x : Nat} {s t : ARM.State} {a : List ARM.Inst}
    (written : Writes a s t d x) (hd : d < 31) (ps : List Chunk) :
    ∃ u, Writes (a ++ ps.map (fun p => .wide .movk .w64 d p.1 p.2)) s u d
      (ps.foldl patch x) := by
  induction ps generalizing a t x with
  | nil => exact ⟨t, by simpa using written⟩
  | cons p ps ih =>
    let i := ARM.Inst.wide .movk .w64 d p.1 p.2
    have one : ARM.execute t i = ([], t.next.write .w64 d (ARM.movWide .movk .w64 x p.1 p.2)) := by
      simp only [i, ARM.execute, ARM.State.zr, ite_eq_right (by omega : d ≠ 31), written.value]
    obtain ⟨u, done⟩ := ih (written.join (writes_word written.live hd one))
    exact ⟨u, by simpa only [List.append_assoc, List.singleton_append, List.map_cons,
      List.foldl_cons, i, patch] using done⟩

def fromLanes (d : Nat) (inv : Bool) : List Chunk → List ARM.Inst
  | [] => [.wide (if inv then .movn else .movz) .w64 d 0 0]
  | p :: ps => first d inv p :: ps.map (fun q => .wide .movk .w64 d q.1 q.2)

theorem write_lanes (s : ARM.State) (live : s.done = none) (d : Nat) (hd : d < 31)
    (v : Nat) (inv : Bool) :
    ∃ t, Writes (fromLanes d inv (lanes inv v (List.range 4))) s t d (word v) := by
  rw [← reconstruct inv v]
  cases selected : lanes inv v (List.range 4) with
  | nil =>
    have one : ARM.execute s (.wide (if inv then .movn else .movz) .w64 d 0 0) =
        ([], s.next.write .w64 d (base inv)) := by cases inv <;> rfl
    have eq : base inv % ARM.u64 = base inv := by cases inv <;> decide
    have writing := writes_word live hd one
    rw [eq] at writing
    exact ⟨_,writing⟩
  | cons p ps =>
    have mem : p ∈ lanes inv v (List.range 4) := by rw [selected]; simp
    obtain ⟨i, hi, eq⟩ := List.mem_map.mp (List.mem_filter.mp mem).1
    have part : p.1 < 4 := by rw [← eq]; exact List.mem_range.mp hi
    have imm : p.2 < 65536 := by rw [← eq]; exact Nat.mod_lt _ (by decide)
    have one : ARM.execute s (first d inv p) =
        ([], s.next.write .w64 d (ARM.movWide (if inv then .movn else .movz) .w64 0 p.1
          (if inv then 65535 - p.2 else p.2))) := by cases inv <;> rfl
    have writeFirst := writes_word live hd one
    rw [start_patch inv p part imm] at writeFirst
    exact patch_tail writeFirst hd ps

/-- All four lanes, either polarity, skipped lanes, and all-zero/all-one
inputs are covered by the same postcondition. -/
theorem materialize (s : ARM.State) (live : s.done = none) (d : Nat) (hd : d < 31)
    (v : Nat) :
    ∃ t, Writes (ARM.materialize d v) s t d (word v) := by
  let chunks := (List.range 4).map (digit v)
  let inv := decide ((chunks.filter (fun p => p.2 == 65535)).length >
    (chunks.filter (fun p => p.2 == 0)).length)
  have eq : ARM.materialize d v = fromLanes d inv (lanes inv v (List.range 4)) := by
    unfold ARM.materialize
    change (match lanes inv v (List.range 4) with
      | [] => [ARM.Inst.wide (if inv then .movn else .movz) .w64 d 0 0]
      | (part, imm) :: more =>
        (if inv then ARM.Inst.wide .movn .w64 d part (65535 - imm)
         else ARM.Inst.wide .movz .w64 d part imm) ::
        more.map (fun p : Chunk => ARM.Inst.wide .movk .w64 d p.1 p.2)) = _
    cases lanes inv v (List.range 4) <;> rfl
  rw [eq]
  exact write_lanes s live d hd v inv

end Flurry.Neo.TPDE.ArmRun
