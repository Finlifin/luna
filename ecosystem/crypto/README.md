# `crypto` (`lang.flurry`, Tier 2 Thin Protocol Package)

Official Tier 2 thin protocol package defining keyed cryptographic primitives, side-channel/zeroization safety contracts, digest-bridged signing protocols, and the `csprng_fill` algebraic effect.

## Package Boundary

- **Tier**: Tier 2 Official Thin Protocol (`lang.flurry`, outside the 6 builtin packages).
- **Dependencies**: Tier 1 `builtin`, `attrs`, `std`; Tier 2 `digest`.
- **Slice & Allocator Conventions**:
  - Uses Flurry's unified `builtin.Slice<u8>` view for both read-only and in-place writable buffers (per `10-official-protocol-packages-and-boundary.md` §5 Q3: `Slice` is in `builtin` and `MutSlice` does not exist).
  - All allocating methods (`Aead.seal`, `Aead.open`) parameterize over Flurry's runtime-dependent allocator clause (`where .A: Type = DefaultAllocator, requires A :- Allocator, quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref`) and never hardcode `SystemAllocator`.
- **Explicitly Excluded (Tier 2 Thin-Protocol Red Line)**:
  - No concrete cipher, AEAD, MAC, KDF, signature, or key-exchange implementations (no AES-GCM, ChaCha20-Poly1305, HMAC, HKDF, Argon2, Ed25519, X25519, RSA, ECDSA, S-boxes, or curve arithmetic).
  - No TLS/Noise/SSH protocol state machines or X.509/ASN.1 certificate parsers.
  - No keyless hash digest definitions (those live in Tier 2 `digest`).

## Exported API

| Item | Kind | Description |
|---|---|---|
| `CryptoErr` | `enum` | `InvalidKey`, `InvalidNonce`, `AuthenticationFailed`, `BufferTooSmall`, `InvalidSignature`, `KeyGenerationFailed`, `UnsupportedAlgorithm`, `EntropyFailed`, `AllocFailed`, `DigestFailed(DigestErr)` |
| `ConstantTimeEq` | `trait` | Constant-time equality (`ct_eq`, default `ct_ne`) preventing timing side channels |
| `Zeroize` | `trait` | Explicit volatile memory scrubbing contract (backed by `^attrs.mem.volatile`) |
| `ZeroizeOnDrop` | `trait` | Marker supertrait (`Zeroize + Drop`) for keys scrubbed automatically on drop |
| `Mac<alg: Symbol>` | `trait` | Keyed message authentication code (`KEY_BYTES`, `TAG_BYTES`, `new_from_key`, `update`, `finalize`, `verify_tag`) |
| `Aead<alg: Symbol>` | `trait` | Authenticated encryption (`KEY_BYTES`, `NONCE_BYTES`, `TAG_BYTES`, `new`, `seal_in_place`, `open_in_place`, `seal`, `open`) |
| `Kdf<alg: Symbol>` | `trait` | Key derivation function (`derive_key` with optional `?Slice<u8>` salt) |
| `Signer<alg: Symbol>` | `trait` | Digital signature signer (`Signature`, `VerifyingKey`, `sign`, `verifying_key`) |
| `Verifier<alg: Symbol>` | `trait` | Digital signature verifier (`Signature`, `verify`) |
| `DigestSigner<alg, hash_alg>` | `trait` | Pre-hashed digest signer accepting `D :- digest.Digest<hash_alg>` |
| `DigestVerifier<alg, hash_alg>` | `trait` | Pre-hashed digest verifier accepting `D :- digest.Digest<hash_alg>` |
| `KeyExchange<alg: Symbol>` | `trait` | Affine key agreement (`PublicKey`, `SharedSecret`, `public_key`, `diffie_hellman`) |
| `csprng_fill` | `effect` | `pub effect csprng_fill(output: Slice<u8>) -> !CryptoErr void;` |

## Security Invariants for Tier 3 Implementors

1. `Mac.verify_tag` and `Aead.open*` must compare authentication tags in constant time (`ConstantTimeEq`) rather than short-circuit `==`.
2. `Aead.open_in_place` must zeroize `buffer` before returning `error CryptoErr.AuthenticationFailed`.
3. `Zeroize.zeroize` must perform volatile writes (e.g. via `^attrs.mem.volatile`) so compiler optimization cannot elide secret wiping.

## Tier 3 Usage & Handler Sketch

```flurry
use builtin.{Array, Slice, u8}
use crypto.{Aead, CryptoErr, Zeroize, csprng_fill}
use std.collections.Vec;
use std.mem.{AllocErr, Allocator, DefaultAllocator}

pub struct SessionKey {
    ^attrs.mem.volatile
    raw: Array<u8, 32usize>,
}

-- Named Tier 3 deriver (no global default strategy registered by Tier 2):
derive Zeroize.use(zeroize_lib.by_fields) for SessionKey;

fn seal_with_fresh_nonce(
    cipher: *C,
    aad: Slice<u8>,
    plaintext: Slice<u8>,
) -> #csprng_fill ![CryptoErr, AllocErr] Vec<u8, .A = A, .allocator = allocator>
where
    C :- Aead<.chacha20_poly1305>,
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
{
    var nonce: Array<u8, 12usize> = [0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8];
    csprng_fill(nonce.as_slice())#!;
    cipher.seal<.A = A, .allocator = allocator>(nonce, aad, plaintext)
}
```
