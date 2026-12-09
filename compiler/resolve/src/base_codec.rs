//! Compact binary codec for [`PackageSetBase`] (`ArtifactKind::ResolvedBase`).
//!
//! Layout (`FLRB` v1):
//! 1. Header: magic `b"FLRB"`, version `u32` (1)
//! 2. Deduplicated symbol table (`count: u32`, followed by length-prefixed UTF-8)
//! 3. Metadata: `source_end_pos`, `next_file_offset`, `next_scope_id`, `def_count`,
//!    `upstream_ids`, `roots`, `package_scopes`, `file_offsets`, `def_names`,
//!    `impls`, `file_scopes`, `negative_export_deps`
//! 4. Dense `Scope` array (matching `ScopeTree::raw_scopes()` indices 1:1)

use rustc_data_structures::fx::FxHashMap;
use rustc_span::{BytePos, DUMMY_SP, Span};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use symbol::{DefId, Symbol};

use crate::binding::{Binding, BindingKind, Visibility};
use crate::export_slot::NegativeExportDep;
use crate::ids::{AstNodeRef, ScopeId};
use crate::impl_directive::{ImplDirective, ImplKind};
use crate::import::ResolvedImport;
use crate::item_scope::{ClauseBinding, ItemScope};
use crate::module_builder::{ModuleTree, PackageSetBase};
use crate::scope::{Scope, ScopeKind, ScopeTree};

const MAGIC: [u8; 4] = *b"FLRB";

const VERSION: u32 = 1;

const MAX_COLLECTION_LEN: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseCodecError {
    InvalidMagic,
    UnsupportedVersion(u32),
    UnexpectedEof,
    InvalidTag(&'static str, u8),
    InvalidUtf8,
    InvalidSymbolIndex(u32),
    InvalidSpanBounds,
    LengthLimitExceeded(&'static str),
    TrailingBytes(usize),
}

impl std::fmt::Display for BaseCodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid FLRB magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported FLRB version {v}"),
            Self::UnexpectedEof => write!(f, "unexpected end of FLRB stream"),
            Self::InvalidTag(what, tag) => write!(f, "invalid FLRB {what} tag {tag}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in FLRB string table"),
            Self::InvalidSymbolIndex(idx) => write!(f, "out-of-bounds FLRB symbol index {idx}"),
            Self::InvalidSpanBounds => write!(f, "inverted FLRB span bounds"),
            Self::LengthLimitExceeded(what) => write!(f, "FLRB length limit exceeded for {what}"),
            Self::TrailingBytes(n) => write!(f, "FLRB stream has {n} trailing bytes"),
        }
    }
}

impl std::error::Error for BaseCodecError {}

struct Writer {
    buf: Vec<u8>,
    sym_map: FxHashMap<Symbol, u32>,
    sym_list: Vec<Symbol>,
}

impl Writer {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            sym_map: FxHashMap::default(),
            sym_list: Vec::with_capacity(2048),
        }
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_sym(&mut self, sym: Symbol) {
        let idx = if let Some(&idx) = self.sym_map.get(&sym) {
            idx
        } else {
            let idx = self.sym_list.len() as u32;
            self.sym_list.push(sym);
            self.sym_map.insert(sym, idx);
            idx
        };
        self.write_u32(idx);
    }

    #[inline]
    fn write_opt_sym(&mut self, sym: Option<Symbol>) {
        match sym {
            Some(s) => {
                self.write_bool(true);
                self.write_sym(s);
            }
            None => self.write_bool(false),
        }
    }

    #[inline]
    fn write_span(&mut self, span: Span) {
        if span == DUMMY_SP {
            self.write_bool(true);
        } else {
            self.write_bool(false);
            self.write_u32(span.lo().0);
            self.write_u32(span.hi().0);
        }
    }

    #[inline]
    fn write_def_id(&mut self, id: DefId) {
        self.write_u32(id.pkg);
        self.write_u32(id.index);
    }

    #[inline]
    fn write_ast_ref(&mut self, r: AstNodeRef) {
        self.write_u32(r.file.raw());
        self.write_u32(r.node);
    }

    #[inline]
    fn write_vis(&mut self, vis: Visibility) {
        let tag = match vis {
            Visibility::Public => 0,
            Visibility::Package => 1,
            Visibility::Private => 2,
        };
        self.write_u8(tag);
    }

    fn write_binding(&mut self, binding: &Binding) {
        match binding.kind {
            BindingKind::Definition(def, scope) => {
                self.write_u8(0);
                self.write_def_id(def);
                self.write_u32(scope.raw());
            }
            BindingKind::FnParam(r) => {
                self.write_u8(1);
                self.write_ast_ref(r);
            }
            BindingKind::ClauseParam(def, r) => {
                self.write_u8(2);
                self.write_def_id(def);
                self.write_ast_ref(r);
            }
            BindingKind::Local(r) => {
                self.write_u8(3);
                self.write_ast_ref(r);
            }
            BindingKind::ExpandedLocal(r, ord) => {
                self.write_u8(4);
                self.write_ast_ref(r);
                self.write_u32(ord);
            }
            BindingKind::LoopLabel(r) => {
                self.write_u8(5);
                self.write_ast_ref(r);
            }
        }
        self.write_vis(binding.vis);
        match binding.entry {
            Some((vis, scope)) => {
                self.write_bool(true);
                self.write_vis(vis);
                self.write_u32(scope.raw());
            }
            None => self.write_bool(false),
        }
    }

    fn write_resolved_import(&mut self, imp: &ResolvedImport) {
        match imp {
            ResolvedImport::Glob(scope) => {
                self.write_u8(0);
                self.write_u32(scope.raw());
            }
            ResolvedImport::Multi(scope, names) => {
                self.write_u8(1);
                self.write_u32(scope.raw());
                self.write_u32(names.len() as u32);
                for &sym in names {
                    self.write_sym(sym);
                }
            }
            ResolvedImport::Single(scope, name) => {
                self.write_u8(2);
                self.write_u32(scope.raw());
                self.write_sym(*name);
            }
            ResolvedImport::Alias {
                source_scope,
                original,
                alias,
            } => {
                self.write_u8(3);
                self.write_u32(source_scope.raw());
                self.write_sym(*original);
                self.write_sym(*alias);
            }
        }
    }

    fn write_item_scope(&mut self, items: &ItemScope) {
        if items.declarations().is_empty() {
            self.write_u32(0);
        } else {
            let mut decls: Vec<(Symbol, &Binding)> = items
                .declarations()
                .iter()
                .map(|(&sym, b)| (sym, b))
                .collect();
            decls.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
            self.write_u32(decls.len() as u32);
            for (sym, binding) in decls {
                self.write_sym(sym);
                self.write_binding(binding);
            }
        }

        if items.declaration_spans().is_empty() {
            self.write_u32(0);
        } else {
            let mut spans: Vec<(Symbol, Span)> = items
                .declaration_spans()
                .iter()
                .map(|(&sym, &sp)| (sym, sp))
                .collect();
            spans.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
            self.write_u32(spans.len() as u32);
            for (sym, sp) in spans {
                self.write_sym(sym);
                self.write_span(sp);
            }
        }

        self.write_u32(items.glob_entries.len() as u32);
        for &(scope, vis) in &items.glob_entries {
            self.write_u32(scope.raw());
            self.write_vis(vis);
        }

        if items.glob_candidates.is_empty() {
            self.write_u32(0);
        } else {
            let mut globs: Vec<(Symbol, &Vec<Binding>)> = items
                .glob_candidates
                .iter()
                .map(|(&sym, list)| (sym, list))
                .collect();
            globs.sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
            self.write_u32(globs.len() as u32);
            for (sym, list) in globs {
                self.write_sym(sym);
                self.write_u32(list.len() as u32);
                for b in list {
                    self.write_binding(b);
                }
            }
        }

        self.write_u32(items.imports().len() as u32);
        for imp in items.imports() {
            self.write_resolved_import(imp);
        }

        self.write_u32(items.reexports().len() as u32);
        for imp in items.reexports() {
            self.write_resolved_import(imp);
        }

        self.write_u32(items.clauses().len() as u32);
        for cb in items.clauses() {
            self.write_sym(cb.name);
            self.write_binding(&cb.binding);
        }
    }

    fn write_opt_sym_span_vec(&mut self, list: &Option<Vec<(Symbol, Span)>>) {
        match list {
            Some(items) => {
                self.write_bool(true);
                self.write_u32(items.len() as u32);
                for &(sym, sp) in items {
                    self.write_sym(sym);
                    self.write_span(sp);
                }
            }
            None => self.write_bool(false),
        }
    }

    fn write_scope(&mut self, scope: &Scope) {
        self.write_u32(scope.id.raw());
        let kind_tag = match scope.kind {
            ScopeKind::Package => 0,
            ScopeKind::Module => 1,
            ScopeKind::FnBody => 2,
            ScopeKind::TypeAlias => 3,
            ScopeKind::Newtype => 4,
            ScopeKind::Block => 5,
            ScopeKind::AdtBody => 6,
            ScopeKind::ImplBlock => 7,
            ScopeKind::TraitBody => 8,
            ScopeKind::Root => 9,
        };
        self.write_u8(kind_tag);
        match scope.parent {
            Some(p) => {
                self.write_bool(true);
                self.write_u32(p.raw());
            }
            None => self.write_bool(false),
        }
        self.write_opt_sym(scope.name);
        self.write_def_id(scope.owner_def);
        self.write_bool(scope.ordered);
        self.write_item_scope(&scope.items);
        self.write_opt_sym_span_vec(&scope.pattern_result_outputs);
        self.write_opt_sym_span_vec(&scope.test_template_context);
        self.write_opt_sym_span_vec(&scope.function_parameters);
        match &scope.function_body_context {
            Some((name, ports)) => {
                self.write_bool(true);
                self.write_sym(*name);
                self.write_u32(ports.len() as u32);
                for &(sym, sp) in ports {
                    self.write_sym(sym);
                    self.write_span(sp);
                }
            }
            None => self.write_bool(false),
        }
        self.write_u32(scope.staged_parameters.len() as u32);
        for &(r, def) in &scope.staged_parameters {
            self.write_ast_ref(r);
            self.write_def_id(def);
        }
        self.write_u32(scope.pattern_fn_arms.len() as u32);
        for &(r, def, sid) in &scope.pattern_fn_arms {
            self.write_ast_ref(r);
            self.write_def_id(def);
            self.write_u32(sid.raw());
        }
        match &scope.trait_parent_paths {
            Some(paths) => {
                self.write_bool(true);
                self.write_u32(paths.len() as u32);
                for path in paths {
                    self.write_u32(path.len() as u32);
                    for &(sym, sp) in path {
                        self.write_sym(sym);
                        self.write_span(sp);
                    }
                }
            }
            None => self.write_bool(false),
        }
        self.write_u32(scope.children.len() as u32);
        for &child in &scope.children {
            self.write_u32(child.raw());
        }
        match scope.block_site {
            Some(r) => {
                self.write_bool(true);
                self.write_ast_ref(r);
            }
            None => self.write_bool(false),
        }
    }

    fn finish(self) -> Vec<u8> {
        let mut sym_bytes = 4usize;
        for sym in &self.sym_list {
            sym_bytes += 4 + sym.as_str().len();
        }
        let mut out = Vec::with_capacity(8 + sym_bytes + self.buf.len());
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.sym_list.len() as u32).to_le_bytes());
        for sym in &self.sym_list {
            let bytes = sym.as_str().as_bytes();
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        out.extend_from_slice(&self.buf);
        out
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    symbols: Vec<Symbol>,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, BaseCodecError> {
        let mut reader = Self {
            bytes,
            pos: 0,
            symbols: Vec::new(),
        };
        let magic = reader.read_bytes(4)?;
        if magic != MAGIC {
            return Err(BaseCodecError::InvalidMagic);
        }
        let version = reader.read_u32()?;
        if version != VERSION {
            return Err(BaseCodecError::UnsupportedVersion(version));
        }
        let sym_count = reader.read_len("symbols")?;
        let mut symbols = Vec::with_capacity(sym_count);
        for _ in 0..sym_count {
            let len = reader.read_len("symbol string")?;
            let raw = reader.read_bytes(len)?;
            let text = std::str::from_utf8(raw).map_err(|_| BaseCodecError::InvalidUtf8)?;
            symbols.push(Symbol::intern(text));
        }
        reader.symbols = symbols;
        Ok(reader)
    }

    #[inline]
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], BaseCodecError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(BaseCodecError::UnexpectedEof)?;
        if end > self.bytes.len() {
            return Err(BaseCodecError::UnexpectedEof);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, BaseCodecError> {
        Ok(self.read_bytes(1)?[0])
    }

    #[inline]
    fn read_bool(&mut self) -> Result<bool, BaseCodecError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(BaseCodecError::InvalidTag("bool", tag)),
        }
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, BaseCodecError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_len(&mut self, what: &'static str) -> Result<usize, BaseCodecError> {
        let n = self.read_u32()? as usize;
        if n > MAX_COLLECTION_LEN {
            return Err(BaseCodecError::LengthLimitExceeded(what));
        }
        Ok(n)
    }

    #[inline]
    fn read_sym(&mut self) -> Result<Symbol, BaseCodecError> {
        let idx = self.read_u32()?;
        self.symbols
            .get(idx as usize)
            .copied()
            .ok_or(BaseCodecError::InvalidSymbolIndex(idx))
    }

    #[inline]
    fn read_opt_sym(&mut self) -> Result<Option<Symbol>, BaseCodecError> {
        if self.read_bool()? {
            Ok(Some(self.read_sym()?))
        } else {
            Ok(None)
        }
    }

    #[inline]
    fn read_span(&mut self) -> Result<Span, BaseCodecError> {
        if self.read_bool()? {
            Ok(DUMMY_SP)
        } else {
            let lo = self.read_u32()?;
            let hi = self.read_u32()?;
            if lo > hi {
                return Err(BaseCodecError::InvalidSpanBounds);
            }
            Ok(Span::new(BytePos(lo), BytePos(hi)))
        }
    }

    #[inline]
    fn read_def_id(&mut self) -> Result<DefId, BaseCodecError> {
        let pkg = self.read_u32()?;
        let index = self.read_u32()?;
        Ok(DefId::new(pkg, index))
    }

    #[inline]
    fn read_ast_ref(&mut self) -> Result<AstNodeRef, BaseCodecError> {
        let file = vfs::FileId::from_raw(self.read_u32()?);
        let node = self.read_u32()?;
        Ok(AstNodeRef::new(file, node))
    }

    #[inline]
    fn read_vis(&mut self) -> Result<Visibility, BaseCodecError> {
        match self.read_u8()? {
            0 => Ok(Visibility::Public),
            1 => Ok(Visibility::Package),
            2 => Ok(Visibility::Private),
            tag => Err(BaseCodecError::InvalidTag("Visibility", tag)),
        }
    }

    fn read_binding(&mut self) -> Result<Binding, BaseCodecError> {
        let kind = match self.read_u8()? {
            0 => BindingKind::Definition(self.read_def_id()?, ScopeId::new(self.read_u32()?)),
            1 => BindingKind::FnParam(self.read_ast_ref()?),
            2 => BindingKind::ClauseParam(self.read_def_id()?, self.read_ast_ref()?),
            3 => BindingKind::Local(self.read_ast_ref()?),
            4 => BindingKind::ExpandedLocal(self.read_ast_ref()?, self.read_u32()?),
            5 => BindingKind::LoopLabel(self.read_ast_ref()?),
            tag => return Err(BaseCodecError::InvalidTag("BindingKind", tag)),
        };
        let vis = self.read_vis()?;
        let entry = if self.read_bool()? {
            Some((self.read_vis()?, ScopeId::new(self.read_u32()?)))
        } else {
            None
        };
        Ok(Binding { kind, vis, entry })
    }

    fn read_resolved_import(&mut self) -> Result<ResolvedImport, BaseCodecError> {
        match self.read_u8()? {
            0 => Ok(ResolvedImport::Glob(ScopeId::new(self.read_u32()?))),
            1 => {
                let scope = ScopeId::new(self.read_u32()?);
                let len = self.read_len("Multi import names")?;
                let mut names = Vec::with_capacity(len);
                for _ in 0..len {
                    names.push(self.read_sym()?);
                }
                Ok(ResolvedImport::Multi(scope, names))
            }
            2 => Ok(ResolvedImport::Single(
                ScopeId::new(self.read_u32()?),
                self.read_sym()?,
            )),
            3 => Ok(ResolvedImport::Alias {
                source_scope: ScopeId::new(self.read_u32()?),
                original: self.read_sym()?,
                alias: self.read_sym()?,
            }),
            tag => Err(BaseCodecError::InvalidTag("ResolvedImport", tag)),
        }
    }

    fn read_item_scope(&mut self) -> Result<ItemScope, BaseCodecError> {
        let decl_len = self.read_len("declarations")?;
        let mut declarations = FxHashMap::with_capacity_and_hasher(decl_len, Default::default());
        for _ in 0..decl_len {
            let sym = self.read_sym()?;
            let binding = self.read_binding()?;
            declarations.insert(sym, binding);
        }

        let span_len = self.read_len("declaration_spans")?;
        let mut declaration_spans =
            FxHashMap::with_capacity_and_hasher(span_len, Default::default());
        for _ in 0..span_len {
            let sym = self.read_sym()?;
            let sp = self.read_span()?;
            declaration_spans.insert(sym, sp);
        }

        let ge_len = self.read_len("glob_entries")?;
        let mut glob_entries = Vec::with_capacity(ge_len);
        for _ in 0..ge_len {
            let scope = ScopeId::new(self.read_u32()?);
            let vis = self.read_vis()?;
            glob_entries.push((scope, vis));
        }

        let gc_len = self.read_len("glob_candidates")?;
        let mut glob_candidates = FxHashMap::with_capacity_and_hasher(gc_len, Default::default());
        for _ in 0..gc_len {
            let sym = self.read_sym()?;
            let list_len = self.read_len("glob_candidate list")?;
            let mut list = Vec::with_capacity(list_len);
            for _ in 0..list_len {
                list.push(self.read_binding()?);
            }
            glob_candidates.insert(sym, list);
        }

        let imp_len = self.read_len("imports")?;
        let mut imports = Vec::with_capacity(imp_len);
        for _ in 0..imp_len {
            imports.push(self.read_resolved_import()?);
        }

        let reexp_len = self.read_len("reexports")?;
        let mut reexports = Vec::with_capacity(reexp_len);
        for _ in 0..reexp_len {
            reexports.push(self.read_resolved_import()?);
        }

        let clause_len = self.read_len("clauses")?;
        let mut clauses = Vec::with_capacity(clause_len);
        for _ in 0..clause_len {
            let name = self.read_sym()?;
            let binding = self.read_binding()?;
            clauses.push(ClauseBinding { name, binding });
        }

        Ok(ItemScope::from_parts(
            declarations,
            declaration_spans,
            glob_entries,
            glob_candidates,
            imports,
            reexports,
            clauses,
        ))
    }

    fn read_opt_sym_span_vec(&mut self) -> Result<Option<Vec<(Symbol, Span)>>, BaseCodecError> {
        if !self.read_bool()? {
            return Ok(None);
        }
        let len = self.read_len("sym_span_vec")?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push((self.read_sym()?, self.read_span()?));
        }
        Ok(Some(out))
    }

    fn read_scope(&mut self) -> Result<Scope, BaseCodecError> {
        let id = ScopeId::new(self.read_u32()?);
        let kind = match self.read_u8()? {
            0 => ScopeKind::Package,
            1 => ScopeKind::Module,
            2 => ScopeKind::FnBody,
            3 => ScopeKind::TypeAlias,
            4 => ScopeKind::Newtype,
            5 => ScopeKind::Block,
            6 => ScopeKind::AdtBody,
            7 => ScopeKind::ImplBlock,
            8 => ScopeKind::TraitBody,
            9 => ScopeKind::Root,
            tag => return Err(BaseCodecError::InvalidTag("ScopeKind", tag)),
        };
        let parent = if self.read_bool()? {
            Some(ScopeId::new(self.read_u32()?))
        } else {
            None
        };
        let name = self.read_opt_sym()?;
        let owner_def = self.read_def_id()?;
        let ordered = self.read_bool()?;
        let items = self.read_item_scope()?;
        let pattern_result_outputs = self.read_opt_sym_span_vec()?;
        let test_template_context = self.read_opt_sym_span_vec()?;
        let function_parameters = self.read_opt_sym_span_vec()?;
        let function_body_context = if self.read_bool()? {
            let sym = self.read_sym()?;
            let len = self.read_len("function_body_context ports")?;
            let mut ports = Vec::with_capacity(len);
            for _ in 0..len {
                ports.push((self.read_sym()?, self.read_span()?));
            }
            Some((sym, ports))
        } else {
            None
        };
        let sp_len = self.read_len("staged_parameters")?;
        let mut staged_parameters = Vec::with_capacity(sp_len);
        for _ in 0..sp_len {
            staged_parameters.push((self.read_ast_ref()?, self.read_def_id()?));
        }
        let pfa_len = self.read_len("pattern_fn_arms")?;
        let mut pattern_fn_arms = Vec::with_capacity(pfa_len);
        for _ in 0..pfa_len {
            pattern_fn_arms.push((
                self.read_ast_ref()?,
                self.read_def_id()?,
                ScopeId::new(self.read_u32()?),
            ));
        }
        let trait_parent_paths = if self.read_bool()? {
            let paths_len = self.read_len("trait_parent_paths")?;
            let mut paths = Vec::with_capacity(paths_len);
            for _ in 0..paths_len {
                let seg_len = self.read_len("trait_parent_path segments")?;
                let mut segs = Vec::with_capacity(seg_len);
                for _ in 0..seg_len {
                    segs.push((self.read_sym()?, self.read_span()?));
                }
                paths.push(segs);
            }
            Some(paths)
        } else {
            None
        };
        let ch_len = self.read_len("children")?;
        let mut children = Vec::with_capacity(ch_len);
        for _ in 0..ch_len {
            children.push(ScopeId::new(self.read_u32()?));
        }
        let block_site = if self.read_bool()? {
            Some(self.read_ast_ref()?)
        } else {
            None
        };
        Ok(Scope {
            id,
            kind,
            parent,
            name,
            owner_def,
            ordered,
            items,
            pattern_result_outputs,
            test_template_context,
            function_parameters,
            function_body_context,
            staged_parameters,
            pattern_fn_arms,
            trait_parent_paths,
            children,
            block_site,
        })
    }
}

/// Encode a resolved error-free upstream [`PackageSetBase`] into a deterministic
/// binary snapshot.
pub fn encode_package_set_base(base: &PackageSetBase) -> Vec<u8> {
    let mut w = Writer::new();
    w.write_u32(base.source_end_pos);
    w.write_u32(base.next_file_offset);
    w.write_u32(base.next_scope_id);
    w.write_u32(base.tree.def_count);

    w.write_u32(base.upstream_ids.len() as u32);
    for &id in &base.upstream_ids {
        w.write_u32(id);
    }

    let mut roots: Vec<(u32, ScopeId)> = base.roots.iter().map(|(&k, &v)| (k, v)).collect();
    roots.sort_by_key(|(k, _)| *k);
    w.write_u32(roots.len() as u32);
    for (k, v) in roots {
        w.write_u32(k);
        w.write_u32(v.raw());
    }

    let mut pkg_scopes: Vec<(u32, ScopeId)> =
        base.package_scopes.iter().map(|(&k, &v)| (k, v)).collect();
    pkg_scopes.sort_by_key(|(k, _)| *k);
    w.write_u32(pkg_scopes.len() as u32);
    for (k, v) in pkg_scopes {
        w.write_u32(k);
        w.write_u32(v.raw());
    }

    let mut file_offsets: Vec<(u32, u32)> =
        base.file_offsets.iter().map(|(&k, &v)| (k, v)).collect();
    file_offsets.sort_by_key(|(k, _)| *k);
    w.write_u32(file_offsets.len() as u32);
    for (k, v) in file_offsets {
        w.write_u32(k);
        w.write_u32(v);
    }

    let mut def_names: Vec<(DefId, Symbol)> =
        base.tree.def_names.iter().map(|(&k, &v)| (k, v)).collect();
    def_names.sort_by_key(|(k, _)| (k.pkg, k.index));
    w.write_u32(def_names.len() as u32);
    for (k, v) in def_names {
        w.write_def_id(k);
        w.write_sym(v);
    }

    w.write_u32(base.tree.impls.len() as u32);
    for imp in &base.tree.impls {
        w.write_def_id(imp.def_id);
        w.write_u32(imp.owner_scope.raw());
        w.write_u32(imp.impl_scope.raw());
        let kind_tag = match imp.kind {
            ImplKind::Inherent => 0,
            ImplKind::TraitImpl => 1,
            ImplKind::Derivation => 2,
        };
        w.write_u8(kind_tag);
        w.write_opt_sym(imp.name);
        w.write_vis(imp.visibility);
        w.write_u32(imp.ast_node);
        w.write_u32(imp.file_id.raw());
        w.write_span(imp.span);
    }

    let mut file_scopes: Vec<(u32, ScopeId)> = base
        .tree
        .file_scopes
        .iter()
        .map(|(&k, &v)| (k.raw(), v))
        .collect();
    file_scopes.sort_by_key(|(k, _)| *k);
    w.write_u32(file_scopes.len() as u32);
    for (f, s) in file_scopes {
        w.write_u32(f);
        w.write_u32(s.raw());
    }

    let neg = &base.tree.scope_tree.negative_export_deps;
    w.write_u32(neg.len() as u32);
    for (&consumer, deps) in neg {
        w.write_u32(consumer.raw());
        w.write_u32(deps.len() as u32);
        for dep in deps {
            w.write_u32(dep.source_module.raw());
            w.write_sym(dep.name);
        }
    }

    let raw_scopes = base.tree.scope_tree.raw_scopes();
    w.write_u32(raw_scopes.len() as u32);
    for scope in raw_scopes {
        w.write_scope(scope);
    }

    w.finish()
}

/// Decode a [`PackageSetBase`] binary snapshot previously produced by
/// [`encode_package_set_base`].
pub fn decode_package_set_base(bytes: &[u8]) -> Result<PackageSetBase, BaseCodecError> {
    let mut r = Reader::new(bytes)?;
    let source_end_pos = r.read_u32()?;
    let next_file_offset = r.read_u32()?;
    let next_scope_id = r.read_u32()?;
    let def_count = r.read_u32()?;

    let up_len = r.read_len("upstream_ids")?;
    let mut upstream_ids = Vec::with_capacity(up_len);
    for _ in 0..up_len {
        upstream_ids.push(r.read_u32()?);
    }

    let roots_len = r.read_len("roots")?;
    let mut roots = HashMap::with_capacity(roots_len);
    for _ in 0..roots_len {
        roots.insert(r.read_u32()?, ScopeId::new(r.read_u32()?));
    }

    let ps_len = r.read_len("package_scopes")?;
    let mut package_scopes = HashMap::with_capacity(ps_len);
    for _ in 0..ps_len {
        package_scopes.insert(r.read_u32()?, ScopeId::new(r.read_u32()?));
    }

    let fo_len = r.read_len("file_offsets")?;
    let mut file_offsets = HashMap::with_capacity(fo_len);
    for _ in 0..fo_len {
        file_offsets.insert(r.read_u32()?, r.read_u32()?);
    }

    let dn_len = r.read_len("def_names")?;
    let mut def_names = HashMap::with_capacity(dn_len);
    for _ in 0..dn_len {
        def_names.insert(r.read_def_id()?, r.read_sym()?);
    }

    let impl_len = r.read_len("impls")?;
    let mut impls = Vec::with_capacity(impl_len);
    for _ in 0..impl_len {
        let def_id = r.read_def_id()?;
        let owner_scope = ScopeId::new(r.read_u32()?);
        let impl_scope = ScopeId::new(r.read_u32()?);
        let kind = match r.read_u8()? {
            0 => ImplKind::Inherent,
            1 => ImplKind::TraitImpl,
            2 => ImplKind::Derivation,
            tag => return Err(BaseCodecError::InvalidTag("ImplKind", tag)),
        };
        let name = r.read_opt_sym()?;
        let visibility = r.read_vis()?;
        let ast_node = r.read_u32()?;
        let file_id = vfs::FileId::from_raw(r.read_u32()?);
        let span = r.read_span()?;
        impls.push(ImplDirective {
            def_id,
            owner_scope,
            impl_scope,
            kind,
            name,
            visibility,
            ast_node,
            file_id,
            span,
        });
    }

    let fs_len = r.read_len("file_scopes")?;
    let mut file_scopes = HashMap::with_capacity(fs_len);
    for _ in 0..fs_len {
        file_scopes.insert(
            vfs::FileId::from_raw(r.read_u32()?),
            ScopeId::new(r.read_u32()?),
        );
    }

    let neg_len = r.read_len("negative_export_deps")?;
    let mut negative_export_deps: BTreeMap<ScopeId, BTreeSet<NegativeExportDep>> = BTreeMap::new();
    for _ in 0..neg_len {
        let consumer = ScopeId::new(r.read_u32()?);
        let dep_len = r.read_len("negative_export_deps entries")?;
        let mut set = BTreeSet::new();
        for _ in 0..dep_len {
            let source_module = ScopeId::new(r.read_u32()?);
            let name = r.read_sym()?;
            set.insert(NegativeExportDep::new(source_module, name));
        }
        negative_export_deps.insert(consumer, set);
    }

    let scopes_len = r.read_len("scopes")?;
    let mut scopes = Vec::with_capacity(scopes_len);
    for _ in 0..scopes_len {
        scopes.push(r.read_scope()?);
    }

    if r.pos != r.bytes.len() {
        return Err(BaseCodecError::TrailingBytes(r.bytes.len() - r.pos));
    }

    let scope_tree = ScopeTree::from_raw_scopes(scopes, negative_export_deps);
    let tree = ModuleTree {
        scope_tree,
        def_names,
        def_count,
        impls,
        errors: Vec::new(),
        file_scopes,
    };
    Ok(PackageSetBase {
        tree,
        roots,
        package_scopes,
        file_offsets,
        next_file_offset,
        next_scope_id,
        upstream_ids,
        source_end_pos,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module_builder::{
        DependencyEdge, build_package_set_base, build_package_set_with_preludes,
        extend_package_set_with_downstream,
    };
    use diagnostic::DiagnosticContext;
    use rustc_span::FileName;
    use rustc_span::source_map::{FilePathMapping, SourceMap};
    use std::path::PathBuf;

    fn make_vfs(sm: &SourceMap, name: &str, files: &[(&str, &str)]) -> vfs::Vfs {
        let mut v = vfs::Vfs::new(name, PathBuf::from(name));
        for &(rel, src) in files {
            let sf = sm.new_source_file(FileName::Custom(format!("{name}/{rel}")), src.to_string());
            v.add_file(PathBuf::from(rel), sf);
        }
        v
    }

    #[test]
    fn resolved_base_codec_roundtrip_corruption_and_extension_parity() {
        let sm = SourceMap::new(FilePathMapping::empty());
        let diag = DiagnosticContext::new(&sm);

        let up_files = &[(
            "lib.fl",
            "pub struct Item { x: u32 }\npub trait Show { fn show(self) -> u32; }\npub mod prelude { pub use .Item; pub use .Show; }\n",
        )];
        let down_files = &[(
            "main.fl",
            "use builtin.Item;\nfn main() -> Item { Item { x: 1 } }\n",
        )];

        let mut up_full = make_vfs(&sm, "builtin", up_files);
        let mut down_full = make_vfs(&sm, "app", down_files);
        let deps = vec![DependencyEdge {
            requester: 0,
            alias: "builtin".into(),
            provider: 1,
        }];
        let mut full_pkgs = vec![(1u32, &mut up_full), (0u32, &mut down_full)];
        let full =
            build_package_set_with_preludes(&sm, &diag, &mut full_pkgs, &deps, Some(1), &[1])
                .expect("full package set");

        let mut up_inc = make_vfs(&sm, "builtin", up_files);
        let end_pos = sm.files().last().map_or(0, |f| {
            f.start_pos
                .0
                .saturating_add(f.src.as_deref().map_or(0, |s| s.len() as u32))
        });
        let mut down_inc = make_vfs(&sm, "app", down_files);
        let mut up_pkgs = vec![(1u32, &mut up_inc)];
        let base = build_package_set_base(&sm, &diag, &mut up_pkgs, &[], Some(1), &[1], end_pos)
            .expect("upstream base");
        assert!(base.tree.errors.is_empty());

        let encoded = encode_package_set_base(&base);
        let decoded = decode_package_set_base(&encoded).expect("decode base");
        // Deterministic encoding.
        assert_eq!(encode_package_set_base(&decoded), encoded);
        // Corruption rejection.
        let mut bad_magic = encoded.clone();
        bad_magic[0] ^= 0xff;
        assert!(decode_package_set_base(&bad_magic).is_err());
        assert!(decode_package_set_base(&encoded[..encoded.len() - 1]).is_err());

        let mut down_pkgs = vec![(0u32, &mut down_inc)];
        let extended = extend_package_set_with_downstream(
            decoded,
            &sm,
            &diag,
            &mut down_pkgs,
            &deps,
            Some(1),
            &[1],
        )
        .expect("extended package set");

        assert!(extended.tree.errors.is_empty());
        assert_eq!(extended.tree.def_count, full.tree.def_count);
        assert_eq!(extended.tree.def_names, full.tree.def_names);
        assert_eq!(extended.tree.file_scopes, full.tree.file_scopes);
        assert_eq!(extended.file_offsets, full.file_offsets);
        assert_eq!(extended.package_scopes, full.package_scopes);
        assert_eq!(extended.tree.dump_scope_tree(), full.tree.dump_scope_tree());
        assert_eq!(
            extended.tree.export_slots().to_string(),
            full.tree.export_slots().to_string()
        );
    }
}
