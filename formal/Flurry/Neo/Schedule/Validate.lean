import Flurry.Neo.Schedule.Mach
import Flurry.Neo.Mach.Raw

/-!
Validate two producer snapshots. Unlike `schedule`, this path never falls
back silently: a false result means the snapshots have no certificate
from this validator. Alignment is a separate layout concern.
-/

namespace Flurry.Neo.Schedule

open Mach

structure Policy where
  phase : Phase
  movable : Inst → Bool
  evex : Bool := false

def Policy.atBlock (p : Policy) (f : Func) (idx : Nat) (b : Block) : Context :=
  context f b idx p.phase p.movable p.evex

def verifyPair (p : Policy) (f : Func) (idx : Nat) (b d : Block) : Bool :=
  let alignment := match p.phase with
    | .preRA => b.alignBytes
    | .postRA => d.alignBytes
  decide ({ b with insts := d.insts, alignBytes := alignment } = d) &&
  (if hasEdits f idx then decide (b.insts = d.insts)
   else check (allowed (p.atBlock f idx b)) b.insts d.insts)

def verifyIndex (p : Policy) (f g : Func) (idx : Nat) : Bool :=
  match f.blocks[idx]?, g.blocks[idx]? with
  | some b, some d => verifyPair p f idx b d
  | _, _ => false

def validate (p : Policy) (f g : Func) : Bool :=
  decide ({ f with blocks := g.blocks, epoch := g.epoch } = g) &&
  (decide (f.blocks.length = g.blocks.length) &&
    (List.range f.blocks.length).all (verifyIndex p f g))

def validateRaw (p : Policy) (f g : Raw.MachFunc) : Bool :=
  match f.decode, g.decode with
  | some src, some dst => validate p src dst
  | _, _ => false

theorem raw_success {p : Policy} {f g : Raw.MachFunc} (ok : validateRaw p f g = true) :
    ∃ src dst, f.decode = some src ∧ g.decode = some dst ∧ validate p src dst = true := by
  cases hf : f.decode with
  | none => simp [validateRaw, hf] at ok
  | some src =>
    cases hg : g.decode with
    | none => simp [validateRaw, hf, hg] at ok
    | some dst => exact ⟨src, dst, rfl, rfl, by simpa [validateRaw, hf, hg] using ok⟩

variable {p : Policy} {f g : Func} {idx : Nat} {b d : Block}

theorem verified_pair (ok : validate p f g = true) (fetch : f.blocks[idx]? = some b) :
    ∃ d, g.blocks[idx]? = some d ∧ verifyPair p f idx b d = true := by
  have checked := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).2).2
  have lt : idx < f.blocks.length := by
    apply Decidable.by_contra
    intro ge
    have absent : f.blocks[idx]? = none := List.getElem?_eq_none_iff.mpr (by omega)
    rw [absent] at fetch
    contradiction
  have good := List.all_eq_true.mp checked idx (List.mem_range.mpr lt)
  cases dest : g.blocks[idx]? with
  | none => simp [verifyIndex, fetch, dest] at good
  | some target =>
    exact ⟨target, rfl, by simpa [verifyIndex, fetch, dest] using good⟩

theorem verified_order (ok : verifyPair p f idx b d = true) :
    check (allowed (p.atBlock f idx b)) b.insts d.insts = true := by
  have h := (Bool.and_eq_true_iff.mp ok).2
  by_cases edits : hasEdits f idx = true
  · have equal : b.insts = d.insts := by simpa [edits] using h
    rw [equal]
    exact check_refl _ _
  · simpa [edits] using h

theorem verified_edges (ok : verifyPair p f idx b d = true) :
    b.params = d.params ∧ b.preds = d.preds ∧ b.succs = d.succs := by
  have h := of_decide_eq_true (Bool.and_eq_true_iff.mp ok).1
  have params := congrArg Block.params h
  have preds := congrArg Block.preds h
  have succs := congrArg Block.succs h
  exact ⟨params, preds, succs⟩

theorem verified_edits (ok : verifyPair p f idx b d = true) (edits : hasEdits f idx = true) :
    b.insts = d.insts := by
  simpa [edits] using (Bool.and_eq_true_iff.mp ok).2

theorem verified_pool (ok : validate p f g = true) : f.imm64Pool = g.imm64Pool :=
  by
    have h := of_decide_eq_true (Bool.and_eq_true_iff.mp ok).1
    have pool := congrArg Func.imm64Pool h
    exact pool

theorem same_evaluator (pool : f.imm64Pool = g.imm64Pool) :
    pureStep f = pureStep g := by
  have readEq : readInput f = readInput g := by
    funext r o
    simp only [readInput, pool]
  funext i r
  have runEq : runPure f i = runPure g i := by
    funext s
    simp only [runPure, readEq]
  simp only [pureStep, runEq]

/-- A block-level contract that applies on every visit and does not
require a bound on loop iterations or a fixed initial register map. -/
theorem verified_pure (ok : validate p f g = true) (fetch : f.blocks[idx]? = some b) :
    ∃ target, g.blocks[idx]? = some target ∧
      b.insts.Perm target.insts ∧ b.params = target.params ∧ b.succs = target.succs ∧
      ∀ s, run (pureStep f) b.insts s = run (pureStep g) target.insts s := by
  obtain ⟨target, dest, valid⟩ := verified_pair ok fetch
  have comm : Commutes (allowed (p.atBlock f idx b)) (pureStep f) :=
    fun a x h => pure_commutes f a x (Bool.and_eq_true_iff.mp h).1
  obtain ⟨perm, execute⟩ := check_spec comm (verified_order valid)
  obtain ⟨params, _, edges⟩ := verified_edges valid
  refine ⟨target, dest, perm, params, edges, ?_⟩
  intro s
  rw [← same_evaluator (verified_pool ok)]
  exact execute s

/-- A path can repeat block IDs. The callback transports a successful
register file across an edge, with access to successor ordinals, edge
arguments and original parameter IDs. -/
def along (f : Func) (transfer : Nat → List VReg → List Edge → RegFile → Option RegFile) :
    List Nat → Option RegFile → Option RegFile
  | [], r => r
  | k :: ks, r =>
    match f.blocks[k]? with
    | none => none
    | some block =>
      let after := run (pureStep f) block.insts r
      along f transfer ks (after.bind (transfer k block.params block.succs))

theorem verified_path (ok : validate p f g = true)
    (transfer : Nat → List VReg → List Edge → RegFile → Option RegFile)
    (path : List Nat) (r : Option RegFile) :
    along f transfer path r = along g transfer path r := by
  induction path generalizing r with
  | nil => rfl
  | cons k ks ih =>
    cases h : f.blocks[k]? with
    | none =>
      have len : f.blocks.length = g.blocks.length :=
        of_decide_eq_true (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp ok).2).1
      have bound := List.getElem?_eq_none_iff.mp h
      have miss : g.blocks[k]? = none := List.getElem?_eq_none_iff.mpr (by omega)
      simp only [along, h, miss]
    | some block =>
      obtain ⟨target, ht, _, params, edges, eq⟩ := verified_pure ok h
      simp only [along, h, ht, params, edges, eq, ih]

end Flurry.Neo.Schedule
