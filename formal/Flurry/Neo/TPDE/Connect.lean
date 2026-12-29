import Flurry.Neo.TPDE.Validate
import Flurry.Neo.Flow.Execute

namespace Flurry.Neo.TPDE

/- Structural witness linking the projection to the full Flow small-step
   machine. The witness contains only graph and def-use facts. In particular
   it does not mention execution, target code, concrete inputs or outputs. -/

structure Located (g : Flow.Graph) (i : Nat) (n : Flow.Node) : Prop where
  node : g.node? i = some n
  region : n.region = g.root
  live : n.flags.dead = false
  edges : n.linear g = true

inductive Rows (g : Flow.Graph) (ret : Flow.Val) :
    List Nat → List Definition → List Flow.Val → Prop where
  | done {i n known} (loc : Located g i n) (op : n.op = .early_exit)
      (p : n.packet = some { inputs := [ret] } ∨
           n.packet = some { inputs := [ret], aux := [0] })
      (used : ret ∈ known) :
      Rows g ret [i] [] known
  | literal {i n todo defs known} (loc : Located g i n) (op : n.op = .const_int)
      (inputs : n.inputs = []) (ty : Flow.widthOf n.ty = 64) (fits : n.data < 2^64)
      (next : Rows g ret todo defs (.out i :: known)) :
      Rows g ret (i :: todo) (.literal i n.data :: defs) known
  | binary {i n todo defs known} {a : Alu} {x y more} (loc : Located g i n) (op : n.op = .int_binary)
      (inputs : n.inputs = [x,y]) (ty : scalarType n.ty = true)
      (mode : n.aux = a.op.code :: 1 :: more) (hx : x ∈ known) (hy : y ∈ known)
      (next : Rows g ret todo defs (.out i :: known)) :
      Rows g ret (i :: todo) (.binary i a x y :: defs) known

structure Corresponds (g : Flow.Graph) (b : Body) : Prop where
  valid : g.valid = true
  ordinary : g.sret = none
  root : ∃ r, g.region? g.root = some r ∧ r.args = b.args ∧ Rows g b.result r.nodes b.defs b.args

def expand (e : Values Nat) : Flow.Env :=
  fun v => (e v).map (Value.bits 64)

theorem expand_put (e : Values Nat) (v : Flow.Val) (x : Nat) :
    expand (put e v (some x)) = (expand e).bind v (.bits 64 x) := by
  funext y
  by_cases h : y = v <;> simp [expand, put, Flow.Env.bind, h]

def Defined (e : Values Nat) (vs : List Flow.Val) : Prop :=
  ∀ v ∈ vs, ∃ x, e v = some x

theorem Defined.insert {e : Values Nat} {vs : List Flow.Val} (h : Defined e vs)
    (v : Flow.Val) (x : Nat) : Defined (put e v (some x)) (v :: vs) := by
  intro w hw
  by_cases he : w = v
  · exact ⟨x, by simp [he]⟩
  · rw [put_other _ _ _ _ he]
    exact h w ((List.mem_cons.mp hw).resolve_left he)

structure History where
  tick : Nat := 0
  tokens : Flow.Tokens := fun _ => 0
  ports : Nat → List Value := fun _ => []

def History.advance (h : History) (n : Flow.Node) : History :=
  { h with tokens := h.tokens.advance n }

def History.publish (h : History) (n : Flow.Node) (i v : Nat) : History :=
  { h.advance n with tick := h.tick + 1,
                     ports := fun j => if j = i then [.bits 64 v] else h.ports j }

def running (g : Flow.Graph) (todo : List Nat) (m : Memory) (e : Values Nat) (h : History) :
    Flow.State :=
  { active := { cursor := { rid := g.root, pending := todo, env := expand e, ports := h.ports }
                tokens := h.tokens }
    mem := m, tick := h.tick }

theorem advance_row {g : Flow.Graph} {i : Nat} {n : Flow.Node}
    (loc : Located g i n) (todo : List Nat) (m : Memory) (e : Values Nat) (h : History)
    (vs : List Value) (read : (expand e).read n.inputs = some vs) :
    Flow.advance {} g (running g (i :: todo) m e h) =
      (running g todo m e (h.advance n)).dispatch {} g i n vs := by
  simp [Flow.advance, running, loc.node, loc.region, loc.live, loc.edges, read, History.advance]

theorem publish_step {g : Flow.Graph} {i : Nat} {n : Flow.Node}
    (loc : Located g i n) (todo : List Nat) (m : Memory) (e : Values Nat) (h : History)
    (vs : List Value) (read : (expand e).read n.inputs = some vs) (v : Nat)
    (dispatch : ∀ s : Flow.State,
      s.dispatch {} g i n vs = .ok ([], s.publish i [.bits 64 v])) :
    (Flow.machine g).step (running g (i :: todo) m e h) []
      (running g todo m (put e (.out i) (some v)) (h.publish n i v)) := by
  change Flow.stepWith {} g _ = some ([], _)
  have hs : (running g (i :: todo) m e h).halted.isSome = false := rfl
  have hg : (running g (i :: todo) m e h).current.getD g = g := rfl
  simp only [Flow.stepWith, hs, Bool.false_eq_true, if_false, hg,
    advance_row loc todo m e h vs read, dispatch]
  simp only [running, Flow.State.publish, Flow.Cursor.publish, History.publish, expand_put]
  <;> rfl

def Finished (g : Flow.Graph) (s : Flow.State) (m : Memory) (v : Nat) : Prop :=
  ∃ t, (Flow.machine g).Path s [] t ∧ Flow.finish t = some (.returned (.bits 64 v), m)

theorem Finished.back {g : Flow.Graph} {s t : Flow.State} {m : Memory} {v : Nat}
    (step : (Flow.machine g).step s [] t) (h : Finished g t m v) : Finished g s m v := by
  obtain ⟨endState, path, done⟩ := h
  exact ⟨endState, Machine.Path.next step path, done⟩

theorem return_step {g : Flow.Graph} {i : Nat} {n : Flow.Node}
    (loc : Located g i n) (op : n.op = .early_exit) (ret : Flow.Val)
    (packet : n.packet = some { inputs := [ret] } ∨
              n.packet = some { inputs := [ret], aux := [0] })
    (m : Memory) (e : Values Nat) (h : History) (v : Nat) (hv : e ret = some v) :
    Finished g (running g [i] m e h) m v := by
  let t := { running g [] m e (h.advance n) with
             halted := some (.returned (.bits 64 v)), tick := h.tick + 1 }
  have read : (expand e).read n.inputs = some [.bits 64 v] := by
    rcases packet with hp | hp <;> simp [Flow.Env.read, Flow.Node.inputs, hp, expand, hv]
  have st : (Flow.machine g).step (running g [i] m e h) [] t := by
    change Flow.stepWith {} g _ = some ([], t)
    have hs : (running g [i] m e h).halted.isSome = false := rfl
    have hg : (running g [i] m e h).current.getD g = g := rfl
    simp only [Flow.stepWith, hs, Bool.false_eq_true, if_false, hg,
      advance_row loc [] m e h _ read]
    rcases packet with hp | hp <;> simp only [Flow.State.dispatch, op, hp] <;> rfl
  exact ⟨t, Machine.Path.single st, rfl⟩

theorem Rows.execute {g : Flow.Graph} {ret : Flow.Val} {ids : List Nat}
    {defs : List Definition} {known : List Flow.Val} (rows : Rows g ret ids defs known)
    (args : Nat → Nat) (m : Memory) (e : Values Nat) (h : History)
    (ok : Defined e known) (v : Nat)
    (result : defs.foldl (Definition.eval (concrete args)) e ret = some v) :
    Finished g (running g ids m e h) m v := by
  induction rows generalizing e h with
  | done loc op packet _ => exact return_step loc op ret packet m e h v result
  | @literal i n todo defs known loc op inputs ty fits _ ih =>
    have read : (expand e).read n.inputs = some [] := by simp [inputs, Flow.Env.read]
    have dispatch : ∀ s : Flow.State,
        s.dispatch {} g i n [] = .ok ([], s.publish i [.bits 64 n.data]) := by
      intro s
      simp only [Flow.State.dispatch, op, Flow.evalPure, ty] <;> rfl
    apply Finished.back (publish_step loc todo m e h [] read n.data dispatch)
    apply ih _ _ (ok.insert _ _)
    simpa only [List.foldl_cons, Definition.eval, concrete, word, Nat.mod_eq_of_lt fits] using result
  | @binary i n todo defs known a x y more loc op inputs ty mode hx hy _ ih =>
    obtain ⟨vx, ex⟩ := ok x hx
    obtain ⟨vy, ey⟩ := ok y hy
    let vs := [Value.bits 64 vx, .bits 64 vy]
    have read : (expand e).read n.inputs = some vs := by
      simp [inputs, Flow.Env.read, expand, ex, ey, vs]
    have dispatch : ∀ s : Flow.State,
        s.dispatch {} g i n vs = .ok ([], s.publish i [.bits 64 (a.run vx vy)]) := by
      intro s
      simp only [Flow.State.dispatch, op, Flow.evalPure, mode, vs,
        binary_packet a n.ty ty more vx vy] <;> rfl
    apply Finished.back (publish_step loc todo m e h vs read (a.run vx vy) dispatch)
    apply ih _ _ (ok.insert _ _)
    simpa only [List.foldl_cons, Definition.eval, concrete, ex, ey, combine] using result

def actuals (args : Nat → Nat) (ps : List (Flow.Val × Nat)) : List Value :=
  ps.map (fun p => .bits 64 (word (args p.2)))

theorem bind_many (args : Nat → Nat) (ps : List (Flow.Val × Nat)) (e : Values Nat) :
    Flow.Env.bindMany (expand e) (ps.map Prod.fst) (actuals args ps) =
      some (expand (ps.foldl (bindArg (concrete args)) e)) := by
  induction ps generalizing e with
  | nil => rfl
  | cons p rest ih =>
    simp only [actuals, List.map_cons, Flow.Env.bindMany, List.foldl_cons]
    rw [← expand_put]
    exact ih _

theorem bind_defined (args : Nat → Nat) (ps : List (Flow.Val × Nat)) (e : Values Nat)
    (known : List Flow.Val) (ok : Defined e known) :
    Defined (ps.foldl (bindArg (concrete args)) e) (ps.map Prod.fst ++ known) := by
  induction ps generalizing e known with
  | nil => exact ok
  | cons p rest ih =>
    let e' := bindArg (concrete args) e p
    have h : Defined e' (p.1 :: known) := ok.insert p.1 (word (args p.2))
    intro v hv
    apply ih e' _ h v
    simp only [List.map_cons, List.cons_append, List.mem_cons, List.mem_append] at hv ⊢
    exact hv.elim (fun eq => Or.inr (Or.inl eq)) (Or.imp_right Or.inr)

theorem zip_names (vs : List Flow.Val) (k : Nat) : (vs.zipIdx k).map Prod.fst = vs := by
  induction vs generalizing k with
  | nil => rfl
  | cons v vs ih => simp only [List.zipIdx_cons, List.map_cons, ih]

def arguments (b : Body) (args : Nat → Nat) (m : Memory) : Input :=
  { args := actuals args b.args.zipIdx, mem := m }

theorem Corresponds.returns {g : Flow.Graph} {b : Body} (corr : Corresponds g b)
    (args : Nat → Nat) (m : Memory) (v : Nat) (h : b.eval (concrete args) = some v) :
    (Flow.machine g).Returns (arguments b args m)
      { exit := .returned (.bits 64 v), mem := m } := by
  obtain ⟨r, root, names, rows⟩ := corr.root
  let empty : Values Nat := fun _ => none
  let e := b.args.zipIdx.foldl (bindArg (concrete args)) empty
  have defined : Defined e b.args := by
    have hd := bind_defined args b.args.zipIdx empty [] (by intro x hx; contradiction)
    rw [zip_names, List.append_nil] at hd
    exact hd
  have bind : Flow.Env.bindMany (fun _ => none) b.args (actuals args b.args.zipIdx) =
      some (expand e) := by
    have he := bind_many args b.args.zipIdx empty
    rw [zip_names] at he
    exact he
  have start : Flow.start g (arguments b args m) = running g r.nodes m e {} := by
    simp [Flow.start, Flow.activate, arguments, root, corr.ordinary, names, bind, running]
  rw [names] at rows
  obtain ⟨t, path, done⟩ := rows.execute args m e {} defined v h
  exact ⟨t, ⟨_, ⟨corr.valid, start⟩, path⟩, done⟩

/-- No source evaluation hypothesis. The graph witness checks the static
    shape and definition sites. Every input word and initial host heap is
    quantified after allocation, emission and symbolic validation. -/
theorem checked_flow {cfg : Config} {g : Flow.Graph} {p : Product} {b : Body}
    (accepted : checked cfg g = some p) (proj : project g = some b)
    (corr : Corresponds g b) (args : Nat → Nat) (m : Memory) :
    ∃ v, target cfg b.args.length p (concrete args) = some v ∧
      (Flow.machine g).Returns (arguments b args m)
        { exit := .returned (.bits 64 v), mem := m } := by
  obtain ⟨_, b', hb, _, sound⟩ := checked_correct cfg g p accepted
  have eq : b' = b := Option.some.inj (hb.symm.trans proj)
  subst b'
  obtain ⟨v, hv, ht⟩ := sound args
  exact ⟨v, ht, corr.returns args m v hv⟩


/-- Reconstruct the graph witness directly from the scheduled rows. The
    proofs live in Prop. Computation retains the success/failure tag. -/
def inspectRow (g : Flow.Graph) (i : Nat) : Option { n // Located g i n } :=
  match hn : g.node? i with
  | none => none
  | some n =>
    if ok : n.region = g.root ∧ n.flags.dead = false ∧ n.linear g = true then
      some ⟨n, hn, ok.1, ok.2.1, ok.2.2⟩
    else none

def inspectRows (g : Flow.Graph) (ret : Flow.Val) :
    (defs : List Definition) → (ids : List Nat) → (known : List Flow.Val) →
    Option (PLift (Rows g ret ids defs known))
  | [], [i], known => do
    let ⟨n, loc⟩ ← inspectRow g i
    if ok : n.op = .early_exit ∧ (n.packet = some { inputs := [ret] } ∨
        n.packet = some { inputs := [ret], aux := [0] }) ∧ ret ∈ known then
      return ⟨.done loc ok.1 ok.2.1 ok.2.2⟩
    else none
  | .literal j v :: ds, i :: is, known => do
    let ⟨n, loc⟩ ← inspectRow g i
    if ok : n.op = .const_int ∧ n.inputs = [] ∧ Flow.widthOf n.ty = 64 ∧ n.data < 2^64 then
      if eq : j = i ∧ v = n.data then
        let tail ← inspectRows g ret ds is (.out i :: known)
        return ⟨by rw [eq.1, eq.2]; exact .literal loc ok.1 ok.2.1 ok.2.2.1 ok.2.2.2 tail.down⟩
      else none
    else none
  | .binary j a x y :: ds, i :: is, known => do
    let ⟨n, loc⟩ ← inspectRow g i
    if ok : n.op = .int_binary ∧ n.inputs = [x,y] ∧ scalarType n.ty = true then
      if mode : n.aux = a.op.code :: 1 :: n.aux.drop 2 then
        if defUse : j = i ∧ x ∈ known ∧ y ∈ known then
          let tail ← inspectRows g ret ds is (.out i :: known)
          return ⟨by
            rw [defUse.1]
            exact .binary loc ok.1 ok.2.1 ok.2.2 mode defUse.2.1 defUse.2.2 tail.down⟩
        else none
      else none
    else none
  | _, _, _ => none

def inspect (g : Flow.Graph) (b : Body) : Option (PLift (Corresponds g b)) :=
  match hr : g.region? g.root with
  | none => none
  | some r => do
    if ok : g.valid = true ∧ g.sret = none ∧ r.args = b.args then
      let rows ← inspectRows g b.result b.defs r.nodes b.args
      return ⟨⟨ok.1, ok.2.1, r, hr, ok.2.2, rows.down⟩⟩
    else none

def certify (cfg : Config) (g : Flow.Graph) : Option (Body × Product) := do
  let b ← project g
  let _ ← inspect g b
  let p ← checked cfg g
  return (b,p)

theorem certified_flow {cfg : Config} {g : Flow.Graph} {p : Product} {b : Body}
    (accepted : certify cfg g = some (b,p)) (args : Nat → Nat) (m : Memory) :
    compile cfg g = some p ∧ p.legal cfg b.args.length = true ∧
    ∃ v, target cfg b.args.length p (concrete args) = some v ∧
      (Flow.machine g).Returns (arguments b args m)
        { exit := .returned (.bits 64 v), mem := m } := by
  cases hp : project g with
  | none => simp [certify, hp] at accepted
  | some body =>
    cases hi : inspect g body with
    | none => simp [certify, hp, hi] at accepted
    | some proof =>
      cases hc : checked cfg g with
      | none => simp [certify, hp, hi, hc] at accepted
      | some prod =>
        have eq : (body, prod) = (b,p) := by simpa [certify, hp, hi, hc] using accepted
        cases eq
        obtain ⟨comp, b', hp', legal, _⟩ := checked_correct cfg g _ hc
        have same := Option.some.inj (hp'.symm.trans hp)
        subst b'
        exact ⟨comp, legal, checked_flow hc hp proof.down args m⟩

end Flurry.Neo.TPDE
