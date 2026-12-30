import Flurry.Neo.TPDE.Connect

/-!
Executing the source of the TPDE projection. Unit definitions are real Flow
steps in the source. They bind a non-word value and advance the instruction
clock, so the source environment cannot equal the expanded word file.
Only values known in the projected prefix must agree.
-/
namespace Flurry.Neo.Pipeline.Projection
open TPDE

abbrev RetAux (xs : List Nat) :=
  xs = [] ∨ xs = [0] ∨ xs = [0,0,0,Flow.EarlyExitKind.ret_val.code]

inductive Original (g : Flow.Graph) (ret : Flow.Val) :
    List Nat → List Definition → List Flow.Val → Prop where
  | done {i n known} (loc : Located g i n) (op : n.op = .early_exit)
      (input : n.inputs = [ret]) (mode : RetAux n.aux) (used : ret ∈ known) :
      Original g ret [i] [] known
  | erase {i n todo defs known} (loc : Located g i n) (op : n.op = .const_unit)
      (inputs : n.inputs = []) (unused : .out i ∉ known)
      (next : Original g ret todo defs known) :
      Original g ret (i :: todo) defs known
  | literal {i n todo defs known} (loc : Located g i n) (op : n.op = .const_int)
      (inputs : n.inputs = []) (ty : Flow.widthOf n.ty = 64) (fits : n.data < 2^64)
      (next : Original g ret todo defs (.out i :: known)) :
      Original g ret (i :: todo) (.literal i n.data :: defs) known
  | binary {i n todo defs known} {a : Alu} {x y more} (loc : Located g i n)
      (op : n.op = .int_binary) (inputs : n.inputs = [x,y]) (ty : scalarType n.ty = true)
      (mode : n.aux = a.op.code :: 1 :: more) (hx : x ∈ known) (hy : y ∈ known)
      (next : Original g ret todo defs (.out i :: known)) :
      Original g ret (i :: todo) (.binary i a x y :: defs) known

def Agree (e : Values Nat) (env : Flow.Env) (known : List Flow.Val) :=
  ∀ v ∈ known, ∃ w, e v = some w ∧ env v = some (.bits 64 w)

theorem Agree.unit {e env known i} (ok : Agree e env known) (h : Flow.Val.out i ∉ known) :
    Agree e (env.bind (.out i) .unit) known := by
  intro v hv
  have ne : v ≠ .out i := by rintro rfl; contradiction
  rw [Flow.Env.bind_other _ _ _ _ ne]
  exact ok v hv

theorem Agree.word {e env known} (ok : Agree e env known) (i w : Nat) :
    Agree (put e (.out i) (some w)) (env.bind (.out i) (.bits 64 w)) (.out i :: known) := by
  intro v hv
  by_cases ne : v = .out i
  · exact ⟨w, by simp [ne], by simp [ne]⟩
  rw [Flow.Env.bind_other _ _ _ _ ne, put_other _ _ _ _ ne]
  exact ok v ((List.mem_cons.mp hv).resolve_left ne)

def atRows (g : Flow.Graph) (todo : List Nat) (m : Memory) (env : Flow.Env) (h : History) :
    Flow.State :=
  { active := { cursor := { rid := g.root, pending := todo, env, ports := h.ports }
                tokens := h.tokens }
    mem := m, tick := h.tick }

variable {g : Flow.Graph} {i : Nat} {n : Flow.Node}

theorem advance (loc : Located g i n) (todo : List Nat) (m : Memory) (env : Flow.Env)
    (h : History) (vs : List Value) (read : env.read n.inputs = some vs) :
    Flow.advance {} g (atRows g (i :: todo) m env h) =
      (atRows g todo m env (h.advance n)).dispatch {} g i n vs := by
  simp [Flow.advance, atRows, loc.node, loc.region, loc.live, loc.edges, read, History.advance]

def update (h : History) (n : Flow.Node) (i : Nat) (v : Value) : History :=
  { h.advance n with tick := h.tick + 1, ports := fun j => if j = i then [v] else h.ports j }

theorem store (loc : Located g i n) (todo : List Nat) (m : Memory) (env : Flow.Env)
    (h : History) (vs : List Value) (read : env.read n.inputs = some vs) (v : Value)
    (dispatch : ∀ s : Flow.State,
      s.dispatch {} g i n vs = .ok ([], s.publish i [v])) :
    (Flow.machine g).step (atRows g (i :: todo) m env h) []
      (atRows g todo m (env.bind (.out i) v) (update h n i v)) := by
  change Flow.stepWith {} g _ = some ([], _)
  have hs : (atRows g (i :: todo) m env h).halted.isSome = false := rfl
  have hg : (atRows g (i :: todo) m env h).current.getD g = g := rfl
  simp only [Flow.stepWith, hs, Bool.false_eq_true, ite_false, hg,
    advance loc todo m env h vs read, dispatch]
  rfl

theorem retStep (loc : Located g i n) (op : n.op = .early_exit) (ret : Flow.Val)
    (input : n.inputs = [ret]) (mode : RetAux n.aux)
    (m : Memory) (env : Flow.Env) (h : History) (v : Nat) (hv : env ret = some (.bits 64 v)) :
    Finished g (atRows g [i] m env h) m v := by
  let t := { atRows g [] m env (h.advance n) with
             halted := some (.returned (.bits 64 v)), tick := h.tick + 1 }
  have read : env.read n.inputs = some [.bits 64 v] := by
    simp [Flow.Env.read, input, hv]
  have st : (Flow.machine g).step (atRows g [i] m env h) [] t := by
    change Flow.stepWith {} g _ = some ([], t)
    have hs : (atRows g [i] m env h).halted.isSome = false := rfl
    have hg : (atRows g [i] m env h).current.getD g = g := rfl
    simp only [Flow.stepWith, hs, Bool.false_eq_true, ite_false, hg,
      advance loc [] m env h _ read]
    cases hp : n.packet with
    | none => simp [Flow.Node.inputs, hp] at input
    | some packet =>
      obtain ⟨ins, si, outs, so, aux⟩ := packet
      simp only [Flow.Node.aux, hp, Option.getD_some] at mode
      rcases mode with rfl | rfl | rfl <;> simp only [Flow.State.dispatch, op, hp] <;> rfl
  exact ⟨t, Machine.Path.single st, rfl⟩

theorem Original.execute {ret : Flow.Val} {ids : List Nat}
    {defs : List Definition} {known : List Flow.Val} (rows : Original g ret ids defs known)
    (args : Nat → Nat) (m : Memory) (e : Values Nat) (env : Flow.Env) (h : History)
    (ok : Agree e env known) (v : Nat)
    (result : defs.foldl (Definition.eval (concrete args)) e ret = some v) :
    Finished g (atRows g ids m env h) m v := by
  induction rows generalizing e env h with
  | done loc op inputs mode used =>
    obtain ⟨w, wordEq, read⟩ := ok ret used
    have eq : w = v := Option.some.inj (wordEq.symm.trans result)
    subst w
    exact retStep loc op ret inputs mode m env h v read
  | @erase i n todo defs known loc op inputs unused _ ih =>
    have read : env.read n.inputs = some [] := by simp [inputs, Flow.Env.read]
    have dispatch : ∀ s : Flow.State,
        s.dispatch {} g i n [] = .ok ([], s.publish i [.unit]) := by
      intro s
      simp only [Flow.State.dispatch, op, Flow.evalPure] <;> rfl
    exact Finished.back (store loc todo m env h [] read .unit dispatch)
      (ih _ _ _ (ok.unit unused) result)
  | @literal i n todo defs known loc op inputs ty fits _ ih =>
    have read : env.read n.inputs = some [] := by simp [inputs, Flow.Env.read]
    have dispatch : ∀ s : Flow.State,
        s.dispatch {} g i n [] = .ok ([], s.publish i [.bits 64 n.data]) := by
      intro s
      simp only [Flow.State.dispatch, op, Flow.evalPure, ty] <;> rfl
    apply Finished.back (store loc todo m env h [] read (.bits 64 n.data) dispatch)
    apply ih _ _ _ (ok.word _ _)
    simpa only [List.foldl_cons, Definition.eval, concrete, word, Nat.mod_eq_of_lt fits] using result
  | @binary i n todo defs known a x y more loc op inputs ty mode hx hy _ ih =>
    obtain ⟨vx, ex, rx⟩ := ok x hx
    obtain ⟨vy, ey, ry⟩ := ok y hy
    let vs := [Value.bits 64 vx, .bits 64 vy]
    have read : env.read n.inputs = some vs := by
      simp [inputs, Flow.Env.read, rx, ry, vs]
    have dispatch : ∀ s : Flow.State,
        s.dispatch {} g i n vs = .ok ([], s.publish i [.bits 64 (a.run vx vy)]) := by
      intro s
      simp only [Flow.State.dispatch, op, Flow.evalPure, mode, vs,
        binary_packet a n.ty ty more vx vy] <;> rfl
    apply Finished.back (store loc todo m env h vs read (.bits 64 (a.run vx vy)) dispatch)
    apply ih _ _ _ (ok.word _ _)
    simpa only [List.foldl_cons, Definition.eval, concrete, ex, ey, combine] using result

structure Source (g : Flow.Graph) (b : Body) : Prop where
  valid : g.valid = true
  ordinary : g.sret = none
  root : ∃ r, g.region? g.root = some r ∧ r.args = b.args ∧ Original g b.result r.nodes b.defs b.args

theorem Source.returns {b : Body} (src : Source g b)
    (args : Nat → Nat) (m : Memory) (v : Nat) (h : b.eval (concrete args) = some v) :
    (Flow.machine g).Returns (arguments b args m)
      { exit := .returned (.bits 64 v), mem := m } := by
  obtain ⟨r, root, names, rows⟩ := src.root
  let empty : Values Nat := fun _ => none
  let e := b.args.zipIdx.foldl (bindArg (concrete args)) empty
  have defined : Agree e (expand e) b.args := by
    have hd := bind_defined args b.args.zipIdx empty [] (by intro x hx; contradiction)
    rw [zip_names, List.append_nil] at hd
    intro v hv
    obtain ⟨w, hw⟩ := hd v hv
    exact ⟨w, hw, by simp [expand, show e v = some w from hw]⟩
  have bind : Flow.Env.bindMany (fun _ => none) b.args (actuals args b.args.zipIdx) =
      some (expand e) := by
    have he := bind_many args b.args.zipIdx empty
    rw [zip_names] at he
    exact he
  have start : Flow.start g (arguments b args m) = atRows g r.nodes m (expand e) {} := by
    simp [Flow.start, Flow.activate, arguments, root, src.ordinary, names, bind, atRows]
  obtain ⟨t, path, done⟩ := rows.execute args m e _ {} defined v h
  exact ⟨t, ⟨_, ⟨src.valid, start⟩, path⟩, done⟩

end Flurry.Neo.Pipeline.Projection
