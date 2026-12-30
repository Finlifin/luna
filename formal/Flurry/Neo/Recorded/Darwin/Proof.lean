import Flurry.Neo.Recorded.Darwin.Legacy
import Flurry.Neo.Recorded.Darwin.ARM64
import Flurry.Neo.Recorded.DarwinO0.ARM64
import Flurry.Neo.Recorded.DarwinDirect.ARM64
import Flurry.Neo.Recorded.Direct.Arm
import Flurry.Neo.Recorded.Unoptimized.Proof

namespace Flurry.Neo.Recorded.Darwin
open Pipeline Machine Hydrate.MachORead
open Pipeline.Identity (Allowed)

set_option maxRecDepth 8192
set_option maxHeartbeats 4000000

inductive Build where
  | o1 | o0 | direct

def image : Build → Hydrate.ELFRead.Image
  | .o1 => ARM64.image
  | .o0 => DarwinO0.ARM64.image
  | .direct => DarwinDirect.ARM64.image

def code : Build → Hydrate.Bytes
  | .o1 => ARM64.code
  | .o0 => DarwinO0.ARM64.code
  | .direct => DarwinDirect.ARM64.code

def config (b : Build) : Driver.Options :=
  { link := {arch := .aarch64, format := .machO}
    backend := match b with | .direct => .tpde | _ => .maxOpt
    level := match b with | .o1 => 1 | _ => 0
    verifyRA := true }

def rows : Build → IIR.RawBody × IIR.IirUnit × Flow.Columns.Image × Flow.Columns.Image × Capture.Path
  | .o1 => (ARM64.raw,ARM64.source,ARM64.lowered,ARM64.optimized,ARM64.path)
  | .o0 => (DarwinO0.ARM64.raw,DarwinO0.ARM64.source,DarwinO0.ARM64.lowered,
            DarwinO0.ARM64.optimized,DarwinO0.ARM64.path)
  | .direct => (DarwinDirect.ARM64.raw,DarwinDirect.ARM64.source,DarwinDirect.ARM64.lowered,
                DarwinDirect.ARM64.optimized,DarwinDirect.ARM64.path)

theorem shared (b : Build) :
    rows b = (raw .aarch64,unit .aarch64,columns .aarch64 false,
      columns .aarch64 (match b with | .o1 => true | _ => false),
      match b with
      | .o1 => RecordedMach.path .aarch64
      | .o0 => Unoptimized.path .aarch64
      | .direct => .direct) := by cases b <;> rfl

theorem generation :
    generate (config .o1) (unit .aarch64) (graph .aarch64 true)
      (.optimizing (ev .aarch64)) = .ok (code .o1) ∧
    generate (config .o0) (unit .aarch64) (graph .aarch64 false)
      (Unoptimized.request .aarch64).path = .ok (code .o0) :=
  ⟨rfl,rfl⟩

theorem fetched (b : Build) :
    fetch (image b) "_identity" (code b).length = some (code b) := by
  cases b
  · exact ARM64.fetched
  · exact DarwinO0.ARM64.fetched
  · exact DarwinDirect.ARM64.fetched

theorem verified (b : Build) :
    ∃ bs, fetch (image b) "_identity" (code b).length = some bs ∧
      (start .aarch64).Refines (atHost Allowed (config b) (unit .aarch64) bs) := by
  refine ⟨_, fetched b, ?_⟩
  cases b with
  | direct => exact Direct.arm_refines
  | o1 | o0 => exact source_to_fetched .aarch64 (Recorded.fetched .aarch64)

def legacy : Build → Hydrate.ELFRead.Image
  | .o1 => Legacy.o1
  | .o0 => Legacy.o0
  | .direct => Legacy.direct

/-- In the historical images a name alone does not distinguish the startup wrapper from the user
function. LC_MAIN is a different lookup and still selects the wrapper. -/
theorem duplicate_main (b : Build) :
    (locate (legacy b) "_main").map Prod.snd = some [0x1000002c0,0x100000290] := by
  cases b <;> decide

theorem reject_ambiguous (b : Build) (n : Nat) : fetch (legacy b) "_main" n = none := by
  obtain ⟨⟨t,vs⟩,found,eq⟩ := Option.map_eq_some_iff.mp (duplicate_main b)
  change vs = _ at eq
  subst vs
  exact ambiguous found n

theorem reject_overrun (b : Build) :
    fetch (image b) "_identity" 16384 = none := by cases b <;> decide

end Flurry.Neo.Recorded.Darwin
