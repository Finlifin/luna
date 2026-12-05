# `random` (`lang.flurry`, Tier 2 Thin Protocol Package)

Official Tier 2 thin protocol package defining pseudo-random number generator traits, cryptographic-strength marker contracts, distribution descriptors, compile-time dual `ComptimeRngCore`, and injectable randomness algebraic effects.

## Package Boundary

- **Tier**: Tier 2 Official Thin Protocol (`lang.flurry`, outside the 6 builtin packages).
- **Dependencies**: Tier 1 `builtin`, `meta`.
- **Downstream Consumers**: Tier 2 `testing` (`Arbitrary<strategy>` depends on `random.RngCore`) and Tier 3 RNG/simulation/property-testing packages.
- **Slice Convention**: Uses Flurry's unified `builtin.Slice<u8>` view for `fill_bytes`, `try_fill_bytes`, and `random_bytes` (per `10-official-protocol-packages-and-boundary.md` §5 Q3: `Slice` is in `builtin` and `MutSlice` does not exist).
- **Explicitly Excluded (Tier 2 Thin-Protocol Red Line)**:
  - No concrete PRNG or CSPRNG state machines (no PCG, Xoshiro, SplitMix64, ChaCha20-DRBG, or Mersenne Twister engines).
  - No thread-local global default RNG or OS entropy pool caches (raw OS syscalls such as `getrandom` belong in Tier 1 `std.os.*`; wrapped engines belong in Tier 3).
  - No complex statistical distribution engines (Normal/Gaussian, Poisson, Exponential, Gamma, etc.).

## Exported API

| Item | Kind | Description |
|---|---|---|
| `RngErr` | `enum` | `EntropyUnavailable`, `InvalidRange`, `EmptySlice`, `ReseedFailed` |
| `RngCore` | `trait` | Core RNG interface (`next_u32`, `next_u64`, `fill_bytes`, `try_fill_bytes`) |
| `CryptoRng` | `trait` | Cryptographic unpredictability marker supertrait (`CryptoRng :- RngCore`) |
| `SeedableRng` | `trait` | Reproducible seeding contract (`SEED_BYTES`, `from_seed`, `from_rng`) |
| `RngExt` | `trait` | Thin convenience extension (`sample_with`, `gen_bool`) |
| `Distribution<T>` | `trait` | Generic distribution sampler (`sample`) |
| `Uniform<T>` | `struct` | Pure `[low, high_exclusive)` range descriptor (`new`, `new_unchecked`, `low`, `high_exclusive`) |
| `ComptimeRngCore` | `pure comptime trait` | Compile-time dual (`next_u32`, `next_u64`) using value-reference `self` |
| `random_bytes` | `effect` | `pub effect random_bytes(output: Slice<u8>) -> !RngErr void;` |
| `random_u64` | `effect` | `pub effect random_u64() -> !RngErr u64;` |

## Tier 3 Usage & Handler Sketch

```flurry
use builtin.{Array, u64, u8}
use random.{CryptoRng, RngCore, RngErr, random_u64}

-- Cryptographic callers enforce CryptoRng so non-crypto PRNGs are rejected at compile time:
fn generate_session_nonce(rng: *R) -> !RngErr Array<u8, 12usize>
where
    R :- CryptoRng,
{
    var nonce: Array<u8, 12usize> = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
    rng.try_fill_bytes(nonce.as_slice())!;
    nonce
}

-- Business logic uses `#random_u64` and stays pure/testable via effect handlers:
fn roll_die() -> #random_u64 !RngErr u64 {
    let raw = random_u64()#!;
    (raw % 6u64) + 1u64
}

fn deterministic_test_roll() -> !RngErr u64 {
    roll_die()# {
        random_u64() => 42u64,
    }
}
```
