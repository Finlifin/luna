//! Zero-copy `.flimg` (`FLIM` v4) immutable package/module binary image persistence
//! (`04-downstream-no-package.md` §4).
//!
//! Safety guarantees:
//! - **Zero `SIGBUS` UB**: written completely to a unique temp file in the destination directory,
//!   `sync_all()`'d, and atomically published via `rename()`. Published inodes are never mutated.
//! - **Zero Invalid Discriminant UB**: all on-disk slices are `#[repr(C)]` Pod types composed
//!   solely of integers and `RawTag(u8)`; alignment & bounds are validated before slicing.
//! - **Demand-Paged Chunk Integrity**: `open_and_bind` verifies ONLY the 4 KiB `FlimgHeader`
//!   and `ChunkChecksumTable`. Each 64 KiB chunk is verified lazily on first access via an
//!   atomic bitmap, keeping cold `BodyIrSection` and `ColdMetaSection` pages unmapped in RAM.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use body_ir::{BodyIr, BodyIrRef};

use crate::dep_graph::{CsrDepSnapshot, CsrDepSnapshotHeader, csr_for_each_depender};
use crate::fcu::Fcu;
use crate::handles::{DeclId, RawTag, StableDefHash128, UnitSlotIdx};
use crate::hash::{
    flimg_chunk_checksum, flimg_header_checksum, hash_export_key, hash_impl_key, sha256_bytes,
};
use crate::summary::FnVerificationSummary;
use crate::tables::{
    BuildObservation, SWISS_GROUP_WIDTH, build_static_swiss_table, decode_build_observations,
    encode_build_observations, probe_swiss_ctrl,
};

pub const FLIMG_MAGIC: [u8; 4] = *b"FLIM";

// v3 fixes static SwissTable triangular probing and stores package-relative DefId offsets.
// v4 adds trait-relative view access guarantees to declaration signatures.
// v5 adds Section 12 (`BuildObservationsSection`) for fine-grained Proposal 0019 revalidation.
// v9 invalidates pre-split trait identities and unchecked comptime promises.
pub const FLIMG_FORMAT_VERSION: u32 = 9;

pub const FLIMG_PAGE_SIZE: usize = 4096;

pub const FLIMG_CHUNK_SIZE: usize = 65536; // 64 KiB demand-verified blocks

pub const FLIMG_SECTION_COUNT: usize = 13;

/// High-bit flag on `1+31` position-independent disk handles (`01` §2.4 & `04` §4.1).
pub const DISK_IMPORT_BIT: u32 = 0x8000_0000;

pub const DISK_INDEX_MASK: u32 = 0x7FFF_FFFF;

pub const FLIMG_FLAG_MODULE_SHARD: u32 = 1 << 0;

pub const FLIMG_FLAG_HAS_BODIES: u32 = 1 << 1;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[repr(usize)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SectionId {
    Header = 0,
    ChunkChecksumTable = 1,
    ImportTable = 2,
    StringPool = 3,
    TermSection = 4,
    DeclTable = 5,
    ExportSwissTable = 6,
    ImplSwissTable = 7,
    FnSummarySection = 8,
    DepGraphCsrSection = 9,
    BodyIndexAndIr = 10,
    ColdMetaSection = 11,
    BuildObservationsSection = 12,
}

#[derive(Debug)]
pub enum FlimgError {
    Io(std::io::Error),
    TooSmall {
        actual: usize,
        expected_min: usize,
    },
    InvalidMagic([u8; 4]),
    UnsupportedVersion(u32),
    HeaderChecksumMismatch,
    ChunkTableChecksumMismatch,
    FileLengthMismatch {
        header: u64,
        actual: u64,
    },
    MisalignedSection {
        section: usize,
        offset: u64,
    },
    SectionOutOfBounds {
        section: usize,
        offset: u64,
        len: u64,
    },
    ChunkChecksumMismatch {
        chunk: u32,
    },
    InvalidUtf8 {
        index: u32,
    },
    OutOfBounds {
        what: &'static str,
        index: u32,
        len: u32,
    },
    CorruptSection(&'static str),
    BodyDecodeError(String),
    MmapFailed(std::io::Error),
}

impl fmt::Display for FlimgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "flimg I/O error: {e}"),
            Self::TooSmall {
                actual,
                expected_min,
            } => write!(
                f,
                "flimg truncated: {actual} bytes < minimum {expected_min}"
            ),
            Self::InvalidMagic(m) => write!(f, "flimg invalid magic: {m:?}"),
            Self::UnsupportedVersion(v) => write!(f, "flimg unsupported format version: {v}"),
            Self::HeaderChecksumMismatch => write!(f, "flimg header checksum mismatch"),
            Self::ChunkTableChecksumMismatch => write!(f, "flimg chunk checksum table mismatch"),
            Self::FileLengthMismatch { header, actual } => {
                write!(f, "flimg length mismatch: header={header}, actual={actual}")
            }
            Self::MisalignedSection { section, offset } => {
                write!(
                    f,
                    "flimg section {section} offset {offset} not 4 KiB aligned"
                )
            }
            Self::SectionOutOfBounds {
                section,
                offset,
                len,
            } => write!(
                f,
                "flimg section {section} [{offset}..+{len}] out of bounds"
            ),
            Self::ChunkChecksumMismatch { chunk } => {
                write!(f, "flimg 64 KiB chunk {chunk} checksum mismatch")
            }
            Self::InvalidUtf8 { index } => write!(f, "flimg invalid UTF-8 at string {index}"),
            Self::OutOfBounds { what, index, len } => {
                write!(f, "flimg {what} index {index} out of bounds (len {len})")
            }
            Self::CorruptSection(msg) => write!(f, "flimg corrupt section: {msg}"),
            Self::BodyDecodeError(msg) => write!(f, "flimg BodyIr decode error: {msg}"),
            Self::MmapFailed(e) => write!(f, "flimg mmap failed: {e}"),
        }
    }
}

impl std::error::Error for FlimgError {}

impl From<std::io::Error> for FlimgError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

// ── Exact `#[repr(C)]` Pod On-Disk Structures ───────────────────────────────

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SectionEntry {
    pub byte_offset: u64,
    pub byte_len: u64,
    pub elem_count: u32,
    pub flags: u32,
}

/// Fixed 4 KiB page-aligned header at offset 0 of every `.flimg` file
/// (`04-downstream-no-package.md` §4.2).
#[repr(C, align(4096))]
#[derive(Clone, Copy, Debug)]
pub struct FlimgHeader {
    pub magic: [u8; 4],
    pub format_version: u32,
    pub compiler_abi_hash: u64,
    pub package_identity: u64,
    pub target_pointer_bits: u32,
    pub flags: u32,
    pub pkg_merkle_key: [u8; 32],
    pub header_checksum: [u8; 16],
    pub file_byte_len: u64,
    pub chunk_count: u32,
    pub _pad: u32,
    pub sections: [SectionEntry; FLIMG_SECTION_COUNT],
    /// Integrity checksum over Section 1 (`ChunkChecksumTable`), covered by `header_checksum`.
    pub chunk_table_checksum: [u8; 16],
    /// Reserved zeroed bytes padding `FlimgHeader` to an exact 4096-byte page.
    pub _reserved: [u8; 4096 - 424],
}

impl FlimgHeader {
    pub fn zeroed() -> Self {
        Self {
            magic: FLIMG_MAGIC,
            format_version: FLIMG_FORMAT_VERSION,
            compiler_abi_hash: 0,
            package_identity: 0,
            target_pointer_bits: 64,
            flags: 0,
            pkg_merkle_key: [0u8; 32],
            header_checksum: [0u8; 16],
            file_byte_len: 0,
            chunk_count: 0,
            _pad: 0,
            sections: [SectionEntry::default(); FLIMG_SECTION_COUNT],
            chunk_table_checksum: [0u8; 16],
            _reserved: [0u8; 4096 - 424],
        }
    }

    pub fn to_page_bytes(&self) -> [u8; FLIMG_PAGE_SIZE] {
        // SAFETY: `FlimgHeader` is `#[repr(C, align(4096))]`, size 4096, and contains
        // strictly initialized integer/byte fields with zero uninitialized padding.
        unsafe { std::mem::transmute_copy(self) }
    }

    pub fn compute_header_checksum(&self) -> [u8; 16] {
        let mut copy = *self;
        copy.header_checksum = [0u8; 16];
        let bytes = copy.to_page_bytes();
        flimg_header_checksum(&bytes)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportedPkgEntry {
    pub pkg_merkle: [u8; 16],
    pub pkg_identity: u64,
    pub flags: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportedDeclEntry {
    pub pkg_idx: u16,
    pub _pad: u16,
    pub local_hint: u32,
    pub stable_def_hash: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeclEntryPod {
    pub kind: u8,
    pub safety_level: u8,
    pub boundary: u8,
    pub _pad: u8,
    pub flags: u32,
    pub sig_term: u32,
    pub layout_offset: u32,
    pub const_val: u32,
    pub name_str_idx: u32,
    pub header_hir_hash: [u8; 16],
    pub body_hir_hash: [u8; 16],
    pub extra_start: u32,
    pub extra_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportSlotPod {
    pub mod_local: u32,
    pub name_str_idx: u32,
    pub decl_disk_id: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImplSlotPod {
    pub trait_hash: [u8; 16],
    pub head_hash: [u8; 16],
    pub decl_start: u32,
    pub decl_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlanketEntryPod {
    pub trait_hash: [u8; 16],
    pub decl_start: u32,
    pub decl_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BodySlicePod {
    pub local_decl: u32,
    pub blob_offset: u32,
    pub byte_len: u32,
    pub node_count: u32,
    pub flags: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReflectionSpanPod {
    pub decl_local: u32,
    pub file_id: u32,
    pub span_start: u32,
    pub span_end: u32,
}

// ── Safe Pod Byte Casting Helpers (Zero UB) ─────────────────────────────────

#[inline]
fn pod_as_bytes<T: Copy>(val: &T) -> &[u8] {
    // SAFETY: Caller only passes `#[repr(C)]` Pod structs with no uninitialized padding.
    unsafe { std::slice::from_raw_parts(val as *const T as *const u8, std::mem::size_of::<T>()) }
}

#[inline]
fn pod_slice_as_bytes<T: Copy>(slice: &[T]) -> &[u8] {
    // SAFETY: Caller only passes `#[repr(C)]` Pod structs with no uninitialized padding.
    unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice)) }
}

#[inline]
fn bytes_to_pod_slice<T: Copy>(bytes: &[u8], count: usize) -> Result<&[T], FlimgError> {
    let elem_size = std::mem::size_of::<T>();
    let elem_align = std::mem::align_of::<T>();
    let need = count
        .checked_mul(elem_size)
        .ok_or(FlimgError::CorruptSection("slice byte size overflow"))?;
    if bytes.len() < need {
        return Err(FlimgError::CorruptSection("section slice truncated"));
    }
    if count == 0 {
        return Ok(&[]);
    }
    if (bytes.as_ptr() as usize) % elem_align != 0 {
        return Err(FlimgError::CorruptSection("unaligned pod slice"));
    }
    // SAFETY: Bounds and alignment verified; `T` is a `#[repr(C)]` all-bit-patterns-valid Pod type.
    Ok(unsafe { std::slice::from_raw_parts(bytes.as_ptr() as *const T, count) })
}

#[inline]
fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

#[inline]
fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let target = align_up(buf.len(), align);
    if target > buf.len() {
        buf.resize(target, 0);
    }
}

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, FlimgError> {
    if offset + 4 > bytes.len() {
        return Err(FlimgError::CorruptSection("truncated u32 header"));
    }
    Ok(u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]))
}

// ── Immutable Atomic-Rename `.flimg` Writer (`FlimgWriter`) ─────────────────

/// Input payload builder for writing an immutable 4 KiB page-aligned `.flimg` image.
pub struct FlimgBuilder {
    pub compiler_abi_hash: u64,
    pub package_identity: u64,
    pub target_pointer_bits: u32,
    pub flags: u32,
    pub pkg_merkle_key: [u8; 32],
    pub imported_pkgs: Vec<ImportedPkgEntry>,
    pub imported_decls: Vec<ImportedDeclEntry>,
    pub strings: Vec<String>,
    string_index: rustc_hash::FxHashMap<String, u32>,
    pub term_tags: Vec<RawTag>,
    pub term_data: Vec<u32>,
    pub term_extra: Vec<u32>,
    pub structural_end: u32,
    pub decls: Vec<DeclEntryPod>,
    pub decl_extra: Vec<u32>,
    pub exports: Vec<(u32, String, u32, u32)>, // (mod_local, name, decl_disk_id, flags)
    pub impl_buckets: Vec<([u8; 16], [u8; 16], Vec<u32>)>, // (trait_hash, head_hash, decl_disk_ids)
    pub blankets: Vec<([u8; 16], Vec<u32>)>,
    pub fn_summaries: Vec<FnVerificationSummary>,
    pub summary_extra: Vec<u32>,
    pub dep_snapshot: Option<CsrDepSnapshot>,
    /// Cold `BodyIr` blobs: `(local_decl, node_count, flags, raw_pod_bytes)`.
    pub body_blobs: Vec<(u32, u32, u32, Vec<u8>)>,
    /// Cold canonical paths indexed by `local_decl`.
    pub cold_decl_paths: Vec<Option<String>>,
    pub cold_reflection_spans: Vec<ReflectionSpanPod>,
    /// Versioned Proposal 0019 fine-grained `build.*` observations recorded while compiling this package.
    pub build_observations: Vec<BuildObservation>,
}

impl FlimgBuilder {
    pub fn new(package_identity: u64, compiler_abi_hash: u64) -> Self {
        let mut string_index = rustc_hash::FxHashMap::default();
        string_index.insert(String::new(), 0);
        Self {
            compiler_abi_hash,
            package_identity,
            target_pointer_bits: 64,
            flags: 0,
            pkg_merkle_key: [0u8; 32],
            imported_pkgs: Vec::new(),
            imported_decls: Vec::new(),
            strings: vec![String::new()], // index 0 = ""
            string_index,
            term_tags: Vec::new(),
            term_data: Vec::new(),
            term_extra: Vec::new(),
            structural_end: 64,
            decls: Vec::new(),
            decl_extra: Vec::new(),
            exports: Vec::new(),
            impl_buckets: Vec::new(),
            blankets: Vec::new(),
            fn_summaries: Vec::new(),
            summary_extra: Vec::new(),
            dep_snapshot: None,
            body_blobs: Vec::new(),
            cold_decl_paths: Vec::new(),
            cold_reflection_spans: Vec::new(),
            build_observations: Vec::new(),
        }
    }

    #[inline]
    fn intern_string_in(
        strings: &mut Vec<String>,
        string_index: &mut rustc_hash::FxHashMap<String, u32>,
        s: &str,
    ) -> u32 {
        if let Some(&pos) = string_index.get(s) {
            return pos;
        }
        let idx = strings.len() as u32;
        let owned = s.to_owned();
        strings.push(owned.clone());
        string_index.insert(owned, idx);
        idx
    }

    pub fn intern_string(&mut self, s: &str) -> u32 {
        Self::intern_string_in(&mut self.strings, &mut self.string_index, s)
    }

    /// Encode and attach a `BodyIr` to the cold Section 10 using `body_ir`'s Pod serializer.
    pub fn add_body_ir(&mut self, local_decl: u32, body: &BodyIr) {
        let bytes = body_ir::write_body_ir_bytes(body);
        let node_count = body.ops.len() as u32;
        self.flags |= FLIMG_FLAG_HAS_BODIES;
        self.body_blobs.push((local_decl, node_count, 0, bytes));
    }

    /// Serialize the entire `.flimg` archive into a 4 KiB-aligned byte buffer with valid
    /// header checksum, chunk table checksum, and per-64 KiB chunk integrity checksums.
    pub fn build_bytes(&mut self) -> Vec<u8> {
        // Intern export names and cold decl paths into StringPool before encoding Section 3.
        let mut export_entries = Vec::with_capacity(self.exports.len());
        for &(mod_local, ref name, decl_disk_id, flags) in &self.exports {
            let str_idx = Self::intern_string_in(&mut self.strings, &mut self.string_index, name);
            let h = hash_export_key(mod_local, name);
            export_entries.push((
                h,
                ExportSlotPod {
                    mod_local,
                    name_str_idx: str_idx,
                    decl_disk_id,
                    flags,
                },
            ));
        }
        let mut cold_path_indices = Vec::with_capacity(self.cold_decl_paths.len());
        for opt_path in &self.cold_decl_paths {
            match opt_path {
                Some(p) => cold_path_indices.push(Self::intern_string_in(
                    &mut self.strings,
                    &mut self.string_index,
                    p,
                )),
                None => cold_path_indices.push(u32::MAX),
            }
        }

        // Build payload bytes for sections 2..=12.
        let sec2 = self.encode_import_table();
        let sec3 = self.encode_string_pool();
        let sec4 = self.encode_term_section();
        let sec5 = self.encode_decl_table();
        let sec6 = encode_export_swiss_table(&export_entries);
        let sec7 = self.encode_impl_swiss_table();
        let sec8 = self.encode_fn_summary_section();
        let sec9 = self.encode_dep_graph_section();
        let sec10 = self.encode_body_section();
        let sec11 = self.encode_cold_meta_section(&cold_path_indices);
        let sec12 = encode_build_observations(&self.build_observations);

        let payload_sections: [(SectionId, Vec<u8>, u32); 11] = [
            (
                SectionId::ImportTable,
                sec2,
                self.imported_decls.len() as u32,
            ),
            (SectionId::StringPool, sec3, self.strings.len() as u32),
            (SectionId::TermSection, sec4, self.term_tags.len() as u32),
            (SectionId::DeclTable, sec5, self.decls.len() as u32),
            (SectionId::ExportSwissTable, sec6, self.exports.len() as u32),
            (
                SectionId::ImplSwissTable,
                sec7,
                self.impl_buckets.len() as u32,
            ),
            (
                SectionId::FnSummarySection,
                sec8,
                self.fn_summaries.len() as u32,
            ),
            (
                SectionId::DepGraphCsrSection,
                sec9,
                self.dep_snapshot
                    .as_ref()
                    .map(|s| s.dependees.len() as u32)
                    .unwrap_or(0),
            ),
            (
                SectionId::BodyIndexAndIr,
                sec10,
                self.body_blobs.len() as u32,
            ),
            (
                SectionId::ColdMetaSection,
                sec11,
                cold_path_indices.len() as u32,
            ),
            (
                SectionId::BuildObservationsSection,
                sec12,
                self.build_observations.len() as u32,
            ),
        ];

        // Compute total size iteratively so Section 1 (`ChunkChecksumTable`) size converges (<= 2 iterations).
        let mut sec1_pages = 1usize;
        let (total_len, chunk_count, section_entries) = loop {
            let mut cursor = FLIMG_PAGE_SIZE; // Section 0 = [0..4096)
            let mut entries = [SectionEntry::default(); FLIMG_SECTION_COUNT];
            entries[SectionId::Header as usize] = SectionEntry {
                byte_offset: 0,
                byte_len: FLIMG_PAGE_SIZE as u64,
                elem_count: 1,
                flags: 0,
            };

            let sec1_offset = cursor;
            cursor += sec1_pages * FLIMG_PAGE_SIZE;

            for (sec_id, bytes, elem_count) in &payload_sections {
                cursor = align_up(cursor, FLIMG_PAGE_SIZE);
                entries[*sec_id as usize] = SectionEntry {
                    byte_offset: cursor as u64,
                    byte_len: bytes.len() as u64,
                    elem_count: *elem_count,
                    flags: 0,
                };
                cursor += bytes.len();
            }
            let total = align_up(cursor, FLIMG_PAGE_SIZE);
            let chunks = total.div_ceil(FLIMG_CHUNK_SIZE);
            let needed_sec1_bytes = chunks * 8;
            let needed_sec1_pages = needed_sec1_bytes.div_ceil(FLIMG_PAGE_SIZE).max(1);
            if needed_sec1_pages == sec1_pages {
                entries[SectionId::ChunkChecksumTable as usize] = SectionEntry {
                    byte_offset: sec1_offset as u64,
                    byte_len: needed_sec1_bytes as u64,
                    elem_count: chunks as u32,
                    flags: 0,
                };
                break (total, chunks, entries);
            }
            sec1_pages = needed_sec1_pages;
        };

        let mut file = vec![0u8; total_len];
        for (sec_id, bytes, _) in &payload_sections {
            let ent = section_entries[*sec_id as usize];
            let off = ent.byte_offset as usize;
            file[off..off + bytes.len()].copy_from_slice(bytes);
        }

        // Compute 64 KiB chunk checksums (excluding Section 0 + Section 1 prefix bytes so there
        // is zero circularity; Section 0 & Section 1 have their own dedicated 128-bit checksums).
        let sec1_end = section_entries[SectionId::ChunkChecksumTable as usize].byte_offset as usize
            + align_up(
                section_entries[SectionId::ChunkChecksumTable as usize].byte_len as usize,
                FLIMG_PAGE_SIZE,
            );
        let mut chunk_checksums = Vec::with_capacity(chunk_count);
        for c in 0..chunk_count {
            let chunk_start = c * FLIMG_CHUNK_SIZE;
            let chunk_end = ((c + 1) * FLIMG_CHUNK_SIZE).min(total_len);
            let hash_start = chunk_start.max(sec1_end);
            let slice = if hash_start < chunk_end {
                &file[hash_start..chunk_end]
            } else {
                &[]
            };
            chunk_checksums.push(flimg_chunk_checksum(c as u32, slice));
        }

        let sec1_off = section_entries[SectionId::ChunkChecksumTable as usize].byte_offset as usize;
        let chk_bytes = pod_slice_as_bytes(&chunk_checksums);
        file[sec1_off..sec1_off + chk_bytes.len()].copy_from_slice(chk_bytes);

        let mut header = FlimgHeader::zeroed();
        header.compiler_abi_hash = self.compiler_abi_hash;
        header.package_identity = self.package_identity;
        header.target_pointer_bits = self.target_pointer_bits;
        header.flags = self.flags;
        header.pkg_merkle_key = self.pkg_merkle_key;
        header.file_byte_len = total_len as u64;
        header.chunk_count = chunk_count as u32;
        header.sections = section_entries;
        header.chunk_table_checksum = flimg_header_checksum(chk_bytes);
        header.header_checksum = header.compute_header_checksum();

        file[0..FLIMG_PAGE_SIZE].copy_from_slice(&header.to_page_bytes());
        file
    }

    /// Write the `.flimg` image to a unique temporary file in `dest`'s parent directory,
    /// `sync_all()`, and atomically `rename()` onto `dest` (prevents `SIGBUS` UB).
    pub fn write_atomic(&mut self, dest: &Path) -> Result<[u8; 32], FlimgError> {
        let bytes = self.build_bytes();
        let digest = sha256_bytes(&bytes);
        write_bytes_atomic(dest, &bytes)?;
        Ok(digest)
    }

    /// Write the `.flimg` image to a content-addressed path `<cache_dir>/<hex[0..2]>/<hex>.flimg`
    /// using atomic rename (idempotent if already present).
    pub fn write_content_addressed(
        &mut self,
        cache_dir: &Path,
    ) -> Result<(PathBuf, [u8; 32]), FlimgError> {
        let bytes = self.build_bytes();
        let digest = sha256_bytes(&bytes);
        let hex = flurry_hash::hex_encode(&digest);
        let sub_dir = cache_dir.join(&hex[0..2]);
        fs::create_dir_all(&sub_dir)?;
        let dest = sub_dir.join(format!("{hex}.flimg"));
        let existing_valid = dest.exists()
            && MappedFlimg::open_standalone(&dest)
                .and_then(|m| m.verify_all_chunks())
                .is_ok();
        if !existing_valid {
            write_bytes_atomic(&dest, &bytes)?;
        }
        Ok((dest, digest))
    }

    fn encode_import_table(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(self.imported_pkgs.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.imported_decls.len() as u32).to_le_bytes());
        pad_to(&mut buf, 8);
        buf.extend_from_slice(pod_slice_as_bytes(&self.imported_pkgs));
        pad_to(&mut buf, 8);
        buf.extend_from_slice(pod_slice_as_bytes(&self.imported_decls));
        buf
    }

    fn encode_string_pool(&self) -> Vec<u8> {
        let mut offsets = Vec::with_capacity(self.strings.len() + 1);
        let mut utf8 = Vec::new();
        for s in &self.strings {
            offsets.push(utf8.len() as u32);
            utf8.extend_from_slice(s.as_bytes());
        }
        offsets.push(utf8.len() as u32);

        let mut buf = Vec::new();
        buf.extend_from_slice(&(self.strings.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(utf8.len() as u32).to_le_bytes());
        buf.extend_from_slice(pod_slice_as_bytes(&offsets));
        buf.extend_from_slice(&utf8);
        buf
    }

    fn encode_term_section(&self) -> Vec<u8> {
        assert_eq!(self.term_tags.len(), self.term_data.len());
        let mut buf = Vec::new();
        buf.extend_from_slice(&(self.term_tags.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.term_extra.len() as u32).to_le_bytes());
        buf.extend_from_slice(&self.structural_end.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(pod_slice_as_bytes(&self.term_tags));
        pad_to(&mut buf, 4);
        buf.extend_from_slice(pod_slice_as_bytes(&self.term_data));
        buf.extend_from_slice(pod_slice_as_bytes(&self.term_extra));
        buf
    }

    fn encode_decl_table(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(self.decls.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.decl_extra.len() as u32).to_le_bytes());
        pad_to(&mut buf, 8);
        buf.extend_from_slice(pod_slice_as_bytes(&self.decls));
        pad_to(&mut buf, 4);
        buf.extend_from_slice(pod_slice_as_bytes(&self.decl_extra));
        buf
    }

    fn encode_impl_swiss_table(&self) -> Vec<u8> {
        let mut flat_decls: Vec<u32> = Vec::new();
        let mut keyed = Vec::with_capacity(self.impl_buckets.len());
        for (trait_hash, head_hash, decls) in &self.impl_buckets {
            let start = flat_decls.len() as u32;
            flat_decls.extend_from_slice(decls);
            let h = hash_impl_key(*trait_hash, *head_hash);
            keyed.push((
                h,
                ImplSlotPod {
                    trait_hash: *trait_hash,
                    head_hash: *head_hash,
                    decl_start: start,
                    decl_len: decls.len() as u32,
                },
            ));
        }
        let (ctrl, slots, cap) = build_static_swiss_table(&keyed, ImplSlotPod::default());

        let mut blanket_decls = Vec::new();
        let mut blanket_entries = Vec::with_capacity(self.blankets.len());
        for (trait_hash, decls) in &self.blankets {
            let start = blanket_decls.len() as u32;
            blanket_decls.extend_from_slice(decls);
            blanket_entries.push(BlanketEntryPod {
                trait_hash: *trait_hash,
                decl_start: start,
                decl_len: decls.len() as u32,
            });
        }

        let mut buf = Vec::new();
        buf.extend_from_slice(&(cap as u32).to_le_bytes());
        buf.extend_from_slice(&(flat_decls.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(blanket_entries.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(blanket_decls.len() as u32).to_le_bytes());
        buf.extend_from_slice(&ctrl);
        pad_to(&mut buf, 8);
        buf.extend_from_slice(pod_slice_as_bytes(&slots));
        pad_to(&mut buf, 4);
        buf.extend_from_slice(pod_slice_as_bytes(&flat_decls));
        pad_to(&mut buf, 4);
        buf.extend_from_slice(pod_slice_as_bytes(&blanket_entries));
        pad_to(&mut buf, 4);
        buf.extend_from_slice(pod_slice_as_bytes(&blanket_decls));
        buf
    }

    fn encode_fn_summary_section(&self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(self.fn_summaries.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.summary_extra.len() as u32).to_le_bytes());
        pad_to(&mut buf, 4);
        for s in &self.fn_summaries {
            buf.extend_from_slice(&s.to_bytes());
        }
        buf.extend_from_slice(pod_slice_as_bytes(&self.summary_extra));
        buf
    }

    fn encode_dep_graph_section(&self) -> Vec<u8> {
        let Some(snap) = &self.dep_snapshot else {
            let hdr = CsrDepSnapshotHeader::default();
            return pod_as_bytes(&hdr).to_vec();
        };
        let mut buf = Vec::new();
        // Reserve 24-byte header.
        buf.resize(std::mem::size_of::<CsrDepSnapshotHeader>(), 0);
        for dep in &snap.dependees {
            buf.extend_from_slice(pod_slice_as_bytes(dep));
        }
        pad_to(&mut buf, 4);
        let offsets_byte_offset = buf.len() as u32;
        buf.extend_from_slice(pod_slice_as_bytes(&snap.offsets));
        pad_to(&mut buf, 4);
        let edges_byte_offset = buf.len() as u32;
        buf.extend_from_slice(pod_slice_as_bytes(&snap.edges));
        pad_to(&mut buf, 8);
        let status_bits_offset = buf.len() as u32;
        buf.extend_from_slice(pod_slice_as_bytes(&snap.status_words));

        let hdr = CsrDepSnapshotHeader {
            dependee_count: snap.dependees.len() as u32,
            edge_count: snap.edges.len() as u32,
            status_word_count: snap.status_words.len() as u32,
            offsets_byte_offset,
            edges_byte_offset,
            status_bits_offset,
        };
        buf[0..std::mem::size_of::<CsrDepSnapshotHeader>()].copy_from_slice(pod_as_bytes(&hdr));
        buf
    }

    fn encode_body_section(&self) -> Vec<u8> {
        let mut index = Vec::with_capacity(self.body_blobs.len());
        let mut blobs = Vec::new();
        for (local_decl, node_count, flags, raw) in &self.body_blobs {
            pad_to(&mut blobs, 8);
            let off = blobs.len() as u32;
            blobs.extend_from_slice(raw);
            index.push(BodySlicePod {
                local_decl: *local_decl,
                blob_offset: off,
                byte_len: raw.len() as u32,
                node_count: *node_count,
                flags: *flags,
                _pad: 0,
            });
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(&(index.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(blobs.len() as u32).to_le_bytes());
        pad_to(&mut buf, 8);
        buf.extend_from_slice(pod_slice_as_bytes(&index));
        pad_to(&mut buf, 8);
        buf.extend_from_slice(&blobs);
        buf
    }

    fn encode_cold_meta_section(&self, cold_path_indices: &[u32]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(cold_path_indices.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.cold_reflection_spans.len() as u32).to_le_bytes());
        buf.extend_from_slice(pod_slice_as_bytes(cold_path_indices));
        pad_to(&mut buf, 4);
        buf.extend_from_slice(pod_slice_as_bytes(&self.cold_reflection_spans));
        buf
    }
}

fn encode_export_swiss_table(items: &[(u64, ExportSlotPod)]) -> Vec<u8> {
    let (ctrl, slots, cap) = build_static_swiss_table(items, ExportSlotPod::default());
    let mut buf = Vec::new();
    buf.extend_from_slice(&(cap as u32).to_le_bytes());
    buf.extend_from_slice(&(items.len() as u32).to_le_bytes());
    buf.extend_from_slice(&ctrl);
    pad_to(&mut buf, 8);
    buf.extend_from_slice(pod_slice_as_bytes(&slots));
    buf
}

fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> Result<(), FlimgError> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".flimg.tmp.{pid}.{seq}");
    let tmp_path = parent.join(tmp_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(FlimgError::Io(e));
    }
    drop(file);

    if let Err(e) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(FlimgError::Io(e));
    }
    Ok(())
}

// ── Safe Read-Only `libc::mmap` / Small-Image Heap Region ───────────────────

/// `.flimg` files smaller than `16 KiB` are loaded into a 64-byte-aligned heap buffer instead of
/// pinning a persistent `MAP_PRIVATE` file VMA per tiny package image.
const SMALL_FLIMG_HEAP_THRESHOLD: usize = 16 * 1024;

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Align64Block([u8; 64]);

enum MmapRegion {
    Mmap {
        ptr: *mut libc::c_void,
        len: usize,
    },
    Heap {
        blocks: Box<[Align64Block]>,
        len: usize,
    },
}

// SAFETY: `MmapRegion` holds either an immutable read-only (`PROT_READ | MAP_PRIVATE`) file whose
// inode is published via atomic rename and never mutated in place, or an owned immutable heap copy.
unsafe impl Send for MmapRegion {}

unsafe impl Sync for MmapRegion {}

impl MmapRegion {
    fn map_readonly(path: &Path) -> Result<Self, FlimgError> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let len = meta.len() as usize;
        if len < FLIMG_PAGE_SIZE {
            return Err(FlimgError::TooSmall {
                actual: len,
                expected_min: FLIMG_PAGE_SIZE,
            });
        }
        if len < SMALL_FLIMG_HEAP_THRESHOLD {
            let block_count = len.div_ceil(64);
            let mut blocks = vec![Align64Block([0u8; 64]); block_count].into_boxed_slice();
            // SAFETY: `blocks` holds `block_count * 64 >= len` contiguous initialized bytes.
            let dst =
                unsafe { std::slice::from_raw_parts_mut(blocks.as_mut_ptr().cast::<u8>(), len) };
            std::io::Read::read_exact(&mut file, dst)?;
            return Ok(Self::Heap { blocks, len });
        }
        // SAFETY: Valid open fd, `len >= 16 KiB`, `PROT_READ | MAP_PRIVATE`, offset 0.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(FlimgError::MmapFailed(std::io::Error::last_os_error()));
        }
        Ok(Self::Mmap { ptr, len })
    }

    #[inline(always)]
    fn len(&self) -> usize {
        match self {
            Self::Mmap { len, .. } | Self::Heap { len, .. } => *len,
        }
    }

    #[inline(always)]
    fn is_mmap(&self) -> bool {
        matches!(self, Self::Mmap { .. })
    }

    #[inline(always)]
    fn as_bytes(&self) -> &[u8] {
        match self {
            // SAFETY: `ptr` is valid for `len` bytes until `Drop`.
            Self::Mmap { ptr, len } => unsafe {
                std::slice::from_raw_parts((*ptr) as *const u8, *len)
            },
            // SAFETY: `blocks` holds `>= len` contiguous initialized bytes.
            Self::Heap { blocks, len } => unsafe {
                std::slice::from_raw_parts(blocks.as_ptr().cast::<u8>(), *len)
            },
        }
    }
}

impl Drop for MmapRegion {
    fn drop(&mut self) {
        if let Self::Mmap { ptr, len } = *self
            && !ptr.is_null()
            && ptr != libc::MAP_FAILED
        {
            // SAFETY: Matches `libc::mmap` call in `map_readonly`.
            unsafe {
                libc::munmap(ptr, len);
            }
        }
    }
}

// ── Zero-Copy Demand-Verified `MappedFlimg` Reader ──────────────────────────

/// Safe zero-copy handle over an immutable content-addressed `.flimg` `mmap`
/// (`04-downstream-no-package.md` §4.2).
pub struct MappedFlimg {
    mmap: MmapRegion,
    header: FlimgHeader,
    /// End byte offset of Section 1 (padded to 4 KiB) used when hashing chunk 0.
    sec1_end: usize,
    /// 1 bit per 64 KiB chunk: 0 = unverified, 1 = verified against Section 1 checksum.
    verified_chunks: Box<[AtomicU64]>,
    /// Resolved `ImportTable` mapping (local import index -> live `Fcu` `DeclId`).
    bound_imports: Box<[DeclId]>,
    /// Local base `DeclId` assigned to this mounted package inside `Fcu`.
    local_decl_base: u32,
}

impl fmt::Debug for MappedFlimg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedFlimg")
            .field("file_len", &self.mmap.len())
            .field("uses_mmap", &self.mmap.is_mmap())
            .field("package_identity", &self.header.package_identity)
            .field("chunk_count", &self.header.chunk_count)
            .field("verified_chunks", &self.verified_chunk_count())
            .field("bound_imports_len", &self.bound_imports.len())
            .finish()
    }
}

impl MappedFlimg {
    /// Open an immutable `.flimg`, verify ONLY the 4 KiB header, section bounds, and
    /// `ChunkChecksumTable` (O(1), never touching cold sections!), and bind `ImportTable`
    /// against `fcu`.
    pub fn open_and_bind(path: &Path, fcu: &Fcu) -> Result<Self, FlimgError> {
        Self::open_and_bind_with_base(path, Some(fcu), 0)
    }

    /// Open a `.flimg` standalone (without binding imports to an `Fcu`, e.g. inspection/tests).
    pub fn open_standalone(path: &Path) -> Result<Self, FlimgError> {
        Self::open_and_bind_with_base(path, None, 0)
    }

    pub fn open_and_bind_with_base(
        path: &Path,
        fcu: Option<&Fcu>,
        local_decl_base: u32,
    ) -> Result<Self, FlimgError> {
        let mmap = MmapRegion::map_readonly(path)?;
        let all = mmap.as_bytes();
        if all.len() < FLIMG_PAGE_SIZE {
            return Err(FlimgError::FileLengthMismatch {
                header: FLIMG_PAGE_SIZE as u64,
                actual: all.len() as u64,
            });
        }

        // 1. Copy & validate 4 KiB header.
        let mut page = [0u8; FLIMG_PAGE_SIZE];
        page.copy_from_slice(&all[0..FLIMG_PAGE_SIZE]);
        // SAFETY: `FlimgHeader` is `#[repr(C, align(4096))]` Pod of exact size 4096.
        let header: FlimgHeader = unsafe { std::mem::transmute(page) };

        if header.magic != FLIMG_MAGIC {
            return Err(FlimgError::InvalidMagic(header.magic));
        }
        if header.format_version != FLIMG_FORMAT_VERSION {
            return Err(FlimgError::UnsupportedVersion(header.format_version));
        }
        if header.file_byte_len != all.len() as u64 {
            return Err(FlimgError::FileLengthMismatch {
                header: header.file_byte_len,
                actual: all.len() as u64,
            });
        }
        let expected_hdr_chk = header.compute_header_checksum();
        if expected_hdr_chk != header.header_checksum {
            return Err(FlimgError::HeaderChecksumMismatch);
        }

        // 2. Validate every section's 4 KiB alignment and bounds.
        for (idx, sec) in header.sections.iter().enumerate() {
            if sec.byte_offset % (FLIMG_PAGE_SIZE as u64) != 0 {
                return Err(FlimgError::MisalignedSection {
                    section: idx,
                    offset: sec.byte_offset,
                });
            }
            let end = sec.byte_offset.checked_add(sec.byte_len).ok_or(
                FlimgError::SectionOutOfBounds {
                    section: idx,
                    offset: sec.byte_offset,
                    len: sec.byte_len,
                },
            )?;
            if end > header.file_byte_len {
                return Err(FlimgError::SectionOutOfBounds {
                    section: idx,
                    offset: sec.byte_offset,
                    len: sec.byte_len,
                });
            }
        }

        // 3. Verify Section 1 (`ChunkChecksumTable`) integrity once at open.
        let sec1 = header.sections[SectionId::ChunkChecksumTable as usize];
        let expected_chunks = (header.file_byte_len as usize).div_ceil(FLIMG_CHUNK_SIZE);
        if header.chunk_count as usize != expected_chunks
            || sec1.byte_len != (expected_chunks * 8) as u64
        {
            return Err(FlimgError::CorruptSection("chunk table size mismatch"));
        }
        let sec1_slice =
            &all[sec1.byte_offset as usize..(sec1.byte_offset + sec1.byte_len) as usize];
        if flimg_header_checksum(sec1_slice) != header.chunk_table_checksum {
            return Err(FlimgError::ChunkTableChecksumMismatch);
        }
        let sec1_end =
            sec1.byte_offset as usize + align_up(sec1.byte_len as usize, FLIMG_PAGE_SIZE);

        let bitmap_words = expected_chunks.div_ceil(64);
        let mut verified = Vec::with_capacity(bitmap_words);
        for _ in 0..bitmap_words {
            verified.push(AtomicU64::new(0));
        }

        let mut mapped = Self {
            mmap,
            header,
            sec1_end,
            verified_chunks: verified.into_boxed_slice(),
            bound_imports: Box::new([]),
            local_decl_base,
        };

        if let Some(fcu) = fcu {
            mapped.bind_imports(fcu, local_decl_base)?;
        }
        Ok(mapped)
    }

    /// Bind a previously probed mapping to the live declaration table.
    /// Keep its verified chunks and the original backing file even if the
    /// cache slot has since been atomically replaced.
    pub fn bind_imports(&mut self, fcu: &Fcu, local_decl_base: u32) -> Result<(), FlimgError> {
        let imports = self.import_decls()?;
        let mut bound = Vec::with_capacity(imports.len());
        for entry in imports {
            let live = fcu
                .decls
                .lookup_by_stable_hash(StableDefHash128(entry.stable_def_hash))
                .unwrap_or(DeclId(entry.local_hint));
            bound.push(live);
        }
        self.bound_imports = bound.into_boxed_slice();
        self.local_decl_base = local_decl_base;
        Ok(())
    }

    #[inline]
    pub fn header(&self) -> &FlimgHeader {
        &self.header
    }

    #[inline]
    pub fn file_len(&self) -> usize {
        self.mmap.len()
    }

    #[inline]
    pub fn uses_mmap(&self) -> bool {
        self.mmap.is_mmap()
    }

    #[inline]
    pub fn chunk_count(&self) -> u32 {
        self.header.chunk_count
    }

    /// Count how many 64 KiB chunks have been faulted & verified so far (diagnostics & tests).
    pub fn verified_chunk_count(&self) -> u32 {
        self.verified_chunks
            .iter()
            .map(|w| w.load(Ordering::Acquire).count_ones())
            .sum()
    }

    /// Check if chunk `c` has been verified.
    #[inline]
    pub fn is_chunk_verified(&self, c: u32) -> bool {
        let word = (c as usize) / 64;
        let bit = (c as usize) % 64;
        if word >= self.verified_chunks.len() {
            return false;
        }
        (self.verified_chunks[word].load(Ordering::Acquire) & (1u64 << bit)) != 0
    }

    /// Verify every 64 KiB chunk checksum in the entire image.
    pub fn verify_all_chunks(&self) -> Result<(), FlimgError> {
        self.ensure_range_verified(0, self.header.file_byte_len)
    }

    /// Demand-verify every 64 KiB chunk overlapping `[byte_offset .. byte_offset + byte_len)`.
    ///
    /// Fast path: single atomic bitmap load per chunk (zero checksum work after first access).
    #[inline]
    pub fn ensure_range_verified(&self, byte_offset: u64, byte_len: u64) -> Result<(), FlimgError> {
        if byte_len == 0 {
            return Ok(());
        }
        let end = byte_offset
            .checked_add(byte_len)
            .ok_or(FlimgError::CorruptSection("range overflow"))?;
        if end > self.header.file_byte_len {
            return Err(FlimgError::CorruptSection("range exceeds file length"));
        }
        let first_chunk = (byte_offset as usize) / FLIMG_CHUNK_SIZE;
        let last_chunk = ((end as usize) - 1) / FLIMG_CHUNK_SIZE;

        for c in first_chunk..=last_chunk {
            let word_idx = c / 64;
            let bit_mask = 1u64 << (c % 64);
            if (self.verified_chunks[word_idx].load(Ordering::Acquire) & bit_mask) != 0 {
                continue;
            }
            self.verify_chunk_slow(c as u32)?;
            self.verified_chunks[word_idx].fetch_or(bit_mask, Ordering::Release);
        }
        Ok(())
    }

    #[cold]
    fn verify_chunk_slow(&self, chunk: u32) -> Result<(), FlimgError> {
        let all = self.mmap.as_bytes();
        let sec1 = self.header.sections[SectionId::ChunkChecksumTable as usize];
        let chk_table = bytes_to_pod_slice::<u64>(
            &all[sec1.byte_offset as usize..(sec1.byte_offset + sec1.byte_len) as usize],
            self.header.chunk_count as usize,
        )?;
        let expected = *chk_table
            .get(chunk as usize)
            .ok_or(FlimgError::OutOfBounds {
                what: "chunk",
                index: chunk,
                len: self.header.chunk_count,
            })?;

        let chunk_start = (chunk as usize) * FLIMG_CHUNK_SIZE;
        let chunk_end = (((chunk as usize) + 1) * FLIMG_CHUNK_SIZE).min(all.len());
        let hash_start = chunk_start.max(self.sec1_end);
        let slice = if hash_start < chunk_end {
            &all[hash_start..chunk_end]
        } else {
            &[]
        };
        let actual = flimg_chunk_checksum(chunk, slice);
        if actual != expected {
            return Err(FlimgError::ChunkChecksumMismatch { chunk });
        }
        Ok(())
    }

    fn verified_section(&self, id: SectionId) -> Result<&[u8], FlimgError> {
        let sec = self.header.sections[id as usize];
        self.ensure_range_verified(sec.byte_offset, sec.byte_len)?;
        let off = sec.byte_offset as usize;
        let len = sec.byte_len as usize;
        Ok(&self.mmap.as_bytes()[off..off + len])
    }

    /// Resolve a `1+31` position-independent disk declaration handle to a live `DeclId`.
    #[inline]
    pub fn resolve_disk_decl(&self, disk_id: u32) -> DeclId {
        if (disk_id & DISK_IMPORT_BIT) != 0 {
            let imp_idx = (disk_id & DISK_INDEX_MASK) as usize;
            self.bound_imports
                .get(imp_idx)
                .copied()
                .unwrap_or(DeclId(disk_id & DISK_INDEX_MASK))
        } else {
            DeclId(self.local_decl_base + disk_id)
        }
    }

    /// Read Section 2 (`ImportTable`) declarations.
    pub fn import_decls(&self) -> Result<&[ImportedDeclEntry], FlimgError> {
        let sec = self.verified_section(SectionId::ImportTable)?;
        if sec.len() < 8 {
            return Ok(&[]);
        }
        let pkg_count = read_u32_le(sec, 0)? as usize;
        let decl_count = read_u32_le(sec, 4)? as usize;
        let pkgs_off = align_up(8, 8);
        let pkgs_bytes = pkg_count
            .checked_mul(std::mem::size_of::<ImportedPkgEntry>())
            .ok_or(FlimgError::CorruptSection("import pkg overflow"))?;
        let decls_off = align_up(pkgs_off + pkgs_bytes, 8);
        if decls_off > sec.len() {
            return Err(FlimgError::CorruptSection("import decls out of bounds"));
        }
        bytes_to_pod_slice::<ImportedDeclEntry>(&sec[decls_off..], decl_count)
    }

    /// Pre-verified zero-copy view of Section 3 (`StringPool`) for bulk lookups.
    pub fn string_pool(&self) -> Result<FlimgStringPool<'_>, FlimgError> {
        let sec = self.verified_section(SectionId::StringPool)?;
        let str_count = read_u32_le(sec, 0)? as usize;
        let byte_len = read_u32_le(sec, 4)? as usize;
        let offsets = bytes_to_pod_slice::<u32>(&sec[8..], str_count + 1)?;
        let bytes_off = 8 + (str_count + 1) * 4;
        if bytes_off + byte_len > sec.len() {
            return Err(FlimgError::CorruptSection("string pool bytes truncated"));
        }
        Ok(FlimgStringPool {
            offsets,
            bytes: &sec[bytes_off..bytes_off + byte_len],
        })
    }

    /// Zero-copy UTF-8 string lookup from Section 3 (`StringPool`).
    pub fn string_at(&self, index: u32) -> Result<&str, FlimgError> {
        self.string_pool()?.get(index)
    }

    /// Zero-copy access to Section 4 (`TermSection`) raw SoA columns.
    pub fn term_section(&self) -> Result<(&[RawTag], &[u32], &[u32], u32), FlimgError> {
        let sec = self.verified_section(SectionId::TermSection)?;
        let term_count = read_u32_le(sec, 0)? as usize;
        let extra_count = read_u32_le(sec, 4)? as usize;
        let structural_end = read_u32_le(sec, 8)?;
        let tags_off = 16;
        let tags = bytes_to_pod_slice::<RawTag>(&sec[tags_off..], term_count)?;
        let data_off = align_up(tags_off + term_count, 4);
        let data = bytes_to_pod_slice::<u32>(&sec[data_off..], term_count)?;
        let extra_off = data_off + term_count * 4;
        let extra = bytes_to_pod_slice::<u32>(&sec[extra_off..], extra_count)?;
        Ok((tags, data, extra, structural_end))
    }

    /// Pre-verified zero-copy slice of all `DeclEntryPod`s in Section 5 (`DeclTable`).
    pub fn decl_entries(&self) -> Result<&[DeclEntryPod], FlimgError> {
        let sec = self.verified_section(SectionId::DeclTable)?;
        let decl_count = read_u32_le(sec, 0)? as usize;
        bytes_to_pod_slice::<DeclEntryPod>(&sec[8..], decl_count)
    }

    /// Zero-copy access to a `DeclEntryPod` in Section 5 (`DeclTable`).
    pub fn decl_entry(&self, local_decl: u32) -> Result<&DeclEntryPod, FlimgError> {
        let entries = self.decl_entries()?;
        entries
            .get(local_decl as usize)
            .ok_or(FlimgError::OutOfBounds {
                what: "decl",
                index: local_decl,
                len: entries.len() as u32,
            })
    }

    /// Zero-copy fixed-seed SwissTable lookup straight off `mmap` pages (`Section 6`)!
    pub fn lookup_export(&self, mod_local: u32, name: &str) -> Result<Option<DeclId>, FlimgError> {
        let sec = self.verified_section(SectionId::ExportSwissTable)?;
        let cap = read_u32_le(sec, 0)? as usize;
        if cap == 0 {
            return Ok(None);
        }
        let ctrl_off = 8;
        let ctrl_len = cap + SWISS_GROUP_WIDTH;
        if ctrl_off + ctrl_len > sec.len() {
            return Err(FlimgError::CorruptSection("export swiss ctrl truncated"));
        }
        let ctrl = &sec[ctrl_off..ctrl_off + ctrl_len];
        let slots_off = align_up(ctrl_off + ctrl_len, 8);
        let slots = bytes_to_pod_slice::<ExportSlotPod>(&sec[slots_off..], cap)?;

        let hash = hash_export_key(mod_local, name);
        let mut decode_err: Option<FlimgError> = None;
        let found = probe_swiss_ctrl(ctrl, cap, hash, |slot_idx| {
            let slot = slots[slot_idx];
            if slot.mod_local != mod_local {
                return false;
            }
            match self.string_at(slot.name_str_idx) {
                Ok(s) => s == name,
                Err(e) => {
                    decode_err = Some(e);
                    false
                }
            }
        });
        if let Some(e) = decode_err {
            return Err(e);
        }
        Ok(found.map(|slot_idx| self.resolve_disk_decl(slots[slot_idx].decl_disk_id)))
    }

    /// Zero-copy fixed-seed SwissTable impl lookup by `(StableDefHash128(Trait), StableDefHash128(Head))`
    /// straight off `mmap` pages (`Section 7`)!
    pub fn lookup_impl_slot(
        &self,
        trait_hash: [u8; 16],
        head_hash: [u8; 16],
    ) -> Result<&[u32], FlimgError> {
        let sec = self.verified_section(SectionId::ImplSwissTable)?;
        let cap = read_u32_le(sec, 0)? as usize;
        let decl_count = read_u32_le(sec, 4)? as usize;
        if cap == 0 {
            return Ok(&[]);
        }
        let ctrl_off = 16;
        let ctrl_len = cap + SWISS_GROUP_WIDTH;
        if ctrl_off + ctrl_len > sec.len() {
            return Err(FlimgError::CorruptSection("impl swiss ctrl truncated"));
        }
        let ctrl = &sec[ctrl_off..ctrl_off + ctrl_len];
        let slots_off = align_up(ctrl_off + ctrl_len, 8);
        let slots = bytes_to_pod_slice::<ImplSlotPod>(&sec[slots_off..], cap)?;
        let decls_off = align_up(slots_off + cap * std::mem::size_of::<ImplSlotPod>(), 4);
        let decls = bytes_to_pod_slice::<u32>(&sec[decls_off..], decl_count)?;

        let hash = hash_impl_key(trait_hash, head_hash);
        let Some(slot_idx) = probe_swiss_ctrl(ctrl, cap, hash, |i| {
            slots[i].trait_hash == trait_hash && slots[i].head_hash == head_hash
        }) else {
            return Ok(&[]);
        };
        let slot = slots[slot_idx];
        let start = slot.decl_start as usize;
        let end = start + slot.decl_len as usize;
        if end > decls.len() {
            return Err(FlimgError::CorruptSection("impl decl slice out of bounds"));
        }
        Ok(&decls[start..end])
    }

    /// Pre-verified zero-copy slice of all immutable 96B `FnVerificationSummary` entries (`Section 8`).
    pub fn fn_summaries(&self) -> Result<&[FnVerificationSummary], FlimgError> {
        let sec = self.verified_section(SectionId::FnSummarySection)?;
        let count = read_u32_le(sec, 0)? as usize;
        bytes_to_pod_slice::<FnVerificationSummary>(&sec[8..], count)
    }

    /// O(1) zero-copy borrow of a function's immutable 96B `FnVerificationSummary` (`Section 8`).
    pub fn fn_summary(&self, local_decl: u32) -> Result<&FnVerificationSummary, FlimgError> {
        let summaries = self.fn_summaries()?;
        summaries
            .get(local_decl as usize)
            .ok_or(FlimgError::OutOfBounds {
                what: "fn_summary",
                index: local_decl,
                len: summaries.len() as u32,
            })
    }

    /// Zero-copy borrow of `Section 9` (`DepGraphCsrSection`).
    pub fn dep_graph_csr(&self) -> Result<CsrDepView<'_>, FlimgError> {
        let sec = self.verified_section(SectionId::DepGraphCsrSection)?;
        let hdr_size = std::mem::size_of::<CsrDepSnapshotHeader>();
        if sec.len() < hdr_size {
            return Err(FlimgError::CorruptSection("dep csr header truncated"));
        }
        let hdr = bytes_to_pod_slice::<CsrDepSnapshotHeader>(&sec[0..hdr_size], 1)?[0];
        let dependees =
            bytes_to_pod_slice::<[u32; 4]>(&sec[hdr_size..], hdr.dependee_count as usize)?;
        let offsets = bytes_to_pod_slice::<u32>(
            &sec[hdr.offsets_byte_offset as usize..],
            (hdr.dependee_count as usize) + 1,
        )?;
        let edges = bytes_to_pod_slice::<u32>(
            &sec[hdr.edges_byte_offset as usize..],
            hdr.edge_count as usize,
        )?;
        let status_words = bytes_to_pod_slice::<u64>(
            &sec[hdr.status_bits_offset as usize..],
            hdr.status_word_count as usize,
        )?;
        Ok(CsrDepView {
            dependees,
            offsets,
            edges,
            status_words,
        })
    }

    /// Demand-paged zero-copy borrow of ONE function's raw `BodyIr` bytes (`Section 10`).
    ///
    /// Verifies and faults in ONLY the index entry and the 64 KiB chunk(s) overlapping
    /// that specific function's blob — never touching other cold functions!
    pub fn body_ir_bytes(&self, local_decl: u32) -> Result<Option<&[u8]>, FlimgError> {
        let sec_entry = self.header.sections[SectionId::BodyIndexAndIr as usize];
        if sec_entry.byte_len < 8 {
            return Ok(None);
        }
        // 1. Verify ONLY the 8-byte section header first.
        self.ensure_range_verified(sec_entry.byte_offset, 8)?;
        let base = sec_entry.byte_offset as usize;
        let all = self.mmap.as_bytes();
        let entry_count = read_u32_le(all, base)? as usize;
        let blob_bytes = read_u32_le(all, base + 4)? as usize;
        if entry_count == 0 {
            return Ok(None);
        }

        // 2. Verify ONLY the compact BodySlicePod index table (NOT the cold blobs!).
        let idx_off = base + 8;
        let idx_byte_len = entry_count
            .checked_mul(std::mem::size_of::<BodySlicePod>())
            .ok_or(FlimgError::CorruptSection("body index overflow"))?;
        self.ensure_range_verified(idx_off as u64, idx_byte_len as u64)?;
        let index =
            bytes_to_pod_slice::<BodySlicePod>(&all[idx_off..idx_off + idx_byte_len], entry_count)?;

        let Some(pod) = index.iter().find(|e| e.local_decl == local_decl) else {
            return Ok(None);
        };
        let blobs_base = align_up(idx_off + idx_byte_len, 8);
        let rel_start = pod.blob_offset as usize;
        let rel_end = rel_start
            .checked_add(pod.byte_len as usize)
            .ok_or(FlimgError::CorruptSection("body blob overflow"))?;
        if rel_end > blob_bytes || blobs_base + rel_end > base + sec_entry.byte_len as usize {
            return Err(FlimgError::CorruptSection("body blob out of bounds"));
        }

        // 3. Demand-verify ONLY the 64 KiB chunk(s) containing THIS function's BodyIr blob!
        let abs_start = blobs_base + rel_start;
        self.ensure_range_verified(abs_start as u64, pod.byte_len as u64)?;
        Ok(Some(&all[abs_start..abs_start + pod.byte_len as usize]))
    }

    /// Demand-paged zero-copy borrow of ONE function's `BodyIrRef<'_>` (`Section 10`).
    pub fn body_ir(&self, local_decl: u32) -> Result<Option<BodyIrRef<'_>>, FlimgError> {
        let Some(bytes) = self.body_ir_bytes(local_decl)? else {
            return Ok(None);
        };
        BodyIrRef::from_bytes(bytes)
            .map(Some)
            .map_err(|e| FlimgError::BodyDecodeError(format!("{e:?}")))
    }

    /// Verified Section 12 bytes, as hashed in the candidate filename and package key.
    pub fn build_observation_bytes(&self) -> Result<&[u8], FlimgError> {
        self.verified_section(SectionId::BuildObservationsSection)
    }

    /// Demand-paged read of Section 12 (`BuildObservationsSection`) for incremental revalidation.
    pub fn build_observations(&self) -> Result<Vec<BuildObservation>, FlimgError> {
        let sec = self.build_observation_bytes()?;
        decode_build_observations(sec).ok_or(FlimgError::CorruptSection(
            "invalid build observations section",
        ))
    }

    /// Demand-paged lookup of a declaration's cold canonical path (`Section 11`).
    pub fn cold_decl_path(&self, local_decl: u32) -> Result<Option<&str>, FlimgError> {
        let sec = self.verified_section(SectionId::ColdMetaSection)?;
        if sec.len() < 8 {
            return Ok(None);
        }
        let path_count = read_u32_le(sec, 0)? as usize;
        if (local_decl as usize) >= path_count {
            return Ok(None);
        }
        let indices = bytes_to_pod_slice::<u32>(&sec[8..], path_count)?;
        let str_idx = indices[local_decl as usize];
        if str_idx == u32::MAX {
            Ok(None)
        } else {
            self.string_at(str_idx).map(Some)
        }
    }
}

/// Pre-verified zero-copy view of Section 3 (`StringPool`).
#[derive(Clone, Copy)]
pub struct FlimgStringPool<'a> {
    offsets: &'a [u32],
    bytes: &'a [u8],
}

impl<'a> FlimgStringPool<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, index: u32) -> Result<&'a str, FlimgError> {
        let idx = index as usize;
        let str_count = self.len();
        if idx >= str_count {
            return Err(FlimgError::OutOfBounds {
                what: "string",
                index,
                len: str_count as u32,
            });
        }
        let start = self.offsets[idx] as usize;
        let end = self.offsets[idx + 1] as usize;
        if start > end || end > self.bytes.len() {
            return Err(FlimgError::CorruptSection("string offsets invalid"));
        }
        std::str::from_utf8(&self.bytes[start..end]).map_err(|_| FlimgError::InvalidUtf8 { index })
    }
}

/// Zero-copy borrowed view over `.flimg`'s `DepGraphCsrSection`.
pub struct CsrDepView<'a> {
    pub dependees: &'a [[u32; 4]],
    pub offsets: &'a [u32],
    pub edges: &'a [u32],
    pub status_words: &'a [u64],
}

impl CsrDepView<'_> {
    #[inline]
    pub fn for_each_depender<F: FnMut(UnitSlotIdx)>(&self, i: usize, f: F) {
        csr_for_each_depender(self.offsets, self.edges, i, f);
    }

    pub fn to_owned_snapshot(&self) -> CsrDepSnapshot {
        CsrDepSnapshot {
            dependees: self.dependees.to_vec(),
            offsets: self.offsets.to_vec(),
            edges: self.edges.to_vec(),
            status_words: self.status_words.to_vec(),
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<FlimgHeader>() == FLIMG_PAGE_SIZE);
    assert!(std::mem::align_of::<FlimgHeader>() == FLIMG_PAGE_SIZE);
    assert!(std::mem::size_of::<SectionEntry>() == 24);
    assert!(std::mem::size_of::<DeclEntryPod>() == 64);
    assert!(std::mem::size_of::<ExportSlotPod>() == 16);
    assert!(std::mem::size_of::<ImplSlotPod>() == 40);
    assert!(std::mem::size_of::<BodySlicePod>() == 24);
};

#[cfg(test)]
mod vma_tests {
    use super::*;

    #[test]
    fn small_flimg_uses_aligned_heap_and_large_uses_mmap() {
        let pid = std::process::id();
        let small_path = std::env::temp_dir().join(format!("luna_small_flimg_vma_{pid}.bin"));
        let large_path = std::env::temp_dir().join(format!("luna_large_flimg_vma_{pid}.bin"));

        let small_bytes: Vec<u8> = (0..(FLIMG_PAGE_SIZE * 2))
            .map(|i| (i & 0xFF) as u8)
            .collect();
        let large_bytes: Vec<u8> = (0..SMALL_FLIMG_HEAP_THRESHOLD)
            .map(|i| ((i.wrapping_mul(3)) & 0xFF) as u8)
            .collect();
        fs::write(&small_path, &small_bytes).unwrap();
        fs::write(&large_path, &large_bytes).unwrap();

        let small_reg = MmapRegion::map_readonly(&small_path).unwrap();
        assert!(!small_reg.is_mmap(), "< 16 KiB image must use heap backing");
        assert_eq!(small_reg.len(), small_bytes.len());
        assert_eq!(small_reg.as_bytes().as_ptr() as usize % 64, 0);
        assert_eq!(small_reg.as_bytes(), small_bytes.as_slice());

        let large_reg = MmapRegion::map_readonly(&large_path).unwrap();
        assert!(large_reg.is_mmap(), ">= 16 KiB image must use mmap backing");
        assert_eq!(large_reg.len(), large_bytes.len());
        assert_eq!(large_reg.as_bytes(), large_bytes.as_slice());

        drop(small_reg);
        drop(large_reg);
        let _ = fs::remove_file(&small_path);
        let _ = fs::remove_file(&large_path);
    }
}
