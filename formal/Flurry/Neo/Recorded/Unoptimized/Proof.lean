import Flurry.Neo.Recorded.Proof
import Flurry.Neo.Recorded.Unoptimized.AMD64
import Flurry.Neo.Recorded.Unoptimized.ARM64

namespace Flurry.Neo.Recorded.Unoptimized
open Pipeline Machine
open Pipeline.Identity (Allowed)

set_option maxRecDepth 8192
set_option maxHeartbeats 4000000

def path : Arch → Capture.Path
  | .x86_64 => AMD64.path
  | .aarch64 => ARM64.path

def request (a : Arch) : Request :=
  { options := {options a with level := 0}, program := program a, depth := 2
    decisions := {profile := .debug, arch := a}, changes := []
    path := .optimizing ((evidence (path a)).get (by cases a <;> decide)) }

def snapshot : Arch → Capture.Snapshot
  | .x86_64 => {units := [AMD64.raw], lower := AMD64.lowered, path := AMD64.path, fetched := AMD64.code}
  | .aarch64 => {units := [ARM64.raw], lower := ARM64.lowered, path := ARM64.path, fetched := ARM64.code}

def image : Arch → Hydrate.ELFRead.Image
  | .x86_64 => AMD64.image
  | .aarch64 => ARM64.image

theorem endpoints :
    AMD64.source = unit .x86_64 ∧ ARM64.source = unit .aarch64 ∧
    AMD64.optimized = AMD64.lowered ∧ ARM64.optimized = ARM64.lowered :=
  ⟨rfl,rfl,rfl,rfl⟩

theorem checked (a : Arch) : (snapshot a).check (request a) = true := by
  cases a <;> decide

theorem alignment (a : Arch) : Capture.Alignment (snapshot a) (request a) :=
  Capture.aligned (checked a)

theorem fetched (a : Arch) :
    Hydrate.ELFRead.fetch a (image a) "identity" = some (snapshot a).fetched := by
  cases a
  · exact AMD64.fetched
  · exact ARM64.fetched

theorem verified (a : Arch) :
    ∃ bs, replay (request a) = .ok bs ∧
      Hydrate.ELFRead.fetch a (image a) "identity" = some bs ∧
      (start a).Refines (atHost Allowed (request a).options (unit a) bs) := by
  refine ⟨_, (alignment a).code, fetched a, ?_⟩
  have proof := Recorded.source_to_fetched a (Recorded.fetched a)
  cases a <;> exact proof

theorem rejects_missing_path (a : Arch) :
    ({snapshot a with path := .direct} : Capture.Snapshot).check (request a) = false := by
  cases a <;> decide

theorem rejects_truncated_text (a : Arch) :
    ({snapshot a with fetched := (snapshot a).fetched.dropLast} : Capture.Snapshot).check
      (request a) = false := by
  cases a <;> decide

end Flurry.Neo.Recorded.Unoptimized
