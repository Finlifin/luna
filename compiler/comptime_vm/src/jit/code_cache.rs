//! Strict W^X executable code memory allocator and bounded JIT [`CodeCache`]
//! (`03-body-ir-and-comptime.md` §三.5).
//!
//! Adapted from Nessa's zero-LLVM POSIX W^X `CodeCache`:
//! - Pages are NEVER simultaneously writable and executable (`PROT_READ | PROT_WRITE` during
//!   emission, then flipped once to `PROT_READ | PROT_EXEC` before publication).
//! - Unwritten page tail bytes are filled with `0xCC` (`INT3`) as a hardware trap guard.
//! - Hard byte cap (`DEFAULT_MAX_CODE_BYTES = 16 MiB`, overridable via
//!   `LUNA_COMPTIME_JIT_MAX_MB`) returns [`JitError::CodeCacheFull`] so the VM falls back
//!   gracefully to Tier-1 bytecode without ever failing compilation or OOMing.

use std::fmt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Default maximum executable memory reserved by the comptime JIT (`16 MiB`).
pub const DEFAULT_MAX_CODE_BYTES: usize = 16 * 1024 * 1024;

/// Read `LUNA_COMPTIME_JIT_MAX_MB` from the environment, falling back to `DEFAULT_MAX_CODE_BYTES`.
pub fn default_max_code_bytes_from_env() -> usize {
    std::env::var("LUNA_COMPTIME_JIT_MAX_MB")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|mb| mb.saturating_mul(1024 * 1024))
        .unwrap_or(DEFAULT_MAX_CODE_BYTES)
}

/// Errors returned by W^X allocation or native compilation (all non-fatal: VM falls back to Tier 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitError {
    UnsupportedPlatform,
    EmptyCode,
    AllocationFailed(String),
    ProtectFailed(String),
    CodeCacheFull {
        requested: usize,
        used: usize,
        limit: usize,
    },
    UnsupportedBytecode(&'static str),
}

impl fmt::Display for JitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => write!(f, "comptime JIT unsupported on this platform"),
            Self::EmptyCode => write!(f, "cannot allocate empty JIT code buffer"),
            Self::AllocationFailed(msg) => {
                write!(f, "JIT executable memory allocation failed: {msg}")
            }
            Self::ProtectFailed(msg) => write!(f, "JIT W^X mprotect transition failed: {msg}"),
            Self::CodeCacheFull {
                requested,
                used,
                limit,
            } => write!(
                f,
                "JIT code cache full (requested={requested} B, used={used} B, limit={limit} B)"
            ),
            Self::UnsupportedBytecode(reason) => write!(f, "JIT skipped bytecode: {reason}"),
        }
    }
}

impl std::error::Error for JitError {}

/// Page-aligned read-execute machine code allocation owned by one compiled `ComptimeBc` function.
///
/// Enforces strict W^X: writable during construction only, flipped to `RX` before returning,
/// and unmapped on `Drop`.
pub struct ExecutableBuffer {
    ptr: NonNull<u8>,
    mapped_len: usize,
    code_len: usize,
}

// SAFETY: Once constructed, `ExecutableBuffer` is immutable `PROT_READ | PROT_EXEC` memory.
unsafe impl Send for ExecutableBuffer {}

unsafe impl Sync for ExecutableBuffer {}

impl fmt::Debug for ExecutableBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecutableBuffer")
            .field("ptr", &self.ptr)
            .field("mapped_len", &self.mapped_len)
            .field("code_len", &self.code_len)
            .finish()
    }
}

impl ExecutableBuffer {
    /// Allocate page-aligned RW memory, copy `code` (padding tail with `0xCC`), and flip to RX.
    pub fn from_code(code: &[u8]) -> Result<Self, JitError> {
        if code.is_empty() {
            return Err(JitError::EmptyCode);
        }
        platform::allocate_rx(code)
    }

    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    #[inline]
    pub fn code_len(&self) -> usize {
        self.code_len
    }

    #[inline]
    pub fn mapped_len(&self) -> usize {
        self.mapped_len
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: `[ptr .. ptr + code_len]` is readable RX memory for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.code_len) }
    }
}

impl Drop for ExecutableBuffer {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.mapped_len` came directly from `platform::allocate_rx`.
        unsafe {
            platform::free_rx(self.ptr, self.mapped_len);
        }
    }
}

/// Bounded executable memory budget manager shared across an `Fcu`'s `ComptimeServices`.
pub struct CodeCache {
    max_bytes: usize,
    used_bytes: AtomicUsize,
    allocations: AtomicUsize,
}

impl fmt::Debug for CodeCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeCache")
            .field("max_bytes", &self.max_bytes)
            .field("used_bytes", &self.used_bytes())
            .field("allocations", &self.allocations())
            .finish()
    }
}

impl Default for CodeCache {
    fn default() -> Self {
        Self::new(default_max_code_bytes_from_env())
    }
}

impl CodeCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: AtomicUsize::new(0),
            allocations: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    #[inline]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn allocations(&self) -> usize {
        self.allocations.load(Ordering::Relaxed)
    }

    /// Reserve page-aligned space in the cache budget and materialize `code` as RX memory.
    pub fn allocate(&self, code: &[u8]) -> Result<ExecutableBuffer, JitError> {
        if code.is_empty() {
            return Err(JitError::EmptyCode);
        }
        let page = platform::page_size();
        let needed = round_up(code.len(), page);

        loop {
            let cur = self.used_bytes.load(Ordering::Relaxed);
            let next = cur.checked_add(needed).ok_or(JitError::CodeCacheFull {
                requested: needed,
                used: cur,
                limit: self.max_bytes,
            })?;
            if next > self.max_bytes {
                return Err(JitError::CodeCacheFull {
                    requested: needed,
                    used: cur,
                    limit: self.max_bytes,
                });
            }
            if self
                .used_bytes
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }

        match ExecutableBuffer::from_code(code) {
            Ok(buf) => {
                self.allocations.fetch_add(1, Ordering::Relaxed);
                Ok(buf)
            }
            Err(err) => {
                self.used_bytes.fetch_sub(needed, Ordering::AcqRel);
                Err(err)
            }
        }
    }
}

#[inline]
fn round_up(size: usize, align: usize) -> usize {
    let mask = align.saturating_sub(1);
    (size.saturating_add(mask)) & !mask
}

#[cfg(unix)]
mod platform {
    use super::{ExecutableBuffer, JitError, round_up};
    use std::ptr::NonNull;

    pub(super) fn page_size() -> usize {
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a standard POSIX query with no memory safety hazards.
        let sz = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if sz <= 0 { 4096 } else { sz as usize }
    }

    pub(super) fn allocate_rx(code: &[u8]) -> Result<ExecutableBuffer, JitError> {
        let page = page_size();
        let mapped_len = round_up(code.len(), page);

        // SAFETY: anonymous private RW mapping; never executable while writable.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                mapped_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            return Err(JitError::AllocationFailed(
                std::io::Error::last_os_error().to_string(),
            ));
        }

        let ptr = NonNull::new(raw.cast::<u8>())
            .ok_or_else(|| JitError::AllocationFailed("mmap returned null pointer".to_string()))?;

        // SAFETY: `[ptr .. ptr + mapped_len]` is exclusively owned RW memory.
        unsafe {
            std::ptr::write_bytes(ptr.as_ptr(), 0xCC, mapped_len);
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.as_ptr(), code.len());
            if libc::mprotect(raw, mapped_len, libc::PROT_READ | libc::PROT_EXEC) != 0 {
                let err = std::io::Error::last_os_error().to_string();
                let _ = libc::munmap(raw, mapped_len);
                return Err(JitError::ProtectFailed(err));
            }
        }

        Ok(ExecutableBuffer {
            ptr,
            mapped_len,
            code_len: code.len(),
        })
    }

    pub(super) unsafe fn free_rx(ptr: NonNull<u8>, mapped_len: usize) {
        // SAFETY: caller guarantees `ptr` and `mapped_len` came from `allocate_rx`.
        unsafe {
            let _ = libc::munmap(ptr.as_ptr().cast(), mapped_len);
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{ExecutableBuffer, JitError, round_up};
    use std::ptr::NonNull;

    const MEM_COMMIT: u32 = 0x1000;

    const MEM_RESERVE: u32 = 0x2000;

    const MEM_RELEASE: u32 = 0x8000;

    const PAGE_READWRITE: u32 = 0x04;

    const PAGE_EXECUTE_READ: u32 = 0x20;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            lp_address: *mut std::ffi::c_void,
            dw_size: usize,
            fl_allocation_type: u32,
            fl_protect: u32,
        ) -> *mut std::ffi::c_void;

        fn VirtualProtect(
            lp_address: *mut std::ffi::c_void,
            dw_size: usize,
            fl_new_protect: u32,
            lpfl_old_protect: *mut u32,
        ) -> i32;

        fn VirtualFree(lp_address: *mut std::ffi::c_void, dw_size: usize, dw_free_type: u32)
        -> i32;

        fn GetCurrentProcess() -> *mut std::ffi::c_void;

        fn FlushInstructionCache(
            h_process: *mut std::ffi::c_void,
            lp_base_address: *const std::ffi::c_void,
            dw_size: usize,
        ) -> i32;
    }

    pub(super) fn page_size() -> usize {
        4096
    }

    pub(super) fn allocate_rx(code: &[u8]) -> Result<ExecutableBuffer, JitError> {
        let mapped_len = round_up(code.len(), page_size());
        let raw = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                mapped_len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or_else(|| {
            JitError::AllocationFailed(std::io::Error::last_os_error().to_string())
        })?;
        unsafe {
            std::ptr::write_bytes(ptr.as_ptr(), 0xCC, mapped_len);
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.as_ptr(), code.len());
            let mut old_protect: u32 = 0;
            if VirtualProtect(raw, mapped_len, PAGE_EXECUTE_READ, &mut old_protect) == 0 {
                let err = std::io::Error::last_os_error().to_string();
                let _ = VirtualFree(raw, 0, MEM_RELEASE);
                return Err(JitError::ProtectFailed(err));
            }
            let _ = FlushInstructionCache(GetCurrentProcess(), raw, code.len());
        }
        Ok(ExecutableBuffer {
            ptr,
            mapped_len,
            code_len: code.len(),
        })
    }

    pub(super) unsafe fn free_rx(ptr: NonNull<u8>, _mapped_len: usize) {
        unsafe {
            let _ = VirtualFree(ptr.as_ptr().cast(), 0, MEM_RELEASE);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::{ExecutableBuffer, JitError};
    use std::ptr::NonNull;

    pub(super) fn page_size() -> usize {
        4096
    }

    pub(super) fn allocate_rx(_code: &[u8]) -> Result<ExecutableBuffer, JitError> {
        Err(JitError::UnsupportedPlatform)
    }

    pub(super) unsafe fn free_rx(_ptr: NonNull<u8>, _mapped_len: usize) {}
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn executable_buffer_strict_wx_rx_mapping_and_budget() {
        // `mov eax, 42; ret`
        let code: [u8; 6] = [0xB8, 42, 0, 0, 0, 0xC3];
        let cache = CodeCache::new(4096);
        let buf = cache.allocate(&code).unwrap();
        assert_eq!(cache.allocations(), 1);
        assert!(cache.used_bytes() >= 4096);

        // Verify strict `r-xp` (NOT `rwxp`!) in `/proc/self/maps`.
        let addr = buf.as_ptr() as usize;
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let line = maps
            .lines()
            .find(|l| {
                let Some((range, _)) = l.split_once(' ') else {
                    return false;
                };
                let Some((s, e)) = range.split_once('-') else {
                    return false;
                };
                let Ok(start) = usize::from_str_radix(s, 16) else {
                    return false;
                };
                let Ok(end) = usize::from_str_radix(e, 16) else {
                    return false;
                };
                addr >= start && addr < end
            })
            .expect("JIT buffer must appear in /proc/self/maps");
        assert!(
            line.contains("r-xp"),
            "expected strict W^X r-xp, got: {line}"
        );
        assert!(!line.contains("rwx"), "W^X violated: {line}");

        // SAFETY: `code` is valid SysV64 `extern "sysv64" fn() -> u32`.
        let f: unsafe extern "sysv64" fn() -> u32 = unsafe { std::mem::transmute(buf.as_ptr()) };
        assert_eq!(unsafe { f() }, 42);

        // Second allocation exceeds 4096-byte budget and returns `CodeCacheFull`.
        let err = cache.allocate(&code).unwrap_err();
        assert!(matches!(err, JitError::CodeCacheFull { .. }));
    }
}
