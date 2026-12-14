import Std

/-! A scalar footprint. Two readers may share only the same live observation.
    A slot indexes storage, a generation identifies a lifetime, and a version
    identifies the contents within that lifetime. -/
namespace Flurry

structure Ref where
  slot : Nat
  generation : Nat
  deriving DecidableEq, Repr

structure Cell where
  generation : Nat
  version : Nat
  value : Nat
  deriving DecidableEq, Repr

def Cell.write (c : Cell) (v : Nat) : Cell :=
  { c with version := c.version + 1, value := v }

inductive Piece where
  | empty
  | half (cell : Cell)
  | full (cell : Cell)
  deriving DecidableEq, Repr

/-- The graph of partial addition on shares {0, 1/2, 1}. -/
inductive Join : Piece → Piece → Piece → Prop where
  | left (p) : Join .empty p p
  | right (p) : Join p .empty p
  | share (c) : Join (.half c) (.half c) (.full c)

theorem Join.comm {a b t} (h : Join a b t) : Join b a t := by
  cases h with
  | left => exact .right _
  | right => exact .left _
  | share => exact .share _

theorem Join.assoc {a b c ab t} (l : Join a b ab) (r : Join ab c t) :
    ∃ bc, Join b c bc ∧ Join a bc t := by
  cases l with
  | left => exact ⟨_, r, .left _⟩
  | right => exact ⟨_, .left _, r⟩
  | share => cases r; exact ⟨_, .right _, .share _⟩

theorem Join.unique {a b x y} (l : Join a b x) (r : Join a b y) : x = y := by
  cases l <;> cases r <;> rfl

abbrev Heap := Nat → Piece
abbrev Assertion := Heap → Prop

def empty : Heap := fun _ => .empty
def put (h : Heap) (i : Nat) (p : Piece) : Heap := fun j => if j = i then p else h j
def single (i : Nat) (p : Piece) : Heap := put empty i p

def Splits (h f t : Heap) : Prop := ∀ i, Join (h i) (f i) (t i)

def emp : Assertion := fun h => h = empty
def owns (i : Nat) (p : Piece) : Assertion := fun h => h = single i p
def star (P Q : Assertion) : Assertion :=
  fun t => ∃ h f, Splits h f t ∧ P h ∧ Q f

infixr:70 " ∗ " => star

theorem Splits.comm {h f t} (s : Splits h f t) : Splits f h t :=
  fun i => (s i).comm

theorem Splits.assoc {a b c ab t} (l : Splits a b ab) (r : Splits ab c t) :
    ∃ bc, Splits b c bc ∧ Splits a bc t := by
  obtain ⟨bc, hs⟩ := Classical.skolem.mp (fun i => (l i).assoc (r i))
  exact ⟨bc, fun i => (hs i).1, fun i => (hs i).2⟩

theorem Splits.unique {h f x y} (l : Splits h f x) (r : Splits h f y) : x = y :=
  funext fun i => (l i).unique (r i)

theorem Splits.replace {h f t} (s : Splits h f t) (i : Nat) (free : f i = .empty)
    (p : Piece) : Splits (put h i p) f (put t i p) := by
  intro j
  by_cases e : j = i
  · subst j
    simpa [put, free] using Join.right p
  · simpa [put, e] using s j

theorem star_comm (P Q : Assertion) : P ∗ Q = Q ∗ P := by
  funext t
  apply propext
  constructor <;> rintro ⟨h, f, s, hp, hq⟩ <;> exact ⟨f, h, s.comm, hq, hp⟩

private theorem reassoc {P Q R : Assertion} {t} (p : ((P ∗ Q) ∗ R) t) :
    (P ∗ Q ∗ R) t := by
  obtain ⟨_, c, r, ⟨a, b, l, ha, hb⟩, hc⟩ := p
  obtain ⟨bc, sj, sk⟩ := l.assoc r
  exact ⟨a, bc, sk, ha, b, c, sj, hb, hc⟩

theorem star_assoc (P Q R : Assertion) : (P ∗ Q) ∗ R = P ∗ Q ∗ R := by
  funext t
  apply propext
  refine ⟨reassoc, ?_⟩
  rw [star_comm P (Q ∗ R), star_comm Q R, star_comm (P ∗ Q) R, star_comm P Q]
  exact reassoc

theorem star_emp (P : Assertion) : P ∗ emp = P := by
  funext t
  apply propext
  constructor
  · rintro ⟨h, _, s, hp, rfl⟩
    exact s.unique (fun i => Join.right (h i)) ▸ hp
  · exact fun hp => ⟨t, empty, fun i => .right (t i), hp, rfl⟩

theorem split_readers (i : Nat) (c : Cell) :
    owns i (.half c) ∗ owns i (.half c) = owns i (.full c) := by
  have s : Splits (single i (.half c)) (single i (.half c)) (single i (.full c)) := by
    intro j
    by_cases e : j = i
    · simpa [single, put, e] using Join.share c
    · simpa [single, put, e, empty] using Join.left .empty
  funext t
  apply propext
  constructor
  · rintro ⟨_, _, sj, rfl, rfl⟩
    exact sj.unique s
  · rintro rfl
    exact ⟨_, _, s, rfl, rfl⟩

theorem no_duplicate_owner (i : Nat) (a b : Cell) (t : Heap) :
    ¬ (owns i (.full a) ∗ owns i (.full b)) t := by
  rintro ⟨_, _, s, rfl, rfl⟩
  have h := s i
  simp [single, put] at h
  cases h

end Flurry
