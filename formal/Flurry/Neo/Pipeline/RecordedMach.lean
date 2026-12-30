import Flurry.Neo.Pipeline.RecordedMachRows

namespace Flurry.Neo.Pipeline.RecordedMach
open Machine Identity Recorded

def path : Arch → Capture.Path
  | .x86_64 => AMD64.path
  | .aarch64 => ARM64.path

abbrev Row := Bool × Mach.Raw.MachFunc

/-- Switch to physical cells at the allocator output, irrespective of
which following passes leave the assignment table unchanged. -/
def outputs : Bool → List (Driver.Pass × Mach.Raw.MachFunc) → List Row
  | _, [] => []
  | allocated, (p,r) :: rest =>
    let post := allocated || (match p with | .allocate _ => true | _ => false)
    (post,r) :: outputs post rest

def stages : Capture.Path → List Row
  | .direct => []
  | .mach first rest => (false,first) :: outputs false rest

theorem outputs_exact (allocated : Bool) (ps : List (Driver.Pass × Mach.Raw.MachFunc)) :
    (outputs allocated ps).map Prod.snd = ps.map Prod.snd := by
  induction ps generalizing allocated with
  | nil => rfl
  | cons p ps ih => simp [outputs,ih]

/-- The view retains the original decoded function, including its exact
assignment data. Only the executing operand indices change after RA. -/
def Realized (row : Row) : Prop :=
  ∃ decoded machineBody, row.2.decode = some decoded ∧
    view row.1 decoded = some machineBody ∧ Executes (Mach.machine machineBody)

theorem before (a : Arch) : Realized (false,selected a) :=
  ⟨_,_,selected_decode a false,rfl,virtual_run a false⟩

theorem after (a : Arch) (done : Bool) : Realized (true,stage a done) := by
  obtain ⟨f,hf,hg⟩ := Option.bind_eq_some_iff.mp (placed_decode a done)
  exact ⟨_,_,hf,hg,physical_run a done⟩

theorem path_nonempty (a : Arch) :
    (stages (path a)).head? = some (false,selected a) ∧
    (true,assigned a) ∈ stages (path a) ∧
    (stages (path a)).getLast? = some (true,elided a) := by
  cases a <;> exact ⟨rfl,by simp [stages,path,AMD64.path,ARM64.path,assigned,outputs],rfl⟩

theorem recorded (a : Arch) (row : Row) (member : row ∈ stages (path a)) :
    Realized row := by
  have first := before a
  have second := after a false
  have third := after a true
  cases a <;>
    simp only [stages,path,AMD64.path,ARM64.path,outputs,Bool.false_or,Bool.true_or,
      List.mem_cons,List.not_mem_nil,or_false] at member <;>
    simp only [or_self,or_self_left] at member <;>
    rcases member with rfl | rfl | rfl <;> assumption

theorem executes {row : Row} (valid : Realized row) :
    ∃ f, decoder row.1 row.2 = some f ∧ Executes (Mach.machine f) := by
  obtain ⟨_,g,decode,physicalView,runs⟩ := valid
  exact ⟨g,Option.bind_eq_some_iff.mpr ⟨_,decode,physicalView⟩,runs⟩

/-- The same construction applies to adjacent stages and to arbitrary
subsequences. Silent execution is quantified over all admissible inputs. -/
noncomputable def diagram {S T : Type} {src : Machine S} {dst : Machine T}
    (left : Executes src) (right : Executes dst) (det : dst.Determinate) :
    Diagram (src.onInputs Allowed) (dst.onInputs Allowed) := by
  apply Diagram.ofSilent (det.restrict Allowed)
  · rintro _ ⟨_, ⟨x,m,rfl,bound⟩, _⟩
    obtain ⟨s,init⟩ := (right x m bound).1
    exact ⟨s,⟨x,m,rfl,bound⟩,init⟩
  · rintro _ t ⟨⟨x,m,rfl,bound⟩,init⟩
    obtain ⟨⟨s,start⟩,run⟩ := left x m bound
    obtain ⟨u,p,fin⟩ := run s start
    obtain ⟨v,q,halt⟩ := (right x m bound).2 t init
    exact ⟨.returned (.bits 64 x),m,
      (restricted_return _ _ _).mpr ⟨⟨x,m,rfl,bound⟩,u,⟨s,start,p⟩,fin⟩,
      v,(restricted_path _).mpr q,halt⟩

theorem transport (a : Arch) {r s : Row}
    (hr : r ∈ stages (path a)) (hs : s ∈ stages (path a)) :
    ∃ f g, decoder r.1 r.2 = some f ∧ decoder s.1 s.2 = some g ∧
      Nonempty (Diagram (atMach Allowed f) (atMach Allowed g)) := by
  obtain ⟨f,hf,src⟩ := executes (recorded a r hr)
  obtain ⟨g,hg,dst⟩ := executes (recorded a s hs)
  exact ⟨f,g,hf,hg,⟨diagram src dst (mach_det g)⟩⟩

theorem to_native (a : Arch) {r : Row} (hr : r ∈ stages (path a)) :
    ∃ f, decoder r.1 r.2 = some f ∧
      (atMach Allowed f).Refines ((native a (text a)).onInputs Allowed) := by
  obtain ⟨f,hf,src⟩ := executes (recorded a r hr)
  obtain ⟨dst,det⟩ := runs a
  exact ⟨f,hf,(diagram src dst det).sound⟩

end Flurry.Neo.Pipeline.RecordedMach
