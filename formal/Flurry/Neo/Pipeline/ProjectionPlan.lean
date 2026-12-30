import Flurry.Neo.Pipeline.Replay
import Flurry.Neo.Pipeline.ProjectionRows

/-!
Invert the actual filter and packet rewrite performed by forDirect. A
successful TPDE inspection of the result induces a derivation of Original
over the entire source schedule, including the erased rows.
-/
namespace Flurry.Neo.Pipeline.Projection
open TPDE

abbrev Row := Nat × Flow.Node

def erase (g : Flow.Graph) (i : Nat) (n : Flow.Node) :=
  n.op == .const_unit && n.packet.isNone && references g i == 0

def kept (g : Flow.Graph) (rows : List Row) : List Nat :=
  (rows.filter fun row => !erase g row.1 row.2).map Prod.fst

def edited (g : Flow.Graph) (last : Nat) (result : Flow.Val) (n : Flow.Node) (i : Nat) :=
  if i = last then {n with packet := some {inputs := [result]}}
  else if erase g i n then {n with flags := {n.flags with dead := true}}
  else n

def output (g : Flow.Graph) (root : Flow.Region) (rows : List Row)
    (last : Nat) (result : Flow.Val) : Flow.Graph :=
  { g with
    nodes := g.nodes.zipIdx.map fun (n,i) => edited g last result n i
    regions := [{root with nodes := kept g rows, results := [], stateIn := [], stateOut := []}] }

structure Plan (g body : Flow.Graph) where
  root : Flow.Region
  rows : List Row
  last : Nat
  ret : Flow.Node
  result : Flow.Val
  valid : g.valid = true
  zero : g.root = 0
  roots : g.regions = [root]
  ordinary : g.sret = none
  scheduled : root.nodes.mapM (viewRow g) = some rows
  ends : ∃ init, rows = init ++ [(last,ret)]
  op : ret.op = .early_exit
  inputs : ret.inputs = [result]
  mode : RetAux ret.aux
  image : body = output g root rows last result

variable {g body : Flow.Graph}

theorem plan (ok : forDirect g = some body) : Nonempty (Plan g body) := by
  unfold forDirect at ok
  cases hv : g.valid with
  | false => simp [hv, guard] at ok; cases ok
  | true =>
    simp only [hv, guard, ↓reduceIte, pure_bind] at ok
    split at ok <;> try contradiction
    rename_i r roots
    split at ok <;> try contradiction
    rename_i shape
    rw [pure_bind] at ok
    split at ok <;> try contradiction
    rename_i ordinary
    rw [pure_bind] at ok
    cases sched : r.nodes.mapM (viewRow g) with
    | none => rw [sched] at ok; contradiction
    | some rows =>
      rw [sched] at ok
      change ((pure rows : Option _) >>= _) = some body at ok
      rw [pure_bind] at ok
      split at ok <;> try contradiction
      rw [pure_bind] at ok
      split at ok <;> try contradiction
      rename_i last ret tail ends
      split at ok <;> try contradiction
      rename_i result inputs
      split at ok <;> try contradiction
      rename_i mode
      rw [pure_bind] at ok
      split at ok <;> try contradiction
      rw [pure_bind] at ok
      split at ok <;> try contradiction
      rw [pure_bind] at ok
      split at ok <;> try contradiction
      rw [pure_bind] at ok
      refine ⟨⟨r, rows, last, ret, result, hv, shape.1, roots, ordinary.1, sched,
        ⟨tail.reverse, ?_⟩, mode.1, inputs, mode.2.2, (Option.some.inj ok).symm⟩⟩
      simpa using congrArg List.reverse ends

theorem schedule {ids : List Nat} {rows : List Row}
    (h : ids.mapM (viewRow g) = some rows) :
    rows.map Prod.fst = ids ∧ ∀ p ∈ rows, g.node? p.1 = some p.2 ∧ p.2.region = g.root := by
  induction ids generalizing rows with
  | nil => cases h; exact ⟨rfl, by simp⟩
  | cons i ids ih =>
    cases n : g.node? i with
    | none => simp [List.mapM_cons, viewRow, n] at h
    | some node =>
      by_cases r : node.region = g.root
      · cases rest : ids.mapM (viewRow g) with
        | none => simp [List.mapM_cons, viewRow, guard, n, r, rest] at h
        | some more =>
          have eq : (i,node) :: more = rows := by
            simpa [List.mapM_cons, viewRow, guard, n, r, rest] using h
          subst rows
          obtain ⟨names, nodes⟩ := ih rest
          refine ⟨congrArg (i :: ·) names, ?_⟩
          intro p hp
          rcases List.mem_cons.mp hp with rfl | hm
          · exact ⟨n,r⟩
          · exact nodes p hm
      · simp [List.mapM_cons, viewRow, guard, n, r] at h
        cases h

theorem Plan.region (p : Plan g body) : g.validRegion 0 p.root = true := by
  have all := (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp p.valid).1).2
  rw [p.roots] at all
  exact List.all_eq_true.mp all (p.root, 0) (List.mem_cons_self ..)

theorem Plan.live (p : Plan g body) (row : Row) (mem : row ∈ p.rows) :
    Located g row.1 row.2 := by
  obtain ⟨names, entries⟩ := schedule p.scheduled
  obtain ⟨node, region⟩ := entries row mem
  have allRegion := (Bool.and_eq_true_iff.mp p.region).1
  have inSchedule : row.1 ∈ p.root.nodes := by rw [← names]; exact List.mem_map_of_mem mem
  have live := List.all_eq_true.mp (Bool.and_eq_true_iff.mp allRegion).2 _ inSchedule
  simp only [node, Option.any_some, Bool.and_eq_true, Bool.not_eq_true'] at live
  have valid : g.validNode row.1 row.2 = true :=
    List.all_eq_true.mp (Bool.and_eq_true_iff.mp p.valid).2 (row.2, row.1)
      (List.mk_mem_zipIdx_iff_getElem?.mpr node)
  have root : g.region? row.2.region = some p.root := by
    simp [region, Flow.Graph.region?, p.roots, p.zero]
  simp only [Flow.Graph.validNode, live.1, Bool.false_or, root, Option.any_some,
    Bool.and_eq_true] at valid
  exact ⟨node, region, live.1, valid.1.1.1.1.2⟩

theorem Plan.nodeAt (p : Plan g body) {i n} (loc : Located g i n) :
    body.node? i = some (edited g p.last p.result n i) := by
  have eq : g.nodes[i]? = some n := loc.node
  simp [p.image, output, Flow.Graph.node?, List.getElem?_zipIdx, eq]

theorem Plan.nodeUnchanged (p : Plan g body) {i n} (loc : Located g i n)
    (before : i ≠ p.last) (keep : erase g i n = false) :
    body.node? i = some n := by
  rw [p.nodeAt loc]
  simp [edited, before, keep]

theorem Plan.nodup (p : Plan g body) : (p.rows.map Prod.fst).Nodup := by
  rw [(schedule p.scheduled).1]
  have h := p.region
  simp only [Flow.Graph.validRegion, Bool.and_eq_true, decide_eq_true_eq] at h
  exact h.1.1.1.1.1.1.1.2.2.2

theorem Plan.arg (p : Plan g body) (i : Nat) : Flow.Val.out i ∉ p.root.args := by
  have h := p.region
  simp only [Flow.Graph.validRegion, Bool.and_eq_true] at h
  intro mem
  have invalid : false = true := List.all_eq_true.mp h.1.1.1.1.1.1.2 _ mem
  contradiction

theorem kept_cons (row : Row) (rows : List Row) :
    kept g (row :: rows) =
      if erase g row.1 row.2 then kept g rows else row.1 :: kept g rows := by
  cases h : erase g row.1 row.2 <;> simp [kept, h]

theorem Plan.kept_last (p : Plan g body) (init : List Row) :
    kept g (init ++ [(p.last,p.ret)]) = kept g init ++ [p.last] := by
  have h : erase g p.last p.ret = false := by simp [erase, p.op]
  simp [kept, List.filter_append, h]

theorem Plan.restore (p : Plan g body) (init : List Row)
    (ret : Flow.Val) (defs : List Definition) (known : List Flow.Val)
    (within : ∀ row ∈ init ++ [(p.last,p.ret)], row ∈ p.rows)
    (unique : ((init ++ [(p.last,p.ret)]).map Prod.fst).Nodup)
    (fresh : ∀ i ∈ (init ++ [(p.last,p.ret)]).map Prod.fst, Flow.Val.out i ∉ known)
    (projected : Rows body ret (kept g (init ++ [(p.last,p.ret)])) defs known) :
    Original g ret ((init ++ [(p.last,p.ret)]).map Prod.fst) defs known := by
  induction init generalizing defs known with
  | nil =>
    have loc := p.live _ (within (p.last,p.ret) (List.mem_cons_self ..))
    rw [p.kept_last] at projected
    change Rows body ret [p.last] defs known at projected
    cases projected with
    | done atLast _ packet used =>
      have eq := Option.some.inj (atLast.node.symm.trans (p.nodeAt loc))
      simp only [eq, edited, ↓reduceIte, Option.some.injEq, Flow.Packet.mk.injEq] at packet
      have same : p.result = ret := by simpa using packet
      rw [← same] at used ⊢
      exact .done loc p.op p.inputs p.mode used
    | literal _ _ _ _ _ next => cases next
    | binary _ _ _ _ _ _ _ next => cases next
  | cons row init ih =>
    obtain ⟨i,n⟩ := row
    let rest := init ++ [(p.last,p.ret)]
    have loc : Located g i n := p.live (i,n) (within _ (List.mem_cons_self ..))
    have subset : ∀ row ∈ rest, row ∈ p.rows :=
      fun row hr => within row (List.mem_cons_of_mem _ hr)
    change (i :: rest.map Prod.fst).Nodup at unique
    obtain ⟨before, nodup⟩ := List.nodup_cons.mp unique
    have earlier : i ≠ p.last := by
      intro same
      apply before
      simp [rest, same]
    have disjoint : ∀ j ∈ rest.map Prod.fst, Flow.Val.out j ∉ known :=
      fun j hj => fresh j (List.mem_cons_of_mem i hj)
    have newKnown : ∀ j ∈ rest.map Prod.fst, Flow.Val.out j ∉ Flow.Val.out i :: known := by
      intro j hj
      have ne : j ≠ i := by rintro rfl; contradiction
      simp [ne, disjoint j hj]
    change Rows body ret (kept g ((i,n) :: rest)) defs known at projected
    rw [kept_cons] at projected
    cases drop : erase g i n with
    | true =>
      have op : n.op = .const_unit := by
        exact eq_of_beq (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp drop).1).1
      have input : n.inputs = [] := by
        have hp := Option.isNone_iff_eq_none.mp
          (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp drop).1).2
        simp [Flow.Node.inputs, hp]
      simp only [drop, ite_true] at projected
      exact .erase loc op input (fresh i (List.mem_cons_self ..))
        (ih _ _ subset nodup disjoint projected)
    | false =>
      have same := p.nodeUnchanged loc earlier drop
      have nonempty : kept g rest ≠ [] := by
        unfold rest
        rw [p.kept_last]
        simp
      simp only [drop, Bool.false_eq_true, ite_false] at projected
      generalize hk : kept g rest = ids at projected
      cases projected with
      | done => exact (nonempty hk).elim
      | literal place op inputs ty fits tail =>
        have eq := Option.some.inj (same.symm.trans place.node)
        cases eq
        rw [← hk] at tail
        exact .literal loc op inputs ty fits (ih _ _ subset nodup newKnown tail)
      | binary place op inputs ty mode hx hy tail =>
        have eq := Option.some.inj (same.symm.trans place.node)
        cases eq
        rw [← hk] at tail
        exact .binary loc op inputs ty mode hx hy (ih _ _ subset nodup newKnown tail)

theorem source {b : Body} (projected : forDirect g = some body)
    (corr : Corresponds body b) : Source g b := by
  obtain ⟨p⟩ := plan projected
  obtain ⟨r, entry, args, rows⟩ := corr.root
  have root : g.region? g.root = some p.root := by
    simp [Flow.Graph.region?, p.zero, p.roots]
  simp only [Flow.Graph.region?, p.image, output, p.zero, List.getElem?_cons_zero,
    Option.some.injEq] at entry
  subst r
  change p.root.args = b.args at args
  change Rows body b.result (kept g p.rows) b.defs b.args at rows
  refine ⟨p.valid, p.ordinary, p.root, root, args, ?_⟩
  rw [← (schedule p.scheduled).1]
  obtain ⟨init, eq⟩ := p.ends
  rw [eq] at rows ⊢
  refine p.restore init _ _ _ ?_ ?_ ?_ rows
  · rw [← eq]
    exact fun _ mem => mem
  · rw [← eq]
    exact p.nodup
  · rw [← args]
    exact fun i _ => p.arg i

end Flurry.Neo.Pipeline.Projection
