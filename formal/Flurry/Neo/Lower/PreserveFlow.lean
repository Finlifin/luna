import Flurry.Neo.Lower.PreserveSource
import Flurry.Neo.Flow.Execute

namespace Flurry.Neo.Lower.Tree
open Flow

def Expr.port : Expr → Val
  | .arg _ b => .arg b.toNat
  | .lit _ j _ | .bin _ j .. => .out j

def Expr.schedule : Expr → List Nat
  | .arg .. => []
  | .lit _ j _ => [j]
  | .bin _ j _ l r => l.schedule ++ r.schedule ++ [j]

def Expr.node (s : Bool) (i : Nat) (op : Arith) (l r : Expr) : Node :=
  binaryNode 0 (some i) op.flow .checked_trap (Width.w64.ty s) l.port r.port

def constant (s : Bool) (i word : Nat) : Node :=
  {op := .const_int, origin := some i, ty := Width.w64.ty s, data := word}

/-- A live left operand may not be overwritten while executing the right
subtree. This check also distinguishes arguments from node definitions. -/
def writes (g : Graph) (s : Bool) : Expr → Bool
  | .arg .. => true
  | .lit i j word => decide (word < 2^64 ∧ g.node? j = some (constant s i word))
  | .bin i j op l r =>
    writes g s l && writes g s r && decide (l.port ∉ r.schedule.map Val.out) &&
      decide (g.node? j = some (Expr.node s i op l r))

namespace Dst

structure Registers where
  env : Env
  ports : Nat → List Value := fun _ => []
  tokens : Tokens := fun _ => 0
  tick : Nat := 0

def point (m : Memory) (p : Registers) (ids : List Nat) : Flow.State :=
  {active := {cursor := {rid := 0, pending := ids, env := p.env, ports := p.ports},
              tokens := p.tokens}, mem := m, tick := p.tick}

def store (p : Registers) (j : Nat) (n : Node) (v : Value) : Registers :=
  { env := p.env.bind (.out j) v
    ports := fun i => if i = j then [v] else p.ports i
    tokens := p.tokens.advance n, tick := p.tick+1 }

def Still (p q : Registers) (ids : List Nat) :=
  ∀ v, v ∉ ids.map Val.out → q.env v = p.env v

def Holds (p : Registers) (x y : Nat) :=
  p.env (.arg 0) = some (.bits 64 x) ∧ p.env (.arg 1) = some (.bits 64 y)

theorem Still.args {p q : Registers} {ids : List Nat} {x y : Nat} (h : Still p q ids)
    (init : Holds p x y) : Holds q x y :=
  ⟨(h _ (by simp)).trans init.1, (h _ (by simp)).trans init.2⟩

theorem Still.join {p q r : Registers} {a b : List Nat}
    (l : Still p q a) (h : Still q r b) (j : Nat) (n : Node) (v : Value) :
    Still p (store r j n v) (a ++ b ++ [j]) := by
  intro k keep
  rw [List.map_append,List.map_append,List.mem_append,List.mem_append] at keep
  have ne : k ≠ .out j := by intro eq; subst k; exact keep (.inr (by simp))
  change r.env.bind _ _ k = _
  rw [Env.bind_other _ _ _ _ ne, h k (fun hb => keep (.inl (.inr hb))),
    l k (fun ha => keep (.inl (.inl ha)))]

def Run (g : Graph) (m : Memory) (p : Registers) (ids : List Nat) (out : Val)
    (rest : List Nat) (value : Option Nat) : Prop :=
  match value with
  | none => (machine g).Complete (point m p (ids ++ rest)) ⟨.trapped .overflow,m,[]⟩
  | some a => ∃ q, (machine g).Path (point m p (ids ++ rest)) [] (point m q rest) ∧
      q.env out = some (.bits 64 a) ∧ Still p q ids

variable {p : Registers} {m : Memory} {g : Graph} {s : Bool} {x y : Nat}
  {i j : Nat} {op : Arith} {l r : Expr}

private def fire (m : Memory) (p : Registers) (j : Nat) (n : Node) (rest : List Nat)
    (value : Except Fault Value) : Transition := do
  let v ← value
  let q := store p j n v
  return ([],point m {q with tick := p.tick} rest)

theorem pair (node : g.node? j = some (Expr.node s i op l r))
    (a b : Nat) (left : p.env l.port = some (.bits 64 a))
    (right : p.env r.port = some (.bits 64 b)) (rest : List Nat) :
    advance {} g (point m p (j :: rest)) =
      fire m p j (Expr.node s i op l r) rest
        (checkedValue 64 (IIR.Scalar.binary op.code 64 s a b)) := by
  have packet : evalPure (Expr.node s i op l r) [.bits 64 a,.bits 64 b] =
      checkedValue 64 (IIR.Scalar.binary op.code 64 s a b) :=
    packet_simulation .w64 op s a b 0 (some i) l.port r.port
  rw [← packet]
  have args : p.env.read (Expr.node s i op l r).inputs =
      some [.bits 64 a,.bits 64 b] := by
    change [l.port,r.port].mapM p.env = _
    simp only [List.mapM_cons,left,right]
    rfl
  simp only [advance,point,node,args]
  rfl


private theorem before {t u : Flow.State} {e : Exit} {m : Memory}
    (path : (machine g).Path t [] u)
    (done : (machine g).Complete u ⟨e,m,[]⟩) : (machine g).Complete t ⟨e,m,[]⟩ := by
  obtain ⟨v,more,f⟩ := done
  exact ⟨v,path.join more,f⟩

/-- The scheduled postorder prefix realizes the code tree, with any
remaining suffix and any unmentioned caller bindings. -/
theorem strict (e : Expr) (ok : writes g s e = true) (h : Holds p x y) (rest : List Nat) :
    Run g m p e.schedule e.port rest (e.eval s x y) := by
  induction e generalizing p rest with
  | arg i b =>
    refine ⟨p,.nil _,?_,fun _ _ => rfl⟩
    cases b
    · exact h.1
    · exact h.2
  | lit i j word =>
    obtain ⟨bound,node⟩ := of_decide_eq_true ok
    let n := constant s i word
    let q := store p j n (.bits 64 word)
    refine ⟨q,.single ?_,?_,?_⟩
    · change stepWith {} g (point m p (j :: rest)) = _
      simp only [stepWith,point,Option.getD_none,advance,node]
      cases s <;> rfl
    · rw [Nat.mod_eq_of_lt bound]
      exact Env.bind_same ..
    · intro k keep
      exact Env.bind_other _ _ _ _ (fun eq => keep (by rw [eq]; simp [Expr.schedule]))
  | bin i j op l r left right =>
    simp only [writes,Bool.and_eq_true,decide_eq_true_eq] at ok
    obtain ⟨⟨⟨validL,validR⟩,fresh⟩,node⟩ := ok
    have lrun := left validL h (r.schedule ++ (j :: rest))
    simp only [Expr.schedule, Expr.eval, Expr.port, Run, List.append_assoc,List.cons_append,
      List.nil_append] at lrun ⊢
    cases hl : l.eval s x y with
    | none => rw [hl] at lrun; exact lrun
    | some a =>
      rw [hl] at lrun
      obtain ⟨q,lp,lv,ls⟩ := lrun
      have rrun := right validR (ls.args h) (j :: rest)
      cases hr : r.eval s x y with
      | none =>
        rw [hr] at rrun
        exact before lp rrun
      | some b =>
        rw [hr] at rrun
        obtain ⟨z,rp,rv,rs⟩ := rrun
        have applied := pair (m := m) node a b ((rs _ fresh).trans lv) rv rest
        have path := lp.join rp
        let n := Expr.node s i op l r
        simp only [Option.bind_eq_bind, Option.bind_some]
        cases hv : IIR.Scalar.binary op.code 64 s a b with
        | none =>
          apply before path
          refine ⟨{point m z (j :: rest) with halted := some (.trapped .overflow)}, .single ?_, rfl⟩
          change stepWith {} g (point m z (j :: rest)) = _
          simp only [stepWith, show (point m z (j :: rest)).current = none from rfl,
            Option.getD_none,applied,hv]
          rfl
        | some v =>
          refine ⟨store z j n (.bits 64 v), ?_, Env.bind_same .., by simpa only [List.append_assoc] using ls.join rs j n (.bits 64 v)⟩
          refine path.join (.single ?_)
          change stepWith {} g (point m z (j :: rest)) = _
          simp only [stepWith, show (point m z (j :: rest)).current = none from rfl,
            Option.getD_none,applied,hv]
          rfl


def seed : Node := {op := .const_unit, ty := 8}

def rootRegion (e : Expr) (last : Nat) : Region :=
  {kind := .fn_region, purity := 5, args := [.arg 0,.arg 1],
   results := [e.port], nodes := 0 :: (e.schedule ++ [last]), stateIn := [0], stateOut := [0]}

def shell (g : Graph) (s : Bool) (e : Expr) (last : Nat) :=
  decide (g.root = 0 ∧ g.sret = none ∧ g.region? 0 = some (rootRegion e last) ∧
    g.node? 0 = some seed ∧ g.node? last =
      some (scalarExit 0 none (Width.w64.ty s) .ret_val (some e.port)))

def init (x y : Nat) : Registers :=
  {env := (Env.bind (fun _ => none) (.arg 0) (.bits 64 x)).bind (.arg 1) (.bits 64 y)}

theorem exitStep {last : Nat} {e : Expr} {v : Nat}
    (node : g.node? last = some (scalarExit 0 none (Width.w64.ty s) .ret_val (some e.port)))
    (has : p.env e.port = some (.bits 64 v)) :
    (machine g).Complete (point m p [last]) ⟨.returned (.bits 64 v),m,[]⟩ := by
  let n := scalarExit 0 none (Width.w64.ty s) .ret_val (some e.port)
  have args : p.env.read n.inputs = some [.bits 64 v] := by
    change [e.port].mapM p.env = _
    simp only [List.mapM_cons,has]
    rfl
  let q := {p with tokens := p.tokens.advance n, tick := p.tick + 1}
  refine ⟨{point m q [] with halted := some (.returned (.bits 64 v))}, .single ?_, rfl⟩
  change stepWith {} g (point m p [last]) = _
  change p.env.read (scalarExit 0 none (Width.w64.ty s) .ret_val (some e.port)).inputs = _ at args
  simp only [stepWith,point,Option.getD_none,advance,node,args]
  rfl

theorem returns {last : Nat} {e : Expr} (valid : g.valid = true)
    (frame : shell g s e last = true) (body : writes g s e = true)
    (m : Memory) (x y : Nat) :
    (machine g).Returns (input m x y) ⟨result (e.eval s x y),m,[]⟩ := by
  obtain ⟨root,hidden,region,head,tail⟩ := of_decide_eq_true frame
  let p := init x y
  let q := store p 0 seed .unit
  have beginRun : Flow.start g (input m x y) = point m p (0 :: (e.schedule ++ [last])) := by
    simp only [Flow.start,activate,root,hidden,region]
    rfl
  have leading : (machine g).step (point m p (0 :: (e.schedule ++ [last]))) []
      (point m q (e.schedule ++ [last])) := by
    change stepWith {} g _ = _
    simp only [stepWith,point,Option.getD_none,advance,head]
    rfl
  have run := strict (g := g) (m := m) (p := q) (x := x) (y := y)
    e body ⟨rfl,rfl⟩ [last]
  have done : (machine g).Complete (point m q (e.schedule ++ [last]))
      ⟨result (e.eval s x y),m,[]⟩ := by
    cases h : e.eval s x y with
    | none => rw [h] at run; exact run
    | some v =>
      rw [h] at run
      obtain ⟨r,path,hv,_⟩ := run
      exact before path (exitStep tail hv)
  obtain ⟨t,path,fin⟩ := done
  exact ⟨t,⟨_,⟨valid,beginRun⟩,.next (a := []) (b := []) leading path⟩,fin⟩

end Dst
end Flurry.Neo.Lower.Tree
