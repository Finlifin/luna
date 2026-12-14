//! Proposal 0002: `meta.runtime.invoke` layered trust model, content-addressed
//! invocation cache, and capability-gated host command execution.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use flurry_hash::Sha256;

/// Execution trust tier per Proposal 0002 §2.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExecutionTier {
    /// Tier 0: pure declarative comptime evaluation (zero external execution).
    Tier0Declarative,
    /// Tier 1: default deterministic sandbox (fuel-bounded, zero I/O, flat-value ABI).
    Tier1Sandbox,
    /// Tier 2: explicit capability-authorized host subprocess (isolated env, timeout & output caps).
    Tier2TrustedHost,
}

/// Capability bits matching `meta.runtime.HostCapability`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostCapabilityKind {
    Filesystem,
    Network,
    Process,
    Environment,
    Clock,
}

/// Default-deny invocation policy matching `meta.runtime.HostInvocationPolicy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostInvokePolicy {
    pub allowed: Vec<HostCapabilityKind>,
    pub max_output_bytes: usize,
    pub timeout_ms: u64,
}

impl Default for HostInvokePolicy {
    fn default() -> Self {
        Self {
            allowed: Vec::new(),
            max_output_bytes: 1_048_576,
            timeout_ms: 30_000,
        }
    }
}

impl HostInvokePolicy {
    pub fn permits(&self, cap: HostCapabilityKind) -> bool {
        self.allowed.contains(&cap)
    }

    pub fn policy_hash(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"FLURRY-INVOKE-POLICY-V1:");
        for cap in [
            HostCapabilityKind::Filesystem,
            HostCapabilityKind::Network,
            HostCapabilityKind::Process,
            HostCapabilityKind::Environment,
            HostCapabilityKind::Clock,
        ] {
            h.update(&[u8::from(self.permits(cap))]);
        }
        h.update(&(self.max_output_bytes as u64).to_le_bytes());
        h.update(&self.timeout_ms.to_le_bytes());
        h.finalize()
    }
}

/// Content-addressed invocation cache key (Proposal 0002 §3.4 Early Cutoff):
/// `SHA-256(target_fn_code_hash || input_snapshot_hash || policy_hash)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InvokeCacheKey(pub [u8; 32]);

impl InvokeCacheKey {
    pub fn compute(
        tier: ExecutionTier,
        target_code_hash: &[u8; 32],
        input_flv1_bytes: &[u8],
        policy_hash: &[u8; 32],
    ) -> Self {
        let mut h = Sha256::new();
        h.update(b"FLURRY-META-RUNTIME-INVOKE-V1:");
        h.update(&[match tier {
            ExecutionTier::Tier0Declarative => 0u8,
            ExecutionTier::Tier1Sandbox => 1u8,
            ExecutionTier::Tier2TrustedHost => 2u8,
        }]);
        h.update(target_code_hash);
        h.update(&(input_flv1_bytes.len() as u64).to_le_bytes());
        h.update(input_flv1_bytes);
        h.update(policy_hash);
        Self(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.0 {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }
}

/// Process-wide deterministic early-cutoff cache for `meta.runtime.invoke`.
static GLOBAL_INVOKE_CACHE: OnceLock<Mutex<BTreeMap<InvokeCacheKey, Vec<u8>>>> = OnceLock::new();

fn cache_map() -> &'static Mutex<BTreeMap<InvokeCacheKey, Vec<u8>>> {
    GLOBAL_INVOKE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub fn invoke_cache_get(key: InvokeCacheKey) -> Option<Vec<u8>> {
    cache_map().lock().ok()?.get(&key).cloned()
}

pub fn invoke_cache_put(key: InvokeCacheKey, flv1_output: Vec<u8>) {
    if let Ok(mut guard) = cache_map().lock() {
        // Bound in-memory cache to 4096 entries to prevent unbounded growth.
        if guard.len() >= 4096 {
            guard.clear();
        }
        guard.insert(key, flv1_output);
    }
}

/// Captured output from a Tier 2 capability-gated host command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostCommandError {
    CapabilityDenied,
    InvalidArtifact,
    ProcessSpawnFailed(String),
    OutputTooLarge,
    TimeoutExceeded,
    IoError(String),
}

/// Compiler-enforced deterministic sandbox configuration governing Tier-2 host
/// command and external pipeline tool invocations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostSandboxConfig {
    /// When `true`, all Tier-2 host subprocesses are unconditionally denied.
    pub deny_host_commands: bool,
    /// Optional explicit allowlist of executable names/paths permitted for Tier-2 tools.
    /// `None` permits any program when the Flurry `HostInvocationPolicy` grants the required capability.
    pub allowed_programs: Option<Vec<String>>,
    /// Hard upper bound on captured stdout+stderr bytes regardless of Flurry policy.
    pub max_output_bytes_cap: usize,
    /// Hard upper bound on command wall-clock timeout (ms) regardless of Flurry policy.
    pub max_timeout_ms_cap: u64,
}

impl Default for HostSandboxConfig {
    fn default() -> Self {
        Self {
            deny_host_commands: false,
            allowed_programs: None,
            max_output_bytes_cap: 16 * 1024 * 1024,
            max_timeout_ms_cap: 120_000,
        }
    }
}

impl HostSandboxConfig {
    pub fn deny_all() -> Self {
        Self {
            deny_host_commands: true,
            ..Self::default()
        }
    }

    pub fn allow_only(programs: Vec<String>) -> Self {
        Self {
            deny_host_commands: false,
            allowed_programs: Some(programs),
            ..Self::default()
        }
    }
}

/// Execute an external host command under Proposal 0002 Tier 2 isolation:
/// - Enforces default-deny `HostInvokePolicy` (`required` capability must be granted).
/// - Clears inherited environment unless `HostCapabilityKind::Environment` is granted.
/// - Closes stdin (`Stdio::null()`), enforces `timeout_ms` and `max_output_bytes`.
pub fn run_host_command_sandboxed(
    program: &str,
    args: &[String],
    policy: &HostInvokePolicy,
    required: HostCapabilityKind,
) -> Result<HostCommandOutput, HostCommandError> {
    run_host_command_with_sandbox(
        program,
        args,
        policy,
        required,
        &HostSandboxConfig::default(),
        None,
    )
}

/// Execute an external host command under both Flurry's `HostInvokePolicy` and the
/// compiler's deterministic [`HostSandboxConfig`], optionally delivering `stdin_payload`
/// (e.g., frozen IIR S-expr for an external pipeline tool) to child stdin.
pub fn run_host_command_with_sandbox(
    program: &str,
    args: &[String],
    policy: &HostInvokePolicy,
    required: HostCapabilityKind,
    sandbox: &HostSandboxConfig,
    stdin_payload: Option<&[u8]>,
) -> Result<HostCommandOutput, HostCommandError> {
    if sandbox.deny_host_commands || !policy.permits(required) {
        return Err(HostCommandError::CapabilityDenied);
    }
    if program.is_empty() || program.contains('\0') || args.iter().any(|a| a.contains('\0')) {
        return Err(HostCommandError::InvalidArtifact);
    }
    if let Some(ref allowlist) = sandbox.allowed_programs
        && !allowlist.iter().any(|allowed| allowed == program)
    {
        return Err(HostCommandError::CapabilityDenied);
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !policy.permits(HostCapabilityKind::Environment) {
        cmd.env_clear();
        // Preserve minimal PATH only so standard system binaries resolve cleanly.
        if let Ok(path) = std::env::var("PATH") {
            cmd.env("PATH", path);
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| HostCommandError::ProcessSpawnFailed(e.to_string()))?;

    if let Some(payload) = stdin_payload
        && let Some(mut child_stdin) = child.stdin.take()
    {
        let data = payload.to_vec();
        let _ = std::thread::spawn(move || {
            let _ = child_stdin.write_all(&data);
        });
    }

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let max_bytes = policy.max_output_bytes.min(sandbox.max_output_bytes_cap);
    let eff_timeout_ms = policy.timeout_ms.min(sandbox.max_timeout_ms_cap).max(1);

    let stdout_thread = std::thread::spawn(move || read_bounded(stdout_pipe.take(), max_bytes));
    let stderr_thread = std::thread::spawn(move || read_bounded(stderr_pipe.take(), max_bytes));

    let deadline = Instant::now() + Duration::from_millis(eff_timeout_ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(HostCommandError::TimeoutExceeded);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(HostCommandError::IoError(e.to_string()));
            }
        }
    };

    let stdout_bytes = stdout_thread
        .join()
        .map_err(|_| HostCommandError::IoError("stdout reader panicked".into()))??;
    let stderr_bytes = stderr_thread
        .join()
        .map_err(|_| HostCommandError::IoError("stderr reader panicked".into()))??;

    if stdout_bytes.len().saturating_add(stderr_bytes.len()) > max_bytes {
        return Err(HostCommandError::OutputTooLarge);
    }

    Ok(HostCommandOutput {
        exit_code: status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
    })
}

fn read_bounded<R: Read>(pipe: Option<R>, max_bytes: usize) -> Result<Vec<u8>, HostCommandError> {
    let Some(mut reader) = pipe else {
        return Ok(Vec::new());
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| HostCommandError::IoError(e.to_string()))?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > max_bytes {
            return Err(HostCommandError::OutputTooLarge);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_deny_policy_rejects_host_command() {
        let policy = HostInvokePolicy::default();
        let err = run_host_command_sandboxed(
            "echo",
            &["hi".into()],
            &policy,
            HostCapabilityKind::Process,
        );
        assert_eq!(err, Err(HostCommandError::CapabilityDenied));
    }

    #[test]
    fn allowed_process_command_captures_stdout_and_enforces_limits() {
        let mut policy = HostInvokePolicy::default();
        policy.allowed.push(HostCapabilityKind::Process);
        let out = run_host_command_sandboxed(
            "echo",
            &["flurry-invoke".into()],
            &policy,
            HostCapabilityKind::Process,
        )
        .expect("echo should succeed");
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout.trim(), "flurry-invoke");

        // Enforce max_output_bytes limit
        let mut tiny_policy = policy.clone();
        tiny_policy.max_output_bytes = 4;
        let err = run_host_command_sandboxed(
            "echo",
            &["exceeds-four-bytes".into()],
            &tiny_policy,
            HostCapabilityKind::Process,
        );
        assert_eq!(err, Err(HostCommandError::OutputTooLarge));
    }

    #[test]
    fn cache_key_is_deterministic_and_sensitive_to_inputs() {
        let fn_hash = [1u8; 32];
        let pol_hash = HostInvokePolicy::default().policy_hash();
        let k1 = InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, b"abc", &pol_hash);
        let k2 = InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, b"abc", &pol_hash);
        let k3 = InvokeCacheKey::compute(ExecutionTier::Tier1Sandbox, &fn_hash, b"abd", &pol_hash);
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
    }

    #[test]
    fn sandbox_config_enforces_deny_all_allowlist_and_stdin_delivery() {
        let mut policy = HostInvokePolicy::default();
        policy.allowed.push(HostCapabilityKind::Process);

        let deny_cfg = HostSandboxConfig::deny_all();
        assert_eq!(
            run_host_command_with_sandbox(
                "echo",
                &["blocked".into()],
                &policy,
                HostCapabilityKind::Process,
                &deny_cfg,
                None,
            ),
            Err(HostCommandError::CapabilityDenied)
        );

        let allow_cat = HostSandboxConfig::allow_only(vec!["cat".into()]);
        assert_eq!(
            run_host_command_with_sandbox(
                "echo",
                &["blocked".into()],
                &policy,
                HostCapabilityKind::Process,
                &allow_cat,
                None,
            ),
            Err(HostCommandError::CapabilityDenied)
        );

        let out = run_host_command_with_sandbox(
            "cat",
            &[],
            &policy,
            HostCapabilityKind::Process,
            &allow_cat,
            Some(b"(iir-unit foo)"),
        )
        .expect("allowlisted cat should succeed");
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout, "(iir-unit foo)");

        // Null-byte injection must be rejected as InvalidArtifact.
        assert_eq!(
            run_host_command_with_sandbox(
                "cat\0evil",
                &[],
                &policy,
                HostCapabilityKind::Process,
                &HostSandboxConfig::default(),
                None,
            ),
            Err(HostCommandError::InvalidArtifact)
        );
    }
}
