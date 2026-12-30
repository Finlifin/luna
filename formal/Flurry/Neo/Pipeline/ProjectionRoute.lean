import Flurry.Neo.Pipeline.ProjectionDomain

/-! The x86 baseline SIMD fallback can request TPDE even during optimizing
compilation. An accepted scalar projection cannot take this fallback. -/
namespace Flurry.Neo.Pipeline.Projection
open TPDE Driver
variable {g body : Flow.Graph} {cfg : Config} {b : Body} {p : Product}
  {o : Options} {u : IIR.IirUnit} {bs : Hydrate.Bytes}

theorem Original.scalar {ret ids defs known} (orig : Original g ret ids defs known)
    {i : Nat} {n : Flow.Node} (mem : i ∈ ids) (atI : g.node? i = some n) :
    liveVector n = false := by
  induction orig with
  | done loc op _ _ _ =>
    have eq := List.mem_singleton.mp mem
    subst i
    have same := Option.some.inj (atI.symm.trans loc.node)
    simp [liveVector, same, op]
  | erase loc op _ _ _ ih
  | literal loc op _ _ _ _ ih
  | binary loc op _ _ _ _ _ _ ih =>
    rcases List.mem_cons.mp mem with eq | tail
    · subst i
      have same := Option.some.inj (atI.symm.trans loc.node)
      simp [liveVector, same, op]
    · exact ih tail

theorem noVector (projected : forDirect g = some body)
    (accepted : certify cfg body = some (b,p)) : g.nodes.any liveVector = false := by
  obtain ⟨plan⟩ := plan projected
  obtain ⟨r, entry, _, rows⟩ := (source projected (certified accepted).1).root
  have root : g.region? g.root = some plan.root := by
    simp [Flow.Graph.region?, plan.zero, plan.roots]
  have same := Option.some.inj (entry.symm.trans root)
  subst r
  cases vector : g.nodes.any liveVector with
  | false => rfl
  | true =>
    obtain ⟨n, mem, flag⟩ := List.any_eq_true.mp vector
    obtain ⟨i, atI⟩ := List.mem_iff_getElem?.mp mem
    have valid : g.validNode i n = true :=
      List.all_eq_true.mp (Bool.and_eq_true_iff.mp plan.valid).2 (n,i)
        (List.mk_mem_zipIdx_iff_getElem?.mpr atI)
    have live := (Bool.and_eq_true_iff.mp flag).1
    have notDead : n.flags.dead = false := by simpa using live
    have included : i ∈ plan.root.nodes := by
      simp only [Flow.Graph.validNode, notDead, Bool.false_or, Flow.Graph.region?, plan.roots] at valid
      cases region : n.region with
      | zero =>
        simp only [region, List.getElem?_cons_zero, Option.any_some, Bool.and_eq_true,
          List.contains_iff_mem] at valid
        exact valid.1.1.1.1.1.1
      | succ k => simp [region] at valid
    have h := rows.scalar included atI
    rw [flag] at h
    contradiction

theorem debug (ok : generate o u g .direct = .ok bs) : o.profile = .debug := by
  obtain ⟨_, _, _, projected, accepted, _, _⟩ := generated ok
  have scalar := noVector projected accepted
  cases enabled : o.direct with
  | true => simp [Options.profile, enabled]
  | false =>
    have notTPDE : route o g = .mach := by simp [route, enabled, scalar]
    simp [generate, notTPDE] at ok
    split at ok <;> try contradiction
    split at ok <;> contradiction

theorem noMiddle {r : Request} {before : Flow.Graph}
    (ok : Accepted r u before g bs) (tpde : r.path = .direct) :
    r.changes = [] ∧ before = g := by
  have code := ok.code
  rw [tpde] at code
  have phasesZero : phases r = [] := by
    simp [phases, FlowOpt.midend, FlowOpt.Decisions.withOptions, debug code]
  have changes : r.changes = [] := List.map_eq_nil_iff.mp (ok.order.trans phasesZero)
  have same := ok.middle
  rw [changes, phasesZero] at same
  exact ⟨changes, by simpa [FlowOpt.Replay.replay, ok.first] using same⟩

end Flurry.Neo.Pipeline.Projection
