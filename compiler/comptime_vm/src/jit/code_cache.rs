//! Strict W^X executable code memory allocator and bounded JIT [`CodeCache`]
//! (`03-body-ir-and-comptime.md` §三.5).
//!
//! Adapted from Nessa's zero-LLVM POSIX W^X `CodeCache`, upgraded to **2 MiB W^X slab arenas**:
//! - Pages are NEVER simultaneously writable and executable (`PROT_READ | PROT_WRITE` while
//!   unpublished in the active slab tail, then flipped once to `PROT_READ | PROT_EXEC` per
//!   function slice before publication — never flipped back to writable, so concurrent threads
//!   executing earlier functions in the same slab never race with `mprotect`).
//! - Contiguous `MAP_PRIVATE | MAP_ANONYMOUS` pages promoted sequentially from `RW -> RX` inside
//!   each 2 MiB slab are automatically merged by Linux into a single `r-xp` VMA, reducing VMA
//!   count from `O(num_fns)` to `O(code_bytes / 2 MiB)` (~1–9 VMAs for the 16 MiB budget).
//! - Unwritten page tail bytes are filled with `0xCC` (`INT3`) as a hardware trap guard.
//! - Hard byte cap (`DEFAULT_MAX_CODE_BYTES = 16 MiB`, overridable via
//!   `LUNA_COMPTIME_JIT_MAX_MB`) returns [`JitError::CodeCacheFull`] so the VM falls back
//!   gracefully to Tier-1 bytecode without ever failing compilation or OOMing.

use std::fmt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Default maximum executable memory reserved by the comptime JIT (`16 MiB`).
pub const DEFAULT_MAX_CODE_BYTES: usize = 16 * 1024 * 1024;

/// Default W^X slab arena size (`2 MiB`, holding up to 512 4 KiB function pages per VMA).
pub const DEFAULT_SLAB_BYTES: usize = 2 * 1024 * 1024;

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

/// Shared OS virtual memory slab backing one or more [`ExecutableBuffer`]s.
///
/// Unmapped automatically when the last [`ExecutableBuffer`] referencing it (and [`CodeCache`]'s
/// active-slab handle) drops.
struct CodeSlab {
    base: NonNull<u8>,
    len: usize,
}

// SAFETY: Published page slices inside `CodeSlab` are immutable `RX` memory; unpublished tail
// pages are exclusively mutated under `CodeCache::active_slab`'s mutex before publication.
unsafe impl Send for CodeSlab {}

unsafe impl Sync for CodeSlab {}

impl Drop for CodeSlab {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.len` came directly from `platform::map_rw_slab`.
        unsafe {
            platform::unmap_slab(self.base, self.len);
        }
    }
}

/// Page-aligned read-execute machine code allocation owned by one compiled `ComptimeBc` function.
///
/// Enforces strict W^X: writable during construction only, flipped once to `RX` before returning,
/// and releasing its shared [`CodeSlab`] reference on `Drop`.
pub struct ExecutableBuffer {
    _slab: Arc<CodeSlab>,
    ptr: NonNull<u8>,
    mapped_len: usize,
    code_len: usize,
}

// SAFETY: Once constructed, `ExecutableBuffer` points to immutable `PROT_READ | PROT_EXEC` memory
// kept alive by `_slab`.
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
    /// Allocate a standalone page-aligned RW slab, copy `code` (padding tail with `0xCC`), and
    /// flip to RX.
    pub fn from_code(code: &[u8]) -> Result<Self, JitError> {
        if code.is_empty() {
            return Err(JitError::EmptyCode);
        }
        let mapped_len = round_up(code.len(), platform::page_size());
        let slab = Arc::new(platform::map_rw_slab(mapped_len)?);
        let ptr = slab.base;
        platform::commit_rx_slice(ptr, code, mapped_len)?;
        Ok(Self {
            _slab: slab,
            ptr,
            mapped_len,
            code_len: code.len(),
        })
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

struct ActiveSlab {
    slab: Arc<CodeSlab>,
    offset: usize,
}

/// Bounded executable memory budget & 2 MiB W^X slab manager shared across an `Fcu`'s
/// `ComptimeServices`.
pub struct CodeCache {
    max_bytes: usize,
    used_bytes: AtomicUsize,
    allocations: AtomicUsize,
    slabs_allocated: AtomicUsize,
    active_slab: Mutex<Option<ActiveSlab>>,
}

impl fmt::Debug for CodeCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeCache")
            .field("max_bytes", &self.max_bytes)
            .field("used_bytes", &self.used_bytes())
            .field("allocations", &self.allocations())
            .field("slabs_allocated", &self.slab_count())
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
            slabs_allocated: AtomicUsize::new(0),
            active_slab: Mutex::new(None),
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

    #[inline]
    pub fn slab_count(&self) -> usize {
        self.slabs_allocated.load(Ordering::Relaxed)
    }

    /// Reserve page-aligned space in the cache budget and materialize `code` as RX memory inside
    /// the active 2 MiB W^X slab arena.
    pub fn allocate(&self, code: &[u8]) -> Result<ExecutableBuffer, JitError> {
        if code.is_empty() {
            return Err(JitError::EmptyCode);
        }
        let page = platform::page_size();
        let needed = round_up(code.len(), page);

        let mut guard = self
            .active_slab
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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

        let need_new_slab = match guard.as_ref() {
            Some(active) => active.slab.len.saturating_sub(active.offset) < needed,
            None => true,
        };
        if need_new_slab {
            let remaining_budget = self.max_bytes - cur;
            let remaining_pages = remaining_budget & !(page.saturating_sub(1));
            let slab_len = DEFAULT_SLAB_BYTES.min(remaining_pages).max(needed);
            let slab = Arc::new(platform::map_rw_slab(slab_len)?);
            self.slabs_allocated.fetch_add(1, Ordering::Relaxed);
            *guard = Some(ActiveSlab { slab, offset: 0 });
        }

        let active = guard.as_mut().expect("active slab initialized above");
        let slice_offset = active.offset;
        // SAFETY: `slice_offset + needed <= active.slab.len`, and `[slice_offset .. +needed]`
        // is unpublished RW tail memory exclusively owned under `self.active_slab`.
        let slice_ptr =
            unsafe { NonNull::new_unchecked(active.slab.base.as_ptr().add(slice_offset)) };
        if let Err(err) = platform::commit_rx_slice(slice_ptr, code, needed) {
            *guard = None;
            return Err(err);
        }

        active.offset += needed;
        let slab_ref = Arc::clone(&active.slab);
        if active.offset == active.slab.len {
            *guard = None;
        }

        self.used_bytes.store(next, Ordering::Release);
        self.allocations.fetch_add(1, Ordering::Relaxed);
        Ok(ExecutableBuffer {
            _slab: slab_ref,
            ptr: slice_ptr,
            mapped_len: needed,
            code_len: code.len(),
        })
    }
}

#[inline]
fn round_up(size: usize, align: usize) -> usize {
    let mask = align.saturating_sub(1);
    (size.saturating_add(mask)) & !mask
}

#[cfg(unix)]
mod platform {
    use super::{CodeSlab, JitError};
    use std::ptr::NonNull;

    pub(super) fn page_size() -> usize {
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a standard POSIX query with no memory safety hazards.
        let sz = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if sz <= 0 { 4096 } else { sz as usize }
    }

    pub(super) fn map_rw_slab(len: usize) -> Result<CodeSlab, JitError> {
        // SAFETY: anonymous private RW mapping; never executable while writable.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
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

        let base = NonNull::new(raw.cast::<u8>())
            .ok_or_else(|| JitError::AllocationFailed("mmap returned null pointer".to_string()))?;
        Ok(CodeSlab { base, len })
    }

    pub(super) fn commit_rx_slice(
        ptr: NonNull<u8>,
        code: &[u8],
        mapped_len: usize,
    ) -> Result<(), JitError> {
        // SAFETY: `[ptr .. ptr + mapped_len]` is exclusively owned, page-aligned RW memory.
        unsafe {
            std::ptr::write_bytes(ptr.as_ptr(), 0xCC, mapped_len);
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.as_ptr(), code.len());
            if libc::mprotect(
                ptr.as_ptr().cast(),
                mapped_len,
                libc::PROT_READ | libc::PROT_EXEC,
            ) != 0
            {
                return Err(JitError::ProtectFailed(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
        }
        Ok(())
    }

    pub(super) unsafe fn unmap_slab(base: NonNull<u8>, len: usize) {
        // SAFETY: caller guarantees `base` and `len` came from `map_rw_slab`.
        unsafe {
            let _ = libc::munmap(base.as_ptr().cast(), len);
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{CodeSlab, JitError};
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

    pub(super) fn map_rw_slab(len: usize) -> Result<CodeSlab, JitError> {
        let raw = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        let base = NonNull::new(raw.cast::<u8>()).ok_or_else(|| {
            JitError::AllocationFailed(std::io::Error::last_os_error().to_string())
        })?;
        Ok(CodeSlab { base, len })
    }

    pub(super) fn commit_rx_slice(
        ptr: NonNull<u8>,
        code: &[u8],
        mapped_len: usize,
    ) -> Result<(), JitError> {
        unsafe {
            std::ptr::write_bytes(ptr.as_ptr(), 0xCC, mapped_len);
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.as_ptr(), code.len());
            let mut old_protect: u32 = 0;
            if VirtualProtect(
                ptr.as_ptr().cast(),
                mapped_len,
                PAGE_EXECUTE_READ,
                &mut old_protect,
            ) == 0
            {
                return Err(JitError::ProtectFailed(
                    std::io::Error::last_os_error().to_string(),
                ));
            }
            let _ = FlushInstructionCache(GetCurrentProcess(), ptr.as_ptr().cast(), code.len());
        }
        Ok(())
    }

    pub(super) unsafe fn unmap_slab(base: NonNull<u8>, _len: usize) {
        unsafe {
            let _ = VirtualFree(base.as_ptr().cast(), 0, MEM_RELEASE);
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::{CodeSlab, JitError};
    use std::ptr::NonNull;

    pub(super) fn page_size() -> usize {
        4096
    }

    pub(super) fn map_rw_slab(_len: usize) -> Result<CodeSlab, JitError> {
        Err(JitError::UnsupportedPlatform)
    }

    pub(super) fn commit_rx_slice(
        _ptr: NonNull<u8>,
        _code: &[u8],
        _mapped_len: usize,
    ) -> Result<(), JitError> {
        Err(JitError::UnsupportedPlatform)
    }

    pub(super) unsafe fn unmap_slab(_base: NonNull<u8>, _len: usize) {}
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    fn find_maps_vma(maps: &str, addr: usize) -> Option<(&str, usize, usize)> {
        maps.lines().find_map(|line| {
            let (range, _) = line.split_once(' ')?;
            let (s, e) = range.split_once('-')?;
            let start = usize::from_str_radix(s, 16).ok()?;
            let end = usize::from_str_radix(e, 16).ok()?;
            (addr >= start && addr < end).then_some((line, start, end))
        })
    }

    #[test]
    fn executable_buffer_strict_wx_rx_mapping_and_budget() {
        // `mov eax, 42; ret`
        let code: [u8; 6] = [0xB8, 42, 0, 0, 0, 0xC3];
        let cache = CodeCache::new(4096);
        let buf = cache.allocate(&code).unwrap();
        assert_eq!(cache.allocations(), 1);
        assert_eq!(cache.slab_count(), 1);
        assert!(cache.used_bytes() >= 4096);

        // Verify strict `r-xp` (NOT `rwxp`!) in `/proc/self/maps`.
        let addr = buf.as_ptr() as usize;
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let (line, _, _) =
            find_maps_vma(&maps, addr).expect("JIT buffer must appear in /proc/self/maps");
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

    #[test]
    fn many_jit_functions_share_single_2mib_slab_vma() {
        let cache = CodeCache::new(DEFAULT_MAX_CODE_BYTES);
        let mut buffers = Vec::with_capacity(256);
        for i in 0u32..256 {
            let imm = i.to_le_bytes();
            // `mov eax, i; ret`
            let code: [u8; 6] = [0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3];
            buffers.push(cache.allocate(&code).unwrap());
        }
        assert_eq!(cache.allocations(), 256);
        assert_eq!(
            cache.slab_count(),
            1,
            "256 small JIT functions must fit in a single 2 MiB slab"
        );

        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let mut distinct_rx_vmas = std::collections::BTreeSet::new();
        for (i, buf) in buffers.iter().enumerate() {
            let (line, start, end) = find_maps_vma(&maps, buf.as_ptr() as usize)
                .expect("slab JIT buffer must appear in /proc/self/maps");
            assert!(
                line.contains("r-xp"),
                "expected strict W^X r-xp for fn {i}, got: {line}"
            );
            assert!(!line.contains("rwx"), "W^X violated for fn {i}: {line}");
            distinct_rx_vmas.insert((start, end));

            // SAFETY: `code` is valid SysV64 `extern "sysv64" fn() -> u32`.
            let f: unsafe extern "sysv64" fn() -> u32 =
                unsafe { std::mem::transmute(buf.as_ptr()) };
            assert_eq!(unsafe { f() }, i as u32);
        }
        assert_eq!(
            distinct_rx_vmas.len(),
            1,
            "all 256 JIT functions should share 1 merged r-xp VMA, got {distinct_rx_vmas:?}"
        );
    }
}
