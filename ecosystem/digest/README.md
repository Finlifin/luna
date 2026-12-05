# `digest` (`lang.flurry`, Tier 2 Thin Protocol Package)

Official Tier 2 thin protocol package defining keyless cryptographic hash digest and extendable-output function (XOF) contracts for the Flurry ecosystem.

## Package Boundary

- **Tier**: Tier 2 Official Thin Protocol (`lang.flurry`, outside the 6 builtin packages).
- **Dependencies**: Tier 1 `builtin`, `meta`.
- **Slice Convention**: Uses Flurry's unified `builtin.Slice<u8>` view (per author decision on `10-official-protocol-packages-and-boundary.md` §5 Q3: `Slice` resides in `builtin` and there is no separate `MutSlice` type).
- **Explicitly Excluded (Tier 2 Thin-Protocol Red Line)**:
  - No concrete hash/XOF implementations (no SHA-256, SHA-512, SHA-3, Keccak, BLAKE2, BLAKE3, SHAKE, MD5, or CRC compression/sponge engines).
  - No keyed MACs, AEADs, KDFs, or digital signatures (those belong in Tier 2 `crypto` and Tier 3 providers).
  - No non-cryptographic collection hashing (`Hash` / `Hasher` / `BuildHasher` stay in Tier 1 `builtin`).
  - No implicit heap allocation or global allocator dependency.

## Exported API

| Item | Kind | Description |
|---|---|---|
| `DigestErr` | `enum` | `InvalidLength`, `AlreadyFinalized`, `OutputTooSmall`, `UnsupportedAlgorithm` |
| `Digest<alg: Symbol>` | `trait` | Streaming & one-shot fixed-length cryptographic digest (`DIGEST_BYTES`, `BLOCK_BYTES`, `new`, `update`, `finalize`, `reset`, `digest_once`) |
| `ExtendableOutput<alg: Symbol>` | `trait` | Streaming & one-shot XOF absorb/squeeze protocol (`new_xof`, `absorb`, `squeeze`, `reset`, `xof_once`) |
| `ComptimeDigest<alg: Symbol>` | `pure comptime trait` | Compile-time dual of `Digest` with identical method names and value-reference `self` |
| `ComptimeExtendableOutput<alg: Symbol>` | `pure comptime trait` | Compile-time dual of `ExtendableOutput` returning `meta.List<u8>` |

## Tier 3 Implementation & Usage Sketch

```flurry
-- In Tier 3 package `blake3`:
use builtin.{Array, Slice, u8, usize}
use digest.{ComptimeDigest, Digest}
use meta.List;

pub struct Blake3Hasher {
    -- internal state owned by Tier 3 `blake3`
}

impl Digest<.blake3> for Blake3Hasher {
    assoc DIGEST_BYTES: usize = 32usize;
    assoc BLOCK_BYTES: usize = 64usize;

    fn new() -> Self { {- ... -} }
    fn update(*self, data: Slice<u8>) { {- ... -} }
    fn finalize(self) -> Array<u8, 32usize> { {- ... -} }
    fn reset(*self) { {- ... -} }
}

comptime impl ComptimeDigest<.blake3> for Blake3Hasher {
    assoc DIGEST_BYTES: usize = 32usize;
    assoc BLOCK_BYTES: usize = 64usize;

    comptime fn new() -> Self { {- ... -} }
    comptime fn update(self, data: List<u8>) { {- ... -} }
    comptime fn finalize(self) -> Array<u8, 32usize> { {- ... -} }
    comptime fn reset(self) { {- ... -} }
}

-- Generic caller independent of any concrete hash crate:
fn hash_payload(payload: Slice<u8>) -> Array<u8, H.as(Digest<alg>).DIGEST_BYTES>
where
    alg: Symbol,
    H :- Digest<alg>,
{
    H.as(Digest<alg>).digest_once(payload)
}
```
