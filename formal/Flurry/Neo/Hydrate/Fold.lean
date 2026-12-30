import Flurry.Neo.Hydrate.Graph

/-!
Structural counterpart of relocation_icf and run_safe_icf. The model
compares bytes and binding rows directly. No assumption about a digest
function is used. Each iteration refines a partition by comparing *ordered*
old successor classes. After 32 inconclusive iterations no fold is taken.
-/
namespace Flurry.Neo.Hydrate

def referencedAsData (g : Graph) (t : Id) : Bool :=
  g.live.any fun src =>
    match getSection g.ps src with
    | none => false
    | some s => s.relocs.any fun r =>
      !r.isBranch g.cfg.arch &&
      ((resolve g.ps g.syms src.cgu r.target).map (·.id) == some t)

def pinned (g : Graph) (t : Id) : Bool :=
  referencedAsData g t || g.patches.any (·.1 == t) ||
  match g.ps[t.cgu]? with
  | none => true
  | some p => p.exports.any (fun e => e.sectionIdx == t.idx && e.visibility == .externDynamic)

def eligible (g : Graph) (i : Id) : Bool :=
  match getSection g.ps i with
  | none => false
  | some s =>
    decide (i ∈ g.live) && s.foldable && !s.writable &&
    !s.kind.mutableData && !s.addressTaken && !pinned g i

structure BindingRow where
  site : Nat
  kind : Nat
  addend : Int
  imported : Option (String × Nat)
  deriving DecidableEq

def row (g : Graph) (i : Id) (r : Reloc) : BindingRow :=
  let imported := match r.target with
    | .localSec _ => none
    | .imported _ => (resolve g.ps g.syms i.cgu r.target).map fun b => (b.name, b.offset)
  ⟨r.offset, r.kind, r.addend, imported⟩

def sameBody (g : Graph) (i j : Id) : Bool :=
  match getSection g.ps i, getSection g.ps j with
  | some a, some b =>
    a.kind == b.kind && a.alignLog == b.alignLog && a.bytes == b.bytes &&
      decide (a.relocs.map (row g i) = b.relocs.map (row g j))
  | _, _ => false

def targets (g : Graph) (i : Id) : List Id :=
  match getSection g.ps i with
  | none => []
  | some s => s.relocs.filterMap fun r => (resolve g.ps g.syms i.cgu r.target).map (·.id)

abbrev Partition := List (Id × Id)

def leader (p : Partition) (i : Id) : Id :=
  ((p.find? (·.1 == i)).map Prod.snd).getD i

def compatible (g : Graph) (p : Partition) (i j : Id) : Bool :=
  eligible g i && eligible g j && sameBody g i j &&
  decide ((targets g i).map (leader p) = (targets g j).map (leader p))

def classify (g : Graph) (eqv : Id → Id → Bool) : Partition :=
  let ids := allIds g.ps
  ids.map fun i => (i, (ids.find? (eqv i)).getD i)

def refineOnce (g : Graph) (p : Partition) : Partition :=
  classify g fun i j => leader p i == leader p j && compatible g p i j

def stabilize (g : Graph) (p : Partition) : Nat → Partition
  | 0 => []
  | n+1 =>
    let q := refineOnce g p
    if p = q then p else stabilize g q n

def initialPartition (g : Graph) : Partition :=
  classify g fun i j => eligible g i && eligible g j && sameBody g i j

def certified (g : Graph) (p : Partition) : Bool :=
  g.live.all fun i =>
    let j := leader p i
    j == i || (leader p j == j && compatible g p i j)

/-- Replay a fold certificate, failing closed on non-idempotent leaders,
pin violations, or any discrepancy between target classes. -/
def folds (g : Graph) : Partition :=
  let p := stabilize g (initialPartition g) 32
  if g.cfg.icf && certified g p then p else []

def FoldSound (g : Graph) (p : Partition) : Prop :=
  ∀ i ∈ g.live, leader p i ≠ i →
    leader p (leader p i) = leader p i ∧
    eligible g i = true ∧ eligible g (leader p i) = true ∧
    sameBody g i (leader p i) = true ∧
    (targets g i).map (leader p) = (targets g (leader p i)).map (leader p)

theorem replay_sound {g : Graph} {p : Partition} (h : certified g p = true) :
    FoldSound g p := by
  intro i hi hne
  have hh := List.all_eq_true.mp h i hi
  simp only [Bool.or_eq_true, beq_iff_eq, Bool.and_eq_true, compatible,
    decide_eq_true_eq] at hh
  rcases hh with e | ⟨h₁,⟨⟨h₂,h₃⟩,h₄⟩,h₅⟩
  · exact False.elim (hne e)
  · exact ⟨h₁,h₂,h₃,h₄,h₅⟩

theorem folds_sound (g : Graph) : FoldSound g (folds g) := by
  unfold folds
  dsimp only
  split
  · rename_i h
    exact replay_sound (Bool.and_eq_true_iff.mp h).2
  · intro i _ hne
    exact False.elim (hne rfl)

theorem no_alias_pinned (g : Graph) (i : Id) (hi : i ∈ g.live)
    (hp : pinned g i = true) : leader (folds g) i = i := by
  by_cases he : leader (folds g) i = i
  · exact he
  have ha := (folds_sound g i hi he).2.1
  unfold eligible at ha
  split at ha <;> simp [hp] at ha

theorem distinct_pinned (g : Graph) (i j : Id) (hi : i ∈ g.live) (hj : j ∈ g.live)
    (hp : pinned g i = true) (hq : pinned g j = true) (hne : i ≠ j) :
    leader (folds g) i ≠ leader (folds g) j := by
  rw [no_alias_pinned g i hi hp, no_alias_pinned g j hj hq]
  exact hne

end Flurry.Neo.Hydrate
