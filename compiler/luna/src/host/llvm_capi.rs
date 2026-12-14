//! Dynamically loaded in-process LLVM-C backend.
//!
//! Loads `libLLVM` at runtime via POSIX `dlopen`/`dlsym` on Unix and Win32
//! `LoadLibraryW`/`GetProcAddress` on Windows without adding any Cargo
//! dependencies, eliminating `llvm-as` / `opt` / `llc` subprocess overhead
//! while keeping 100% behavioral parity with the CLI toolchain path.

use super::{ArtifactKind, OptimizationLevel, TargetLayout, validate_artifact_bytes};

#[cfg(any(unix, windows))]
pub(crate) fn init_llvm_cli_opts_once(
    parse_cli_opts: unsafe extern "C" fn(
        std::ffi::c_int,
        *const *const std::ffi::c_char,
        *const std::ffi::c_char,
    ),
) {
    static CLI_OPTS_ONCE: std::sync::Once = std::sync::Once::new();
    CLI_OPTS_ONCE.call_once(|| {
        let argv = [c"luna".as_ptr(), c"-fast-isel=0".as_ptr()];
        unsafe {
            parse_cli_opts(
                argv.len() as std::ffi::c_int,
                argv.as_ptr(),
                std::ptr::null(),
            )
        };
    });
}

#[cfg(any(unix, windows))]
pub(crate) fn with_llvm_target_init_lock<R>(f: impl FnOnce() -> R) -> R {
    static INIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

#[cfg(any(unix, windows))]
mod imp {
    use super::*;
    use fcu_iir::FxHashMap;
    use std::ffi::{CStr, CString, c_char, c_int, c_longlong, c_uint, c_void};
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;
    use std::sync::{Mutex, OnceLock, RwLock};

    #[cfg(unix)]
    mod dynlib {
        use std::ffi::{CStr, CString, c_char, c_int, c_void};
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;
        use std::ptr::null_mut;

        #[cfg(target_os = "macos")]
        const RTLD_NOW_LOCAL: c_int = 0x2 | 0x4; // RTLD_NOW | RTLD_LOCAL

        #[cfg(not(target_os = "macos"))]
        const RTLD_NOW_LOCAL: c_int = 0x2; // RTLD_NOW (0x2) | RTLD_LOCAL (0x0)

        #[cfg_attr(target_os = "linux", link(name = "dl"))]
        unsafe extern "C" {
            fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;

            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;

            fn dlclose(handle: *mut c_void) -> c_int;
        }

        pub(super) fn open_library(path: &Path) -> *mut c_void {
            let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
                return null_mut();
            };
            unsafe { dlopen(c_path.as_ptr(), RTLD_NOW_LOCAL) }
        }

        pub(super) unsafe fn lookup_symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
            unsafe { dlsym(handle, name.as_ptr()) }
        }

        pub(super) unsafe fn close_library(handle: *mut c_void) {
            unsafe {
                dlclose(handle);
            }
        }
    }

    #[cfg(windows)]
    mod dynlib {
        use std::ffi::{CStr, c_char, c_int, c_void};
        use std::os::windows::ffi::OsStrExt;
        use std::path::Path;
        use std::ptr::null_mut;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;

            fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;

            fn FreeLibrary(h_lib_module: *mut c_void) -> c_int;
        }

        pub(super) fn open_library(path: &Path) -> *mut c_void {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            if wide.contains(&0) {
                return null_mut();
            }
            wide.push(0);
            unsafe { LoadLibraryW(wide.as_ptr()) }
        }

        pub(super) unsafe fn lookup_symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
            unsafe { GetProcAddress(handle, name.as_ptr()) }
        }

        pub(super) unsafe fn close_library(handle: *mut c_void) {
            unsafe {
                FreeLibrary(handle);
            }
        }
    }

    #[repr(C)]
    struct LLVMOpaqueContext {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueModule {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueMemoryBuffer {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueTargetMachine {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueTarget {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueTargetData {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaquePassBuilderOptions {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueError {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueNamedMDNode {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueValue {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct LLVMOpaqueType {
        _private: [u8; 0],
    }

    type LLVMBool = c_int;

    type LLVMContextRef = *mut LLVMOpaqueContext;

    type LLVMModuleRef = *mut LLVMOpaqueModule;

    type LLVMMemoryBufferRef = *mut LLVMOpaqueMemoryBuffer;

    type LLVMTargetMachineRef = *mut LLVMOpaqueTargetMachine;

    type LLVMTargetRef = *mut LLVMOpaqueTarget;

    type LLVMTargetDataRef = *mut LLVMOpaqueTargetData;

    type LLVMPassBuilderOptionsRef = *mut LLVMOpaquePassBuilderOptions;

    type LLVMErrorRef = *mut LLVMOpaqueError;

    type LLVMNamedMDNodeRef = *mut LLVMOpaqueNamedMDNode;

    type LLVMValueRef = *mut LLVMOpaqueValue;

    type LLVMTypeRef = *mut LLVMOpaqueType;

    const LLVM_CODEGEN_LEVEL_NONE: c_int = 0;

    const LLVM_CODEGEN_LEVEL_LESS: c_int = 1;

    const LLVM_CODEGEN_LEVEL_DEFAULT: c_int = 2;

    const LLVM_CODEGEN_LEVEL_AGGRESSIVE: c_int = 3;

    const LLVM_RELOC_DEFAULT: c_int = 0;

    const LLVM_RELOC_PIC: c_int = 2;

    const LLVM_CODE_MODEL_DEFAULT: c_int = 0;

    const LLVM_ASSEMBLY_FILE: c_int = 0;

    const LLVM_OBJECT_FILE: c_int = 1;

    const LLVM_VERIFIER_RETURN_STATUS: c_int = 2;

    const LLVM_INTEGER_TYPE_KIND: c_int = 8;

    struct Symbols {
        context_create: unsafe extern "C" fn() -> LLVMContextRef,
        context_dispose: unsafe extern "C" fn(LLVMContextRef),
        dispose_message: unsafe extern "C" fn(*mut c_char),
        is_multithreaded: unsafe extern "C" fn() -> LLVMBool,

        create_memory_buffer_copy:
            unsafe extern "C" fn(*const c_char, usize, *const c_char) -> LLVMMemoryBufferRef,
        get_buffer_start: unsafe extern "C" fn(LLVMMemoryBufferRef) -> *const c_char,
        get_buffer_size: unsafe extern "C" fn(LLVMMemoryBufferRef) -> usize,
        dispose_memory_buffer: unsafe extern "C" fn(LLVMMemoryBufferRef),

        parse_ir_in_context: unsafe extern "C" fn(
            LLVMContextRef,
            LLVMMemoryBufferRef,
            *mut LLVMModuleRef,
            *mut *mut c_char,
        ) -> LLVMBool,
        dispose_module: unsafe extern "C" fn(LLVMModuleRef),
        verify_module: unsafe extern "C" fn(LLVMModuleRef, c_int, *mut *mut c_char) -> LLVMBool,
        print_module_to_string: unsafe extern "C" fn(LLVMModuleRef) -> *mut c_char,
        write_bitcode_to_memory_buffer: unsafe extern "C" fn(LLVMModuleRef) -> LLVMMemoryBufferRef,

        get_target: unsafe extern "C" fn(LLVMModuleRef) -> *const c_char,
        set_target: unsafe extern "C" fn(LLVMModuleRef, *const c_char),
        get_data_layout_str: unsafe extern "C" fn(LLVMModuleRef) -> *const c_char,
        set_data_layout: unsafe extern "C" fn(LLVMModuleRef, *const c_char),

        get_named_metadata:
            unsafe extern "C" fn(LLVMModuleRef, *const c_char, usize) -> LLVMNamedMDNodeRef,
        get_named_metadata_num_operands:
            unsafe extern "C" fn(LLVMModuleRef, *const c_char) -> c_uint,
        get_named_metadata_operands:
            unsafe extern "C" fn(LLVMModuleRef, *const c_char, *mut LLVMValueRef),
        is_a_md_node: unsafe extern "C" fn(LLVMValueRef) -> LLVMValueRef,
        get_md_node_num_operands: unsafe extern "C" fn(LLVMValueRef) -> c_uint,
        get_md_node_operands: unsafe extern "C" fn(LLVMValueRef, *mut LLVMValueRef),
        is_a_constant_int: unsafe extern "C" fn(LLVMValueRef) -> LLVMValueRef,
        type_of: unsafe extern "C" fn(LLVMValueRef) -> LLVMTypeRef,
        get_type_kind: unsafe extern "C" fn(LLVMTypeRef) -> c_int,
        get_int_type_width: unsafe extern "C" fn(LLVMTypeRef) -> c_uint,
        const_int_get_sext_value: unsafe extern "C" fn(LLVMValueRef) -> c_longlong,

        get_default_target_triple: unsafe extern "C" fn() -> *mut c_char,
        get_host_cpu_name: Option<unsafe extern "C" fn() -> *mut c_char>,
        get_host_cpu_features: Option<unsafe extern "C" fn() -> *mut c_char>,
        normalize_target_triple: unsafe extern "C" fn(*const c_char) -> *mut c_char,
        get_target_from_triple:
            unsafe extern "C" fn(*const c_char, *mut LLVMTargetRef, *mut *mut c_char) -> LLVMBool,
        create_target_machine: unsafe extern "C" fn(
            LLVMTargetRef,
            *const c_char,
            *const c_char,
            *const c_char,
            c_int,
            c_int,
            c_int,
        ) -> LLVMTargetMachineRef,
        dispose_target_machine: unsafe extern "C" fn(LLVMTargetMachineRef),
        set_target_machine_fast_isel: unsafe extern "C" fn(LLVMTargetMachineRef, LLVMBool),
        create_target_data_layout: unsafe extern "C" fn(LLVMTargetMachineRef) -> LLVMTargetDataRef,
        dispose_target_data: unsafe extern "C" fn(LLVMTargetDataRef),
        copy_string_rep_of_target_data: unsafe extern "C" fn(LLVMTargetDataRef) -> *mut c_char,
        pointer_size: unsafe extern "C" fn(LLVMTargetDataRef) -> c_uint,
        target_machine_emit_to_memory_buffer: unsafe extern "C" fn(
            LLVMTargetMachineRef,
            LLVMModuleRef,
            c_int,
            *mut *mut c_char,
            *mut LLVMMemoryBufferRef,
        ) -> LLVMBool,

        create_pass_builder_options: unsafe extern "C" fn() -> LLVMPassBuilderOptionsRef,
        pass_builder_options_set_verify_each:
            unsafe extern "C" fn(LLVMPassBuilderOptionsRef, LLVMBool),
        dispose_pass_builder_options: unsafe extern "C" fn(LLVMPassBuilderOptionsRef),
        run_passes: unsafe extern "C" fn(
            LLVMModuleRef,
            *const c_char,
            LLVMTargetMachineRef,
            LLVMPassBuilderOptionsRef,
        ) -> LLVMErrorRef,
        get_error_message: unsafe extern "C" fn(LLVMErrorRef) -> *mut c_char,
        dispose_error_message: unsafe extern "C" fn(*mut c_char),
    }

    pub(crate) struct LlvmCapi {
        lib_path: PathBuf,
        sym: Symbols,
        /// Only populated if the loaded `libLLVM` was built single-threaded.
        single_thread_lock: Option<Mutex<()>>,
        /// Cached `(requested_triple) -> TargetLayout` for this `libLLVM` instance.
        layout_cache: RwLock<FxHashMap<String, TargetLayout>>,
    }

    // SAFETY: All function pointers reside in a permanently loaded shared library
    // whose target registry was initialized once before publication. Each call
    // creates an independent LLVMContext/LLVMModule/LLVMTargetMachine, and a
    // mutex serializes calls if `LLVMIsMultithreaded() == 0`.
    unsafe impl Send for LlvmCapi {}

    unsafe impl Sync for LlvmCapi {}

    unsafe fn resolve_symbol<T>(handle: *mut c_void, name: &CStr) -> Option<T> {
        let ptr = unsafe { dynlib::lookup_symbol(handle, name) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Both POSIX `dlsym` and Win32 `GetProcAddress` return a pointer-sized
        // symbol address compatible with `extern "C" fn` pointers.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }

    const KNOWN_TARGETS: &[&str] = &[
        "AArch64",
        "AMDGPU",
        "ARC",
        "ARM",
        "AVR",
        "BPF",
        "CSKY",
        "DirectX",
        "Hexagon",
        "Lanai",
        "LoongArch",
        "M68k",
        "Mips",
        "MSP430",
        "NVPTX",
        "PowerPC",
        "RISCV",
        "Sparc",
        "SPIRV",
        "SystemZ",
        "VE",
        "WebAssembly",
        "X86",
        "XCore",
        "Xtensa",
    ];

    fn initialize_all_targets(handle: *mut c_void) -> bool {
        let mut initialized_any_target_info = false;
        for target in KNOWN_TARGETS {
            for suffix in [
                "TargetInfo",
                "Target",
                "TargetMC",
                "AsmPrinter",
                "AsmParser",
            ] {
                let sym_name = format!("LLVMInitialize{target}{suffix}");
                let Ok(c_name) = CString::new(sym_name) else {
                    continue;
                };
                if let Some(init_fn) =
                    unsafe { resolve_symbol::<unsafe extern "C" fn()>(handle, &c_name) }
                {
                    unsafe { init_fn() };
                    if suffix == "TargetInfo" {
                        initialized_any_target_info = true;
                    }
                }
            }
        }
        initialized_any_target_info
    }

    fn load_library(canonical_lib_path: &Path) -> Option<&'static LlvmCapi> {
        static LOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        static LIB_CACHE: OnceLock<RwLock<FxHashMap<PathBuf, Option<&'static LlvmCapi>>>> =
            OnceLock::new();

        let cache = LIB_CACHE.get_or_init(|| RwLock::new(FxHashMap::default()));
        if let Ok(guard) = cache.read() {
            if let Some(&entry) = guard.get(canonical_lib_path) {
                return entry;
            }
        }

        let _load_guard = LOAD_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Ok(guard) = cache.read() {
            if let Some(&entry) = guard.get(canonical_lib_path) {
                return entry;
            }
        }

        let loaded = load_library_uncached(canonical_lib_path);
        if let Ok(mut guard) = cache.write() {
            guard.insert(canonical_lib_path.to_path_buf(), loaded);
        }
        loaded
    }

    fn load_library_uncached(canonical_lib_path: &Path) -> Option<&'static LlvmCapi> {
        let handle = dynlib::open_library(canonical_lib_path);
        if handle.is_null() {
            return None;
        }

        macro_rules! sym {
            ($name:literal) => {
                match unsafe { resolve_symbol(handle, $name) } {
                    Some(f) => f,
                    None => {
                        unsafe { dynlib::close_library(handle) };
                        return None;
                    }
                }
            };
        }

        let sym = Symbols {
            context_create: sym!(c"LLVMContextCreate"),
            context_dispose: sym!(c"LLVMContextDispose"),
            dispose_message: sym!(c"LLVMDisposeMessage"),
            is_multithreaded: sym!(c"LLVMIsMultithreaded"),

            create_memory_buffer_copy: sym!(c"LLVMCreateMemoryBufferWithMemoryRangeCopy"),
            get_buffer_start: sym!(c"LLVMGetBufferStart"),
            get_buffer_size: sym!(c"LLVMGetBufferSize"),
            dispose_memory_buffer: sym!(c"LLVMDisposeMemoryBuffer"),

            parse_ir_in_context: sym!(c"LLVMParseIRInContext"),
            dispose_module: sym!(c"LLVMDisposeModule"),
            verify_module: sym!(c"LLVMVerifyModule"),
            print_module_to_string: sym!(c"LLVMPrintModuleToString"),
            write_bitcode_to_memory_buffer: sym!(c"LLVMWriteBitcodeToMemoryBuffer"),

            get_target: sym!(c"LLVMGetTarget"),
            set_target: sym!(c"LLVMSetTarget"),
            get_data_layout_str: sym!(c"LLVMGetDataLayoutStr"),
            set_data_layout: sym!(c"LLVMSetDataLayout"),

            get_named_metadata: sym!(c"LLVMGetNamedMetadata"),
            get_named_metadata_num_operands: sym!(c"LLVMGetNamedMetadataNumOperands"),
            get_named_metadata_operands: sym!(c"LLVMGetNamedMetadataOperands"),
            is_a_md_node: sym!(c"LLVMIsAMDNode"),
            get_md_node_num_operands: sym!(c"LLVMGetMDNodeNumOperands"),
            get_md_node_operands: sym!(c"LLVMGetMDNodeOperands"),
            is_a_constant_int: sym!(c"LLVMIsAConstantInt"),
            type_of: sym!(c"LLVMTypeOf"),
            get_type_kind: sym!(c"LLVMGetTypeKind"),
            get_int_type_width: sym!(c"LLVMGetIntTypeWidth"),
            const_int_get_sext_value: sym!(c"LLVMConstIntGetSExtValue"),

            get_default_target_triple: sym!(c"LLVMGetDefaultTargetTriple"),
            get_host_cpu_name: unsafe { resolve_symbol(handle, c"LLVMGetHostCPUName") },
            get_host_cpu_features: unsafe { resolve_symbol(handle, c"LLVMGetHostCPUFeatures") },
            normalize_target_triple: sym!(c"LLVMNormalizeTargetTriple"),
            get_target_from_triple: sym!(c"LLVMGetTargetFromTriple"),
            create_target_machine: sym!(c"LLVMCreateTargetMachine"),
            dispose_target_machine: sym!(c"LLVMDisposeTargetMachine"),
            set_target_machine_fast_isel: sym!(c"LLVMSetTargetMachineFastISel"),
            create_target_data_layout: sym!(c"LLVMCreateTargetDataLayout"),
            dispose_target_data: sym!(c"LLVMDisposeTargetData"),
            copy_string_rep_of_target_data: sym!(c"LLVMCopyStringRepOfTargetData"),
            pointer_size: sym!(c"LLVMPointerSize"),
            target_machine_emit_to_memory_buffer: sym!(c"LLVMTargetMachineEmitToMemoryBuffer"),

            create_pass_builder_options: sym!(c"LLVMCreatePassBuilderOptions"),
            pass_builder_options_set_verify_each: sym!(c"LLVMPassBuilderOptionsSetVerifyEach"),
            dispose_pass_builder_options: sym!(c"LLVMDisposePassBuilderOptions"),
            run_passes: sym!(c"LLVMRunPasses"),
            get_error_message: sym!(c"LLVMGetErrorMessage"),
            dispose_error_message: sym!(c"LLVMDisposeErrorMessage"),
        };

        if !with_llvm_target_init_lock(|| {
            if !initialize_all_targets(handle) {
                return false;
            }
            // Disable FastISel globally for -O0: `LLVMSetTargetMachineFastISel(tm, 0)`
            // alone is overridden by `TargetPassConfig` at `CodeGenOptLevel::None`
            // unless the `-fast-isel=0` `cl::opt` is explicitly set (matching
            // `llc -fast-isel=0` in the CLI path; O1/O2/O3 never use FastISel).
            if let Some(parse_cli_opts) = unsafe {
                resolve_symbol::<unsafe extern "C" fn(c_int, *const *const c_char, *const c_char)>(
                    handle,
                    c"LLVMParseCommandLineOptions",
                )
            } {
                init_llvm_cli_opts_once(parse_cli_opts);
            }
            true
        }) {
            // Never dlclose after partially initializing LLVM global state, or
            // if initialization failed cleanly before touching anything we still
            // avoid closing a loaded LLVM shared object because of ManagedStatic.
            return None;
        }

        let multithreaded = unsafe { (sym.is_multithreaded)() } != 0;
        let engine = Box::leak(Box::new(LlvmCapi {
            lib_path: canonical_lib_path.to_path_buf(),
            sym,
            single_thread_lock: if multithreaded {
                None
            } else {
                Some(Mutex::new(()))
            },
            layout_cache: RwLock::new(FxHashMap::default()),
        }));
        Some(engine)
    }

    fn find_libllvm_candidates(libdir: &Path, major_version: Option<&str>) -> Vec<PathBuf> {
        let mut candidates = Vec::new();
        #[cfg(target_os = "windows")]
        {
            let mut search_dirs = vec![libdir.to_path_buf()];
            if let Some(parent) = libdir.parent() {
                let sibling_bin = parent.join("bin");
                if sibling_bin.is_dir() && sibling_bin != libdir {
                    search_dirs.push(sibling_bin);
                }
            }
            for dir in &search_dirs {
                candidates.push(dir.join("LLVM-C.dll"));
                if let Some(major) = major_version {
                    candidates.push(dir.join(format!("libLLVM-{major}.dll")));
                    candidates.push(dir.join(format!("LLVM-{major}.dll")));
                }
                candidates.push(dir.join("libLLVM.dll"));
                if let Ok(entries) = std::fs::read_dir(dir) {
                    let mut extra: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .map(|name| {
                                    let lower = name.to_ascii_lowercase();
                                    lower.ends_with(".dll")
                                        && (lower.starts_with("libllvm-")
                                            || lower.starts_with("llvm-c")
                                            || lower.starts_with("llvm-"))
                                })
                                .unwrap_or(false)
                        })
                        .collect();
                    extra.sort();
                    candidates.extend(extra);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(major) = major_version {
                candidates.push(libdir.join(format!("libLLVM-{major}.dylib")));
                candidates.push(libdir.join(format!("libLLVM.{major}.dylib")));
            }
            candidates.push(libdir.join("libLLVM.dylib"));
            if let Ok(entries) = std::fs::read_dir(libdir) {
                let mut extra: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|name| {
                                name.ends_with(".dylib")
                                    && (name.starts_with("libLLVM-")
                                        || name.starts_with("libLLVM."))
                            })
                            .unwrap_or(false)
                    })
                    .collect();
                extra.sort();
                candidates.extend(extra);
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(major) = major_version {
                candidates.push(libdir.join(format!("libLLVM-{major}.so")));
                candidates.push(libdir.join(format!("libLLVM.so.{major}")));
                if let Ok(entries) = std::fs::read_dir(libdir) {
                    let prefix_dot = format!("libLLVM.so.{major}.");
                    let prefix_dash = format!("libLLVM-{major}.");
                    let mut matched: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .map(|name| {
                                    name.starts_with(&prefix_dot)
                                        || (name.starts_with(&prefix_dash) && name.ends_with(".so"))
                                })
                                .unwrap_or(false)
                        })
                        .collect();
                    matched.sort();
                    candidates.extend(matched);
                }
            }
            // Prefer `libLLVM.so` over arbitrary alphabetical versioned libs in
            // shared directories like `/usr/lib` where multiple versions coexist.
            candidates.push(libdir.join("libLLVM.so"));
            if let Ok(entries) = std::fs::read_dir(libdir) {
                let mut extra: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|name| {
                                (name.starts_with("libLLVM-") && name.ends_with(".so"))
                                    || name.starts_with("libLLVM.so.")
                            })
                            .unwrap_or(false)
                    })
                    .collect();
                extra.sort();
                candidates.extend(extra);
            }
        }
        candidates
    }

    #[cfg(test)]
    fn bindir_cache() -> &'static RwLock<FxHashMap<PathBuf, Option<&'static LlvmCapi>>> {
        static CACHE: OnceLock<RwLock<FxHashMap<PathBuf, Option<&'static LlvmCapi>>>> =
            OnceLock::new();
        CACHE.get_or_init(|| RwLock::new(FxHashMap::default()))
    }

    type LibdirKey = (PathBuf, PathBuf, Option<String>);

    fn libdir_cache() -> &'static RwLock<FxHashMap<LibdirKey, Option<&'static LlvmCapi>>> {
        static CACHE: OnceLock<RwLock<FxHashMap<LibdirKey, Option<&'static LlvmCapi>>>> =
            OnceLock::new();
        CACHE.get_or_init(|| RwLock::new(FxHashMap::default()))
    }

    pub(crate) fn load_from_libdir(
        canonical_bindir: &Path,
        canonical_libdir: &Path,
        major_version: Option<&str>,
    ) -> Option<&'static LlvmCapi> {
        if canonical_bindir.parent() != canonical_libdir.parent() {
            return None;
        }
        let key = (
            canonical_bindir.to_path_buf(),
            canonical_libdir.to_path_buf(),
            major_version.map(str::to_owned),
        );
        if let Ok(guard) = libdir_cache().read() {
            if let Some(&entry) = guard.get(&key) {
                return entry;
            }
        }
        let mut seen = Vec::new();
        let mut loaded = None;
        for candidate in find_libllvm_candidates(canonical_libdir, major_version) {
            let Ok(canonical_lib) = std::fs::canonicalize(&candidate) else {
                continue;
            };
            if !canonical_lib.is_file() || seen.contains(&canonical_lib) {
                continue;
            }
            seen.push(canonical_lib.clone());
            if let Some(engine) = load_library(&canonical_lib) {
                #[cfg(test)]
                if let Ok(mut guard) = bindir_cache().write() {
                    guard.insert(canonical_bindir.to_path_buf(), Some(engine));
                }
                loaded = Some(engine);
                break;
            }
        }
        if let Ok(mut guard) = libdir_cache().write() {
            guard.insert(key, loaded);
        }
        loaded
    }

    /// Resolve a cached or sibling in-process `LlvmCapi` engine from a canonicalized
    /// LLVM `bindir` (used by `Toolchain::probe_layout(directory, triple)`).
    #[cfg(test)]
    pub(crate) fn engine_for_bindir(directory: &Path) -> Option<&'static LlvmCapi> {
        let canonical = std::fs::canonicalize(directory).ok()?;
        if let Ok(guard) = bindir_cache().read() {
            if let Some(&entry) = guard.get(&canonical) {
                return entry;
            }
        }
        let parent = canonical.parent()?;
        let mut found = None;
        for lib_name in ["lib", "lib64"] {
            let libdir = parent.join(lib_name);
            let Ok(canonical_libdir) = std::fs::canonicalize(&libdir) else {
                continue;
            };
            if canonical_libdir.is_dir() && canonical_libdir.parent() == Some(parent) {
                if let Some(engine) = load_from_libdir(&canonical, &canonical_libdir, None) {
                    found = Some(engine);
                    break;
                }
            }
        }
        if let Ok(mut guard) = bindir_cache().write() {
            guard.insert(canonical, found);
        }
        found
    }

    // RAII guards guaranteeing deterministic drop order and zero leaks.
    struct ContextGuard<'a> {
        capi: &'a LlvmCapi,
        raw: LLVMContextRef,
    }

    impl<'a> ContextGuard<'a> {
        fn new(capi: &'a LlvmCapi) -> Result<Self, String> {
            let raw = unsafe { (capi.sym.context_create)() };
            if raw.is_null() {
                return Err("LLVMContextCreate returned null".into());
            }
            Ok(Self { capi, raw })
        }
    }

    impl Drop for ContextGuard<'_> {
        fn drop(&mut self) {
            unsafe { (self.capi.sym.context_dispose)(self.raw) };
        }
    }

    // Field order is load-bearing: `module` MUST drop before `context`.
    struct OwnedModule<'a> {
        module: LLVMModuleRef,
        _context: ContextGuard<'a>,
        capi: &'a LlvmCapi,
    }

    impl Drop for OwnedModule<'_> {
        fn drop(&mut self) {
            unsafe { (self.capi.sym.dispose_module)(self.module) };
        }
    }

    struct TargetMachineGuard<'a> {
        capi: &'a LlvmCapi,
        raw: LLVMTargetMachineRef,
    }

    impl Drop for TargetMachineGuard<'_> {
        fn drop(&mut self) {
            unsafe { (self.capi.sym.dispose_target_machine)(self.raw) };
        }
    }

    struct TargetDataGuard<'a> {
        capi: &'a LlvmCapi,
        raw: LLVMTargetDataRef,
    }

    impl Drop for TargetDataGuard<'_> {
        fn drop(&mut self) {
            unsafe { (self.capi.sym.dispose_target_data)(self.raw) };
        }
    }

    struct PassBuilderOptionsGuard<'a> {
        capi: &'a LlvmCapi,
        raw: LLVMPassBuilderOptionsRef,
    }

    impl<'a> PassBuilderOptionsGuard<'a> {
        fn new(capi: &'a LlvmCapi) -> Result<Self, String> {
            let raw = unsafe { (capi.sym.create_pass_builder_options)() };
            if raw.is_null() {
                return Err("LLVMCreatePassBuilderOptions returned null".into());
            }
            Ok(Self { capi, raw })
        }
    }

    impl Drop for PassBuilderOptionsGuard<'_> {
        fn drop(&mut self) {
            unsafe { (self.capi.sym.dispose_pass_builder_options)(self.raw) };
        }
    }

    struct MemoryBufferGuard<'a> {
        capi: &'a LlvmCapi,
        raw: LLVMMemoryBufferRef,
    }

    impl<'a> MemoryBufferGuard<'a> {
        fn into_vec(self) -> Vec<u8> {
            let start = unsafe { (self.capi.sym.get_buffer_start)(self.raw) };
            let len = unsafe { (self.capi.sym.get_buffer_size)(self.raw) };
            if len == 0 || start.is_null() {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(start.cast::<u8>(), len) }.to_vec()
            }
        }
    }

    impl Drop for MemoryBufferGuard<'_> {
        fn drop(&mut self) {
            unsafe { (self.capi.sym.dispose_memory_buffer)(self.raw) };
        }
    }

    impl LlvmCapi {
        #[cfg(test)]
        pub(crate) fn library_path(&self) -> &Path {
            &self.lib_path
        }

        pub(crate) fn is_multithreaded(&self) -> bool {
            self.single_thread_lock.is_none()
        }

        fn take_message(&self, ptr: *mut c_char) -> String {
            if ptr.is_null() {
                return String::new();
            }
            let text = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            unsafe { (self.sym.dispose_message)(ptr) };
            text
        }

        fn take_error(&self, err: LLVMErrorRef) -> String {
            if err.is_null() {
                return String::new();
            }
            let msg_ptr = unsafe { (self.sym.get_error_message)(err) };
            if msg_ptr.is_null() {
                return "unknown LLVM error".into();
            }
            let text = unsafe { CStr::from_ptr(msg_ptr) }
                .to_string_lossy()
                .into_owned();
            unsafe { (self.sym.dispose_error_message)(msg_ptr) };
            text
        }

        pub(crate) fn default_target_triple(&self) -> Result<String, String> {
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let ptr = unsafe { (self.sym.get_default_target_triple)() };
            if ptr.is_null() {
                return Err("LLVMGetDefaultTargetTriple returned null".into());
            }
            let triple = self.take_message(ptr);
            let trimmed = triple.trim().to_owned();
            if trimmed.is_empty() {
                return Err("LLVM host target is empty".into());
            }
            Ok(trimmed)
        }

        pub(crate) fn host_cpu_name(&self) -> Option<String> {
            let func = self.sym.get_host_cpu_name?;
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let ptr = unsafe { func() };
            if ptr.is_null() {
                return None;
            }
            let cpu = self.take_message(ptr).trim().to_owned();
            (!cpu.is_empty() && cpu != "generic").then_some(cpu)
        }

        pub(crate) fn host_cpu_features(&self) -> Option<String> {
            let func = self.sym.get_host_cpu_features?;
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let ptr = unsafe { func() };
            if ptr.is_null() {
                return None;
            }
            let features = self.take_message(ptr).trim().to_owned();
            (!features.is_empty()).then_some(features)
        }

        fn create_target_machine(
            &self,
            triple: &str,
            cpu: Option<&str>,
            attrs: Option<&str>,
            opt_level: c_int,
            reloc: c_int,
        ) -> Result<TargetMachineGuard<'_>, String> {
            let c_triple =
                CString::new(triple).map_err(|_| "LLVM target triple contains NUL byte")?;
            let c_cpu =
                CString::new(cpu.unwrap_or("")).map_err(|_| "LLVM target CPU contains NUL byte")?;
            let c_attrs = CString::new(attrs.unwrap_or(""))
                .map_err(|_| "LLVM target attributes contain NUL byte")?;

            let mut target: LLVMTargetRef = null_mut();
            let mut err_msg: *mut c_char = null_mut();
            let failed = unsafe {
                (self.sym.get_target_from_triple)(c_triple.as_ptr(), &mut target, &mut err_msg)
            };
            if failed != 0 || target.is_null() {
                let msg = self.take_message(err_msg);
                return Err(format!("LLVM target lookup failed for {triple:?}: {msg}"));
            }
            if !err_msg.is_null() {
                unsafe { (self.sym.dispose_message)(err_msg) };
            }

            let tm = unsafe {
                (self.sym.create_target_machine)(
                    target,
                    c_triple.as_ptr(),
                    c_cpu.as_ptr(),
                    c_attrs.as_ptr(),
                    opt_level,
                    reloc,
                    LLVM_CODE_MODEL_DEFAULT,
                )
            };
            if tm.is_null() {
                return Err(format!(
                    "LLVMCreateTargetMachine failed for triple {triple:?}"
                ));
            }
            Ok(TargetMachineGuard {
                capi: self,
                raw: tm,
            })
        }

        pub(crate) fn probe_layout(&self, triple: &str) -> Result<TargetLayout, String> {
            if let Ok(guard) = self.layout_cache.read() {
                if let Some(cached) = guard.get(triple) {
                    return Ok(cached.clone());
                }
            }

            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));

            let c_triple =
                CString::new(triple).map_err(|_| "LLVM host target is empty or malformed")?;
            let norm_ptr = unsafe { (self.sym.normalize_target_triple)(c_triple.as_ptr()) };
            let normalized_triple = if norm_ptr.is_null() {
                triple.to_owned()
            } else {
                self.take_message(norm_ptr)
            };
            if normalized_triple.is_empty() {
                return Err("LLVM target triple missing".into());
            }

            let tm = self.create_target_machine(
                &normalized_triple,
                None,
                None,
                LLVM_CODEGEN_LEVEL_NONE,
                LLVM_RELOC_DEFAULT,
            )?;

            let td_raw = unsafe { (self.sym.create_target_data_layout)(tm.raw) };
            if td_raw.is_null() {
                return Err("LLVM target data layout missing".into());
            }
            let td = TargetDataGuard {
                capi: self,
                raw: td_raw,
            };

            let pointer_bytes = unsafe { (self.sym.pointer_size)(td.raw) };
            let pointer_bits = pointer_bytes.saturating_mul(8);
            if pointer_bits == 0 || pointer_bits % 8 != 0 {
                return Err("LLVM did not resolve target pointer width".into());
            }

            let dl_ptr = unsafe { (self.sym.copy_string_rep_of_target_data)(td.raw) };
            let data_layout = self.take_message(dl_ptr);
            if data_layout.is_empty() {
                return Err("LLVM target data layout missing".into());
            }

            let layout = TargetLayout {
                triple: normalized_triple,
                data_layout,
                pointer_bits,
            };
            if let Ok(mut guard) = self.layout_cache.write() {
                guard.insert(triple.to_owned(), layout.clone());
            }
            Ok(layout)
        }

        fn check_semantic_target_metadata(
            &self,
            module: LLVMModuleRef,
            pointer_bits: u32,
        ) -> Result<(), String> {
            const NAME: &str = "flurry.target";
            let named =
                unsafe { (self.sym.get_named_metadata)(module, NAME.as_ptr().cast(), NAME.len()) };
            if named.is_null() {
                return Ok(());
            }
            let malformed = || "malformed Flurry semantic target metadata".to_owned();
            let c_name = c"flurry.target";
            let num_ops =
                unsafe { (self.sym.get_named_metadata_num_operands)(module, c_name.as_ptr()) };
            if num_ops != 1 {
                return Err(malformed());
            }
            let mut op0: LLVMValueRef = null_mut();
            unsafe {
                (self.sym.get_named_metadata_operands)(module, c_name.as_ptr(), &mut op0);
            }
            if op0.is_null() || unsafe { (self.sym.is_a_md_node)(op0) }.is_null() {
                return Err(malformed());
            }
            let sub_ops = unsafe { (self.sym.get_md_node_num_operands)(op0) };
            if sub_ops != 1 {
                return Err(malformed());
            }
            let mut val: LLVMValueRef = null_mut();
            unsafe { (self.sym.get_md_node_operands)(op0, &mut val) };
            if val.is_null() || unsafe { (self.sym.is_a_constant_int)(val) }.is_null() {
                return Err(malformed());
            }
            let ty = unsafe { (self.sym.type_of)(val) };
            if ty.is_null()
                || unsafe { (self.sym.get_type_kind)(ty) } != LLVM_INTEGER_TYPE_KIND
                || unsafe { (self.sym.get_int_type_width)(ty) } != 32
            {
                return Err(malformed());
            }
            let signed = unsafe { (self.sym.const_int_get_sext_value)(val) };
            if signed < 0 {
                return Err(malformed());
            }
            let width = signed as u32;
            if width != pointer_bits {
                return Err(format!(
                    "host semantic pointer width mismatch: input {width}, toolchain {pointer_bits}"
                ));
            }
            Ok(())
        }

        fn parse_and_optimize<'a>(
            &'a self,
            ir: &str,
            target: &TargetLayout,
            cpu: Option<&str>,
            attrs: Option<&str>,
            optimization: OptimizationLevel,
        ) -> Result<(OwnedModule<'a>, TargetMachineGuard<'a>), String> {
            let _timing = crate::timings::phase("llvm_capi_parse_opt");
            let context = ContextGuard::new(self)?;
            // Prepend the target datalayout before parsing when the input IR
            // omits it so LLParser materializes exact target ABI alignments on
            // unannotated loads, stores, and allocas (instead of defaulting
            // `i64` to 32-bit `align 4` under an empty fallback DataLayout).
            // Never override an explicit header so conflicting inputs are still
            // caught and rejected below.
            let has_explicit_datalayout = ir
                .lines()
                .any(|line| line.trim_start().starts_with("target datalayout"));
            let stamped_ir: std::borrow::Cow<'_, str> =
                if !has_explicit_datalayout && !target.data_layout.is_empty() {
                    let mut buf = String::with_capacity(ir.len() + target.data_layout.len() + 32);
                    buf.push_str("target datalayout = \"");
                    buf.push_str(&target.data_layout);
                    buf.push_str("\"\n");
                    buf.push_str(ir);
                    std::borrow::Cow::Owned(buf)
                } else {
                    std::borrow::Cow::Borrowed(ir)
                };
            // Constant deterministic buffer name so `source_filename` is stable
            // across runs and `optimized_ir` is strictly idempotent.
            let mem_buf = unsafe {
                (self.sym.create_memory_buffer_copy)(
                    stamped_ir.as_ptr().cast(),
                    stamped_ir.len(),
                    c"module.ll".as_ptr(),
                )
            };
            if mem_buf.is_null() {
                return Err("LLVMCreateMemoryBufferWithMemoryRangeCopy returned null".into());
            }

            let mut module_raw: LLVMModuleRef = null_mut();
            let mut err_msg: *mut c_char = null_mut();
            // SAFETY: `LLVMParseIRInContext` always takes ownership of `mem_buf`
            // and disposes it on both success and failure.
            let parse_failed = {
                let _t_parse = crate::timings::phase("llvm_capi_parse_ir");
                unsafe {
                    (self.sym.parse_ir_in_context)(
                        context.raw,
                        mem_buf,
                        &mut module_raw,
                        &mut err_msg,
                    )
                }
            };
            if parse_failed != 0 || module_raw.is_null() {
                if !module_raw.is_null() {
                    unsafe { (self.sym.dispose_module)(module_raw) };
                }
                let msg = self.take_message(err_msg);
                return Err(format!("LLVM IR parse failed: {msg}"));
            }
            if !err_msg.is_null() {
                unsafe { (self.sym.dispose_message)(err_msg) };
            }
            let owned = OwnedModule {
                module: module_raw,
                _context: context,
                capi: self,
            };

            // 1. Validate semantic pointer width metadata (`!flurry.target`).
            self.check_semantic_target_metadata(owned.module, target.pointer_bits)?;

            // 2. Reject conflicting explicit target triple / datalayout before overriding.
            let actual_triple_ptr = unsafe { (self.sym.get_target)(owned.module) };
            if !actual_triple_ptr.is_null() {
                let actual = unsafe { CStr::from_ptr(actual_triple_ptr) }.to_string_lossy();
                if !actual.is_empty() && actual.as_ref() != target.triple {
                    return Err(format!(
                        "host target triple mismatch: input {actual:?}, toolchain {:?}",
                        target.triple
                    ));
                }
            }
            let actual_dl_ptr = unsafe { (self.sym.get_data_layout_str)(owned.module) };
            if !actual_dl_ptr.is_null() {
                let actual = unsafe { CStr::from_ptr(actual_dl_ptr) }.to_string_lossy();
                if !actual.is_empty() && actual.as_ref() != target.data_layout {
                    return Err(format!(
                        "host target datalayout mismatch: input {actual:?}, toolchain {:?}",
                        target.data_layout
                    ));
                }
            }

            // 3. Create TargetMachine with exact opt level, PIC reloc, and FastISel=0 at O0.
            let codegen_opt = match optimization {
                OptimizationLevel::O0 => LLVM_CODEGEN_LEVEL_NONE,
                OptimizationLevel::O1 => LLVM_CODEGEN_LEVEL_LESS,
                OptimizationLevel::O2 => LLVM_CODEGEN_LEVEL_DEFAULT,
                OptimizationLevel::O3 => LLVM_CODEGEN_LEVEL_AGGRESSIVE,
            };
            let tm = self.create_target_machine(
                &target.triple,
                cpu,
                attrs,
                codegen_opt,
                LLVM_RELOC_PIC,
            )?;
            if optimization == OptimizationLevel::O0 {
                // Exact equivalent of `llc -fast-isel=0`: preserves non-terminating
                // void calls to non-willreturn readnone/readonly functions.
                unsafe { (self.sym.set_target_machine_fast_isel)(tm.raw, 0) };
            }

            // 4. Stamp module target triple & datalayout before verification and passes.
            let c_triple = CString::new(target.triple.as_str())
                .map_err(|_| "LLVM target triple contains NUL byte")?;
            let c_dl = CString::new(target.data_layout.as_str())
                .map_err(|_| "LLVM target datalayout contains NUL byte")?;
            unsafe {
                (self.sym.set_target)(owned.module, c_triple.as_ptr());
                (self.sym.set_data_layout)(owned.module, c_dl.as_ptr());
            }

            // 5. Verify input module before running optimization passes.
            let mut verify_msg: *mut c_char = null_mut();
            let verify_failed = unsafe {
                (self.sym.verify_module)(owned.module, LLVM_VERIFIER_RETURN_STATUS, &mut verify_msg)
            };
            if verify_failed != 0 {
                let msg = self.take_message(verify_msg);
                return Err(format!("LLVM module verification failed: {msg}"));
            }
            if !verify_msg.is_null() {
                unsafe { (self.sym.dispose_message)(verify_msg) };
            }

            // 6. Run New Pass Manager pipeline matching CLI `opt`.
            // Note: `default<O1>`, `default<O2>`, and `default<O3>` already include
            // `deadargelim`, and cold paths are already annotated with `cold noinline`
            // + `!prof branch_weights` (making trailing `hotcoldsplit` pure overhead).
            let opts = PassBuilderOptionsGuard::new(self)?;
            unsafe { (self.sym.pass_builder_options_set_verify_each)(opts.raw, 0) };
            let pipeline = match optimization {
                OptimizationLevel::O0 => c"default<O0>,deadargelim",
                OptimizationLevel::O1 => c"default<O1>",
                OptimizationLevel::O2 => c"default<O2>",
                OptimizationLevel::O3 => c"default<O3>",
            };
            let pass_err = {
                let _t_opt = crate::timings::phase("llvm_capi_opt_passes");
                unsafe { (self.sym.run_passes)(owned.module, pipeline.as_ptr(), tm.raw, opts.raw) }
            };
            if !pass_err.is_null() {
                let msg = self.take_error(pass_err);
                return Err(format!("LLVM optimization passes failed: {msg}"));
            }

            // 7. Verify optimized module once after passes.
            let mut post_verify_msg: *mut c_char = null_mut();
            let post_failed = unsafe {
                (self.sym.verify_module)(
                    owned.module,
                    LLVM_VERIFIER_RETURN_STATUS,
                    &mut post_verify_msg,
                )
            };
            if post_failed != 0 {
                let msg = self.take_message(post_verify_msg);
                return Err(format!("optimized LLVM module verification failed: {msg}"));
            }
            if !post_verify_msg.is_null() {
                unsafe { (self.sym.dispose_message)(post_verify_msg) };
            }

            Ok((owned, tm))
        }

        pub(crate) fn optimized_ir(
            &self,
            ir: &str,
            target: &TargetLayout,
            cpu: Option<&str>,
            attrs: Option<&str>,
            optimization: OptimizationLevel,
        ) -> Result<String, String> {
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let (owned, _tm) = self.parse_and_optimize(ir, target, cpu, attrs, optimization)?;
            let raw_str = unsafe { (self.sym.print_module_to_string)(owned.module) };
            if raw_str.is_null() {
                return Err("LLVMPrintModuleToString returned null".into());
            }
            let text = self.take_message(raw_str);
            validate_artifact_bytes(text.as_bytes(), "optimized LLVM", ArtifactKind::LlvmIrText)?;
            // Strip `; ModuleID =` lines to match CLI `optimized_ir` determinism.
            Ok(text
                .lines()
                .filter(|line| !line.starts_with("; ModuleID ="))
                .map(|line| format!("{line}\n"))
                .collect())
        }

        pub(crate) fn bitcode(
            &self,
            ir: &str,
            target: &TargetLayout,
            cpu: Option<&str>,
            attrs: Option<&str>,
            optimization: OptimizationLevel,
        ) -> Result<Vec<u8>, String> {
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let (owned, _tm) = self.parse_and_optimize(ir, target, cpu, attrs, optimization)?;
            let buf_raw = unsafe { (self.sym.write_bitcode_to_memory_buffer)(owned.module) };
            if buf_raw.is_null() {
                return Err("LLVMWriteBitcodeToMemoryBuffer returned null".into());
            }
            let bytes = MemoryBufferGuard {
                capi: self,
                raw: buf_raw,
            }
            .into_vec();
            validate_artifact_bytes(&bytes, "optimized LLVM", ArtifactKind::LlvmBitcode)?;
            Ok(bytes)
        }

        fn emit_native(
            &self,
            ir: &str,
            target: &TargetLayout,
            cpu: Option<&str>,
            attrs: Option<&str>,
            optimization: OptimizationLevel,
            assembly: bool,
        ) -> Result<Vec<u8>, String> {
            let _lock = self
                .single_thread_lock
                .as_ref()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()));
            let (owned, tm) = self.parse_and_optimize(ir, target, cpu, attrs, optimization)?;
            let file_type = if assembly {
                LLVM_ASSEMBLY_FILE
            } else {
                LLVM_OBJECT_FILE
            };
            let mut err_msg: *mut c_char = null_mut();
            let mut out_buf: LLVMMemoryBufferRef = null_mut();
            let failed = {
                let _t_emit = crate::timings::phase("llvm_capi_emit_native");
                unsafe {
                    (self.sym.target_machine_emit_to_memory_buffer)(
                        tm.raw,
                        owned.module,
                        file_type,
                        &mut err_msg,
                        &mut out_buf,
                    )
                }
            };
            if failed != 0 || out_buf.is_null() {
                if !out_buf.is_null() {
                    unsafe { (self.sym.dispose_memory_buffer)(out_buf) };
                }
                let msg = self.take_message(err_msg);
                return Err(format!(
                    "LLVM native {} emission failed: {msg}",
                    if assembly { "assembly" } else { "object" }
                ));
            }
            if !err_msg.is_null() {
                unsafe { (self.sym.dispose_message)(err_msg) };
            }
            let bytes = MemoryBufferGuard {
                capi: self,
                raw: out_buf,
            }
            .into_vec();
            validate_artifact_bytes(
                &bytes,
                if assembly {
                    "native assembly"
                } else {
                    "native object"
                },
                if assembly {
                    ArtifactKind::NativeAssembly
                } else {
                    ArtifactKind::NativeObject
                },
            )?;
            Ok(bytes)
        }

        pub(crate) fn object(
            &self,
            ir: &str,
            target: &TargetLayout,
            cpu: Option<&str>,
            attrs: Option<&str>,
            optimization: OptimizationLevel,
        ) -> Result<Vec<u8>, String> {
            let _ = &self.lib_path;
            self.emit_native(ir, target, cpu, attrs, optimization, false)
        }

        pub(crate) fn assembly(
            &self,
            ir: &str,
            target: &TargetLayout,
            cpu: Option<&str>,
            attrs: Option<&str>,
            optimization: OptimizationLevel,
        ) -> Result<String, String> {
            let bytes = self.emit_native(ir, target, cpu, attrs, optimization, true)?;
            String::from_utf8(bytes)
                .map_err(|_| "native assembly artifact is not valid UTF-8".into())
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;
    use std::path::Path;

    pub(crate) struct LlvmCapi;

    pub(crate) fn load_from_libdir(
        _canonical_bindir: &Path,
        _canonical_libdir: &Path,
        _major_version: Option<&str>,
    ) -> Option<&'static LlvmCapi> {
        None
    }

    #[cfg(test)]
    pub(crate) fn engine_for_bindir(_directory: &Path) -> Option<&'static LlvmCapi> {
        None
    }

    impl LlvmCapi {
        #[cfg(test)]
        pub(crate) fn library_path(&self) -> &Path {
            unreachable!()
        }

        pub(crate) fn is_multithreaded(&self) -> bool {
            false
        }

        pub(crate) fn default_target_triple(&self) -> Result<String, String> {
            unreachable!()
        }

        pub(crate) fn host_cpu_name(&self) -> Option<String> {
            None
        }

        pub(crate) fn host_cpu_features(&self) -> Option<String> {
            None
        }

        pub(crate) fn probe_layout(&self, _triple: &str) -> Result<TargetLayout, String> {
            unreachable!()
        }

        pub(crate) fn optimized_ir(
            &self,
            _ir: &str,
            _target: &TargetLayout,
            _cpu: Option<&str>,
            _attrs: Option<&str>,
            _optimization: OptimizationLevel,
        ) -> Result<String, String> {
            unreachable!()
        }

        pub(crate) fn bitcode(
            &self,
            _ir: &str,
            _target: &TargetLayout,
            _cpu: Option<&str>,
            _attrs: Option<&str>,
            _optimization: OptimizationLevel,
        ) -> Result<Vec<u8>, String> {
            unreachable!()
        }

        pub(crate) fn object(
            &self,
            _ir: &str,
            _target: &TargetLayout,
            _cpu: Option<&str>,
            _attrs: Option<&str>,
            _optimization: OptimizationLevel,
        ) -> Result<Vec<u8>, String> {
            unreachable!()
        }

        pub(crate) fn assembly(
            &self,
            _ir: &str,
            _target: &TargetLayout,
            _cpu: Option<&str>,
            _attrs: Option<&str>,
            _optimization: OptimizationLevel,
        ) -> Result<String, String> {
            unreachable!()
        }
    }
}

#[cfg(test)]
pub(crate) use imp::engine_for_bindir;
pub(crate) use imp::{LlvmCapi, load_from_libdir};
