//! End-to-end tests for Proposal 0002 (`meta.runtime.invoke`):
//! - `meta.runtime.encode_flat` / `decode_flat` / `cache_key` (`FLV1` + SHA-256)
//! - `meta.runtime.invoke_fn` Tier 1 deterministic fuel-bounded sandbox
//! - `meta.runtime.invoke_host_command` Tier 2 default-deny capability policy, stdout capture,
//!   and `OutputTooLarge` enforcement.

#[path = "common/scratch.rs"]
mod scratch;

use scratch::TempDir;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use luna::fcu_driver::check_path_fcu;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> TempDir {
    TempDir::new(label)
}

#[test]
fn meta_runtime_invoke_fn_flat_codec_and_host_command_e2e() {
    let dir = fresh_temp_dir("full");
    let src_path = dir.join("main.fl");
    let cache_dir = dir.join("cache");
    let sysroot = repo_root().join("library");

    let source = r#"
use meta.runtime.{
    HostCapability,
    HostInvokeErr,
    HostInvocationPolicy,
    cache_key,
    decode_flat,
    encode_flat,
    invoke_fn,
    invoke_host_command,
};

struct PassInput {
    base: i32,
    scale: i32,
    bias: i32,
}

-- Ordinary RUNTIME function (NOT `comptime fn`) invoked via Proposal 0002 Tier-1 sandbox.
fn runtime_affine_pass(inp: PassInput) -> i32 {
    var acc: i32 = inp.base;
    var i: i32 = 0i32;
    while i < inp.scale {
        acc = acc + inp.bias;
        i = i + 1i32;
    }
    acc
}

fn runtime_heavy_loop(n: i32) -> i32 {
    var acc: i32 = 0i32;
    var i: i32 = 0i32;
    while i < n {
        acc = acc + 1i32;
        i = i + 1i32;
    }
    acc
}

comptime fn verify_all_proposal_0002() -> i32 {
    -- 1. FLV1 flat binary encode / decode round-trip + corruption rejection
    let encoded = encode_flat(PassInput { base: 10i32, scale: 4i32, bias: 8i32 });
    if encoded.len() < 6 {
        return 1i32;
    }
    -- Magic header "FLV1" = [70, 76, 86, 49]
    if encoded[0] != 70u8 or encoded[1] != 76u8 or encoded[2] != 86u8 or encoded[3] != 49u8 {
        return 2i32;
    }
    let decoded = decode_flat(PassInput, encoded)! {
        _ => return 3i32,
    };
    if decoded.base != 10i32 or decoded.scale != 4i32 or decoded.bias != 8i32 {
        return 4i32;
    }
    -- Corrupt magic byte must be rejected with InvalidArtifact
    let corrupted: meta.List<u8> = [0u8, 76u8, 86u8, 49u8, 1u8, 0u8, 0u8];
    let corrupt_rejected = decode_flat(PassInput, corrupted) match {
        _! => false,
        error HostInvokeErr.InvalidArtifact => true,
        error _ => false,
    };
    if not corrupt_rejected {
        return 5i32;
    }

    -- 2. Deterministic SHA-256 content-addressed cache key
    let k1 = cache_key("runtime_affine_pass", encoded);
    let k2 = cache_key("runtime_affine_pass", encoded);
    let k3 = cache_key("other_pass", encoded);
    if k1 != k2 or k1 == k3 {
        return 6i32;
    }

    -- 3. Tier 1 sandboxed invocation of runtime function (10 + 4 * 8 = 42)
    let r1 = invoke_fn(
        runtime_affine_pass,
        PassInput { base: 10i32, scale: 4i32, bias: 8i32 },
        i32,
    )! {
        _ => return 7i32,
    };
    if r1 != 42i32 {
        return 8i32;
    }
    -- The same snapshot must still honor a smaller fuel budget.
    let reduced = invoke_fn(
        runtime_affine_pass,
        PassInput { base: 10i32, scale: 4i32, bias: 8i32 },
        i32,
        .max_fuel = 1,
    ) match {
        error HostInvokeErr.TimeoutExceeded => true,
        _ => false,
    }
    return 17i32 while not reduced;
    -- A failed call must leave the outer budget and sandbox usable.
    let r2 = invoke_fn(
        runtime_affine_pass,
        PassInput { base: 10i32, scale: 4i32, bias: 8i32 },
        i32,
    )! {
        _ => return 9i32,
    };
    if r2 != 42i32 {
        return 10i32;
    }

    -- 4. Tier 1 fuel limit enforcement
    let fuel_hit = invoke_fn(runtime_heavy_loop, 50000i32, i32, .max_fuel = 15) match {
        _! => false,
        error HostInvokeErr.TimeoutExceeded => true,
        error _ => false,
    };
    if not fuel_hit {
        return 11i32;
    }

    -- 5. Tier 2 host command: default-deny policy must reject
    let deny = HostInvocationPolicy.deny_all();
    let denied_ok = invoke_host_command("echo", ["hello"], deny, HostCapability.process) match {
        _! => false,
        error HostInvokeErr.CapabilityDenied => true,
        error _ => false,
    };
    if not denied_ok {
        return 12i32;
    }

    -- 6. Tier 2 host command: explicit Process capability captures stdout
    let allow_proc = HostInvocationPolicy.deny_all().allow(HostCapability.process);
    let out = invoke_host_command("echo", ["flurry-p0002"], allow_proc, HostCapability.process)! {
        _ => return 13i32,
    };
    if out.exit_code() != 0isize {
        return 14i32;
    }
    if out.stdout() != "flurry-p0002\n" {
        return 16i32;
    }

    -- 7. Tier 2 host command: max_output_bytes limit enforced
    let tiny = allow_proc.with_limits(4, 5000);
    let too_large = invoke_host_command("echo", ["exceeds-four-bytes"], tiny, HostCapability.process) match {
        _! => false,
        error HostInvokeErr.OutputTooLarge => true,
        error _ => false,
    };
    if not too_large {
        return 15i32;
    }

    0i32
}

const VERIFIED_CODE: i32 = verify_all_proposal_0002();

pub fn main() -> i32 {
    VERIFIED_CODE
}
"#;
    fs::write(&src_path, source).unwrap();

    let report = check_path_fcu(&src_path, &sysroot, &cache_dir, 1).unwrap();
    assert_eq!(
        report.error_count,
        0,
        "expected clean check, got:\n{}",
        report.diagnostics.join("\n")
    );
    let run_out = Command::new(env!("CARGO_BIN_EXE_luna"))
        .args([
            "run",
            src_path.to_str().unwrap(),
            "--sysroot",
            sysroot.to_str().unwrap(),
            "--no-cache",
        ])
        .output()
        .expect("run luna");
    assert_eq!(
        run_out.status.code(),
        Some(0),
        "expected exit code 0, got {:?}, stdout={}, stderr={}",
        run_out.status.code(),
        String::from_utf8_lossy(&run_out.stdout),
        String::from_utf8_lossy(&run_out.stderr)
    );
}
