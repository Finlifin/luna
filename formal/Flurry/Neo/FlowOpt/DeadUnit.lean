import Flurry.Neo.FlowOpt.ScalarRun

/-! Elimination of the unreferenced leading unit emitted by native lowering.
The observed graphs can differ in schedule, clock and register file. The
checker compares every other graph field except the invalidation epoch.
Only arithmetic and a single return may follow the deleted instruction.
In particular, clocks and weak atomics could observe the extra step. -/
namespace Flurry.Neo.FlowOpt.DeadUnit
open Flow Machine ScalarRun

def Agree (id : Nat) (a b : Env) := ∀ v, v ≠ .out id → a v = b v

theorem read_same {id : Nat} {a b : Env} (h : Agree id a b)
    {vs : List Val} (unused : Val.out id ∉ vs) : a.read vs = b.read vs := by
  induction vs with
  | nil => rfl
  | cons v vs ih =>
    simp only [List.mem_cons,not_or] at unused
    have tail := ih unused.2
    unfold Env.read at *
    simp only [List.mapM_cons,h v (Ne.symm unused.1),tail]

def independent (id : Nat) (rows : Rows) :=
  rows.all fun pair => decide (Val.out id ∉ pair.2.inputs)

theorem same {id : Nat} {r : Return} {rows : Rows} (unused : independent id rows = true)
    (last : r.value ≠ .out id) {a b : Env} (h : Agree id a b) :
    eval r rows a = eval r rows b := by
  induction rows generalizing a b with
  | nil => simp only [eval,h _ last]
  | cons pair rows ih =>
    obtain ⟨i,n⟩ := pair
    simp only [independent,List.all_cons,Bool.and_eq_true,decide_eq_true_eq] at unused
    rw [eval,eval,read_same h unused.1]
    cases b.read n.inputs with
    | none => rfl
    | some vs =>
      cases result : evalPure n vs with
      | error => simp [result]
      | ok v =>
        simp only [result]
        apply ih unused.2
        intro x hx
        simp only [Env.bind,h x hx]

structure Plan where
  id : Nat
  rows : Rows
  ret : Return
  region : Region

def seed (dead : Bool) : Node := {op := .const_unit,ty := 8,flags := {dead}}

def Plan.root (p : Plan) (post : Bool) : Region :=
  let rest := schedule p.rows p.ret
  {p.region with nodes := if post then rest else p.id :: rest}

def Plan.check (p : Plan) (g : Graph) (post : Bool) : Bool :=
  g.valid && decide (g.root = 0 ∧ g.sret = none ∧ g.regions = [p.root post] ∧
    g.node? p.id = some (seed post) ∧ g.node? p.ret.id = some p.ret.node) &&
    p.rows.all (live g)

def Plan.accepts (p : Plan) (a b : Graph) : Bool :=
  independent p.id p.rows && decide (p.ret.value ≠ .out p.id) &&
  p.check a false && p.check b true &&
  decide (b = {a with epoch := b.epoch,regions := [p.root true],nodes := a.nodes.set p.id (seed true)})

def Plan.answer (p : Plan) (i : Input) : Outcome :=
  match Env.bindMany (fun _ => none) p.region.args (i.args ++ i.env) with
  | none => outcome i.mem (.trapped .badCall)
  | some e => outcome i.mem (eval p.ret p.rows e)

theorem complete {p : Plan} {g : Graph} {post : Bool}
    (ok : p.check g post = true) (unused : independent p.id p.rows = true)
    (last : p.ret.value ≠ .out p.id) (sv : Services) (i : Input) :
    (machineWith sv g).Complete (start g i) (p.answer i) := by
  simp only [Plan.check,Bool.and_eq_true,decide_eq_true_eq] at ok
  obtain ⟨⟨_,root,sret,regions,first,atEnd⟩,all⟩ := ok
  have region : g.region? g.root = some (p.root post) := by
    rw [Graph.region?,root,regions]
    rfl
  cases h : Env.bindMany (fun _ => none) p.region.args (i.args ++ i.env) with
  | none =>
    have fail : activate g (i.args ++ i.env) = none := by
      simp [activate,region,sret,Plan.root,h]
    rw [start,fail,Plan.answer,h]
    exact ⟨_,.nil _,rfl⟩
  | some e =>
    have init : start g i = running (p.root post).nodes e i.mem 0 (fun _ => []) (fun _ => 0) := by
      rw [root] at region
      simp [start,activate,region,sret,Plan.root,h,root,running]
    rw [init,Plan.answer,h]
    cases post with
    | true => exact run all atEnd e i.mem 0 _ _
    | false =>
      let s := running (p.id :: schedule p.rows p.ret) e i.mem 0 (fun _ => []) (fun _ => 0)
      let e' := e.bind (.out p.id) .unit
      let ports := fun j => if j = p.id then [Value.unit] else []
      let tokens := Tokens.advance (fun _ => 0) (seed false)
      let t := running (schedule p.rows p.ret) e' i.mem 1 ports tokens
      have step : (machineWith sv g).step s [] t := by
        change stepWith sv g s = _
        simp only [stepWith,s,running,Option.getD_none,advance,first]
        rfl
      have eq : eval p.ret p.rows e' = eval p.ret p.rows e :=
        same unused last (fun v hv => by simp [e',Env.bind,hv])
      obtain ⟨z,path,fin⟩ := run (sv := sv) all atEnd e' i.mem 1 ports tokens
      rw [eq] at path fin
      exact ⟨z,.next step path,fin⟩

theorem det (sv : Services) (g : Graph) : (machineWith sv g).Determinate where
  step l r := deterministic l r
  exit l r := Prod.mk.inj (Option.some.inj (l.symm.trans r))
  terminal fin edge := by
    have h := (halted_no_step fin).symm.trans edge
    contradiction

theorem preserves {p : Plan} {a b : Graph} (ok : p.accepts a b = true)
    (sv : Services) (P : Input → Prop) :
    ((machineWith sv a).onInputs P).Refines ((machineWith sv b).onInputs P) := by
  simp only [Plan.accepts,Bool.and_eq_true,decide_eq_true_eq] at ok
  obtain ⟨⟨⟨⟨unused,last⟩,left⟩,right⟩,_⟩ := ok
  have valid {g : Graph} {post : Bool} (h : p.check g post = true) : g.valid = true :=
    (Bool.and_eq_true_iff.mp (Bool.and_eq_true_iff.mp h).1).1
  apply ((det sv b).restrict P).refine_of_complete
  · rintro i ⟨_,hi,_⟩
    exact ⟨_,hi,valid right,rfl⟩
  · rintro i t ⟨hi,_,eq⟩
    subst t
    obtain ⟨u,path,fin⟩ := complete left unused last sv i
    obtain ⟨v,path',fin'⟩ := complete right unused last sv i
    exact ⟨p.answer i, (restricted_return P _ _).mpr
      ⟨hi,u,⟨_,⟨valid left,rfl⟩,path⟩,fin⟩,
      v,(restricted_path P).mpr path',fin'⟩

/-- Derive all witnesses from the input graph. The output never gets to
choose which operands were used or which instruction was dead. -/
def infer (a : Graph) : Option Plan := do
  let region ← a.region? a.root
  let id :: rest := region.nodes | none
  let exitId ← rest.getLast?
  let finalNode ← a.node? exitId
  let [value] := finalNode.inputs | none
  let rows ← rest.dropLast.mapM fun i => do return (i, ← a.node? i)
  return {region,id,rows,ret := ⟨exitId,finalNode.ty,value⟩}

def validate (a b : Graph) := (infer a).any fun p => p.accepts a b

theorem sound {a b : Graph} (ok : validate a b = true) (sv : Services) (P : Input → Prop) :
    ((machineWith sv a).onInputs P).Refines ((machineWith sv b).onInputs P) := by
  cases h : infer a with
  | none => simp [validate,h] at ok
  | some p => exact preserves (p := p) (by simpa [validate,h] using ok) sv P

end Flurry.Neo.FlowOpt.DeadUnit
