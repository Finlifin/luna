import Flurry.Neo.Recorded.Sum.Attribution

/-! Reconstruct the endpoint plan from the committed data. The caller
supplies only the driver's options and the IIR recursion budget. The
decoder uses the same default scheduling and allocation parameters as
the recorded leaf proofs. -/
namespace Flurry.Neo.Recorded.Recovery
open Pipeline Pipeline.Endpoint

def candidate (s : Sample) (o : Driver.Options) (depth : Nat) : Option Plan := do
  let before ← Capture.graphOf s.lower
  let after ← Capture.graphOf s.optimized
  let ev ← evidence s.path
  let bytes ← (generate o s.source after (.optimizing ev)).toOption
  return ⟨o,depth,before,after,ev,bytes⟩

def recover (s : Sample) (o : Driver.Options) (depth : Nat) : Option Plan :=
  (candidate s o depth).filter (check s)

def Defaults (ev : Evidence) : Prop :=
  ev.threaded = false ∧ ev.config = {} ∧ ev.fuel = 10

private def decodeStep (row : Driver.Pass × Mach.Raw.MachFunc) : Option Change := do
  return ⟨row.1,← row.2.decode⟩

theorem decodeSteps {xs : List (Driver.Pass × Mach.Raw.MachFunc)} {ys : List Change}
    (h : Capture.agrees Capture.machChangeOK xs ys = true) :
    xs.mapM decodeStep = some ys := by
  induction xs generalizing ys with
  | nil => cases ys <;> first | rfl | contradiction
  | cons x xs ih =>
    cases ys with
    | nil => contradiction
    | cons y ys =>
      obtain ⟨p,row⟩ := x
      obtain ⟨q,f⟩ := y
      simp only [Capture.agrees,Capture.machChangeOK,Capture.machOK,
        Bool.and_eq_true,decide_eq_true_eq] at h
      obtain ⟨⟨rfl,decoded⟩,tail⟩ := h
      rw [List.mapM_cons,ih tail]
      simp [decodeStep,decoded]

theorem decodePath {path : Capture.Path} {ev : Evidence}
    (ok : path.matchesRequest (.optimizing ev) = true) (params : Defaults ev) :
    evidence path = some ev := by
  cases path with
  | direct => contradiction
  | mach first outputs =>
    obtain ⟨threaded,selected,changes,config,fuel⟩ := ev
    obtain ⟨rfl,rfl,rfl⟩ := params
    simp only [Capture.Path.matchesRequest,Capture.machOK,Bool.and_eq_true,decide_eq_true_eq] at ok
    have steps := decodeSteps ok.2
    have same : evidence (.mach first outputs) = (do
        let start ← first.decode
        let tail ← outputs.mapM decodeStep
        return {selected := start,changes := tail,fuel := 10}) := rfl
    rw [same,ok.1,steps]
    rfl

variable {s : Sample} {p : Plan} {o : Driver.Options} {depth : Nat}

theorem complete (ok : check s p = true) (params : Defaults p.ev) :
    recover s p.options p.depth = some p := by
  have a := checked.mp ok
  have proposal : candidate s p.options p.depth = some p := by
    simp only [candidate,a.first,a.last,decodePath a.snapshots params,Option.bind_eq_bind,
      Option.bind_some,a.code]
    rfl
  simp [recover,proposal,ok]

theorem defaults {path : Capture.Path} {ev : Evidence} (evEq : evidence path = some ev) :
    Defaults ev := by
  cases path with
  | direct => contradiction
  | mach first outputs =>
    simp only [evidence,Option.bind_eq_bind,Option.bind_eq_some_iff] at evEq
    obtain ⟨_,_,_,_,eq⟩ := evEq
    cases eq
    exact ⟨rfl,rfl,rfl⟩

theorem sound (h : recover s o depth = some p) :
    p.options = o ∧ p.depth = depth ∧ Defaults p.ev ∧ check s p = true := by
  obtain ⟨hc,ok⟩ := Option.filter_eq_some_iff.mp h
  unfold candidate at hc
  simp only [Option.bind_eq_bind,Option.bind_eq_some_iff] at hc
  obtain ⟨before,_,after,_,ev,evEq,bs,_,eq⟩ := hc
  cases eq
  refine ⟨rfl,rfl,?_,ok⟩
  exact defaults evEq

theorem unique {q : Plan} (hp : check s p = true) (hq : check s q = true)
    (dp : Defaults p.ev) (dq : Defaults q.ev)
    (opts : p.options = q.options) (fuel : p.depth = q.depth) : p = q := by
  have left := complete hp dp
  rw [opts,fuel,complete hq dq] at left
  exact Option.some.inj left.symm

private theorem withOptions (ok : check s p = true) (params : Defaults p.ev)
    (opts : p.options = o) (budget : p.depth = depth) :
    recover s o depth = some p := by
  rw [← opts,← budget]
  exact complete ok params

theorem identity (t : System) : recover (leafSample t) t.config 2 =
    some (leafPlan t) :=
  withOptions (leaf_checked t) (defaults (path := RecordedMach.path t.arch) (Option.some_get _).symm) rfl rfl

theorem sum (t : System) : recover (Sum.sample t) t.config 3 =
    some (Sum.plan t) :=
  withOptions (Sum.aligned t) (defaults (path := Sum.path t.arch) (Option.some_get _).symm) rfl rfl

/-- Neither graph nor bytes occur as proof inputs. The result covers all
words under the explicit site observer and exact exits on the raw domain. -/
theorem from_recording (t : System) :
    ∃ p, recover (Sum.sample t) t.config 3 = some p ∧
      fetch (Sum.sample t) p = some p.bytes ∧
      ((Sum.src t.arch).onInputs Witness.InRange).Refines
        (atHost Witness.InRange t.config (Sum.sample t).source p.bytes) ∧
      ((Sum.src t.arch).onInputs Sum.Words).Refines
        ((Sum.attributed t.arch p.bytes).onInputs Sum.Words) := by
  obtain ⟨_,read,raw⟩ := Sum.via_capture t
  have same : (Sum.sample t).source = Sum.unit (Sum.sym t.arch) := by cases t <;> rfl
  rw [same]
  exact ⟨_,sum t,read,raw,(Sum.through_middle t.arch).trans (Sum.attributed_chain t.arch).sound⟩

end Flurry.Neo.Recorded.Recovery
