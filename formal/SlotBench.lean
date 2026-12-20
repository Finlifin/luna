import Flurry.SlotReplay

open Flurry.Slot

-- Measure accepted semantic replay in the Lean interpreter. Keep JSON
-- round-trip and fixture checks outside the timed loop.
def measureReplay {α : Type} [Lean.ToJson α] [Lean.FromJson α] [DecidableEq α]
    (name : String) (proof : α) (steps : Nat) (check : Nat → α → Bool) (n : Nat) : IO Unit := do
  let bytes := (Lean.toJson proof).compress
  let decoded ← IO.ofExcept <| Lean.Json.parse bytes >>= Lean.fromJson? (α := α)
  unless decoded = proof do throw <| IO.userError "certificate round-trip"
  let input ← IO.mkRef decoded
  unless check 7 decoded && !check 8 decoded do throw <| IO.userError "wrong contract"
  let start ← IO.monoNanosNow
  for _ in [:n] do
    unless check 7 (← input.get) do throw <| IO.userError "replay failed"
  let elapsed := (← IO.monoNanosNow) - start
  let status ← IO.FS.readFile "/proc/self/status"
  let some peak := (status.splitOn "\n").find? (·.startsWith "VmHWM:") |
    throw <| IO.userError "Linux VmHWM unavailable"
  IO.println s!"{name} bytes={bytes.utf8ByteSize} steps={steps} checks={n} ns={elapsed} {peak}"

def main (args : List String) : IO Unit := do
  unless dump exampleCode = fixture && dump faulty != fixture do
    throw <| IO.userError "mismatched program"
  unless checkV3 7 evidence.vc && !checkV4 faulty 7 evidence &&
      checkV4 exampleCode 7 evidence do throw <| IO.userError "fault injection"
  let [version, count] := args | throw <| IO.userError "expected v3|v4 iterations"
  let some n := count.toNat? | throw <| IO.userError "invalid iterations"
  unless n > 0 do throw <| IO.userError "zero iterations"
  match version with
  | "v3" => measureReplay version evidence.vc 2 checkV3 n
  | "v4" => measureReplay version evidence (2 + evidence.yes.length + evidence.no.length) (checkV4 exampleCode) n
  | _ => throw <| IO.userError "unknown version"
