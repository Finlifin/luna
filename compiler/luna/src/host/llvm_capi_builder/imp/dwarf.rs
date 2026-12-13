//! Per-module LLVM-C debug builder. All metadata belongs to the active
//! context. Only enabled builds resolve these optional LLVM 21 entry points.
use super::*;
use crate::debug_info::{DebugLevel, Sources, function_start};
use semantic_pool::Primitive;
use std::path::Path;

type Md = *mut c_void;

type Di = *mut c_void;

type Str = *const c_char;

macro_rules! api{
    ($($field:ident : $name:literal ($($arg:ty),*) -> $ret:ty),* $(,)?)=>{
        struct Api{ $( $field:unsafe extern "C" fn($($arg),*)->$ret, )* }
        impl Api{
            fn load(engine:&LlvmBuilderEngine)->Result<Self,String>{
                // SAFETY: signatures from llvm-c/{Core,DebugInfo}.h. The engine
                // keeps its shared object loaded for the process lifetime.
                Ok(Self{$(
                    $field:unsafe{resolve_symbol(engine.handle,$name)}.ok_or_else(||
                        format!("LLVM {} lacks required debug API {:?}",engine.major_version,$name))?,
                )*})
            }
        }
    }
}

api! {
    create:c"LLVMCreateDIBuilder"(LLVMModuleRef)->Di,
    finalize:c"LLVMDIBuilderFinalize"(Di)->(),
    dispose:c"LLVMDisposeDIBuilder"(Di)->(),
    version:c"LLVMDebugMetadataVersion"()->u32,
    flag:c"LLVMAddModuleFlag"(LLVMModuleRef,u32,Str,usize,Md)->(),
    as_metadata:c"LLVMValueAsMetadata"(LLVMValueRef)->Md,
    file:c"LLVMDIBuilderCreateFile"(Di,Str,usize,Str,usize)->Md,
    cu:c"LLVMDIBuilderCreateCompileUnit"(Di,u32,Md,Str,usize,i32,Str,usize,u32,Str,usize,u32,u32,i32,i32,Str,usize,Str,usize)->Md,
    scalar:c"LLVMDIBuilderCreateBasicType"(Di,Str,usize,u64,u32,u32)->Md,
    signature:c"LLVMDIBuilderCreateSubroutineType"(Di,Md,*mut Md,u32,u32)->Md,
    function:c"LLVMDIBuilderCreateFunction"(Di,Md,Str,usize,Str,usize,Md,u32,Md,i32,i32,u32,u32,i32)->Md,
    attach:c"LLVMSetSubprogram"(LLVMValueRef,Md)->(),
    location:c"LLVMDIBuilderCreateDebugLocation"(LLVMContextRef,u32,u32,Md,Md)->Md,
    set_location:c"LLVMSetCurrentDebugLocation2"(LLVMBuilderRef,Md)->(),
    expression:c"LLVMDIBuilderCreateExpression"(Di,*mut u64,usize)->Md,
    param:c"LLVMDIBuilderCreateParameterVariable"(Di,Md,Str,usize,u32,Md,u32,Md,i32,u32)->Md,
    local:c"LLVMDIBuilderCreateAutoVariable"(Di,Md,Str,usize,Md,u32,Md,i32,u32,u32)->Md,
    block:c"LLVMDIBuilderCreateLexicalBlock"(Di,Md,Md,u32,u32)->Md,
    value:c"LLVMDIBuilderInsertDbgValueRecordAtEnd"(Di,LLVMValueRef,Md,Md,Md,LLVMBasicBlockRef)->Md,
    declare:c"LLVMDIBuilderInsertDeclareRecordAtEnd"(Di,LLVMValueRef,Md,Md,Md,LLVMBasicBlockRef)->Md,
}

pub(super) struct Session {
    api: Api,
    engine: &'static LlvmBuilderEngine,
    di: Di,
    ctx: LLVMContextRef,
    builder: LLVMBuilderRef,
    sources: Sources,
    full: bool,
    optimized: i32,
    files: HashMap<String, Md>,
    scopes: Vec<Md>,
    scope: Md,
    file: Md,
    path: String,
    start: u32,
    pos: u32,
    line: u32,
    loc: Md,
}

impl Session {
    pub(super) fn new(
        m: &ActiveModule,
        options: &LlvmBuilderOptions,
        fcu: &Fcu,
    ) -> Result<Self, String> {
        let api = Api::load(m.engine)?;
        // SAFETY: ActiveModule disposes this session before its builders and module.
        let di = unsafe {
            let di = (api.create)(m.module);
            if di.is_null() {
                return Err("LLVMCreateDIBuilder failed".into());
            }
            let ty = (m.engine.sym.int_type_in_context)(m.context, 32);
            for (name, v) in [
                ("Debug Info Version", (api.version)()),
                ("Dwarf Version", 5),
            ] {
                let value = (m.engine.sym.const_int)(ty, v.into(), 0);
                // LLVMModuleFlagBehaviorWarning
                (api.flag)(
                    m.module,
                    1,
                    name.as_ptr().cast(),
                    name.len(),
                    (api.as_metadata)(value),
                );
            }
            di
        };
        Ok(Self {
            api,
            di,
            engine: m.engine,
            ctx: m.context,
            builder: m.builder,
            sources: options.debug.sources(fcu),
            full: options.debug.level == DebugLevel::Full,
            optimized: i32::from(options.opt_level != FcuOptLevel::O0),
            files: HashMap::new(),
            scopes: vec![],
            scope: null_mut(),
            file: null_mut(),
            path: String::new(),
            start: 0,
            pos: 0,
            line: 0,
            loc: null_mut(),
        })
    }

    pub(super) fn clear_builder(&self, builder: LLVMBuilderRef) {
        unsafe {
            (self.api.set_location)(builder, null_mut());
        }
    }

    pub(super) fn clear(&mut self) {
        self.scopes.clear();
        self.scope = null_mut();
        self.pos = 0;
        self.loc = null_mut();
        unsafe {
            (self.api.set_location)(self.builder, null_mut());
        }
    }

    fn ty(&self, fcu: &Fcu, term: TermId) -> Md {
        let TermData::Primitive(p) = fcu.pool.view(term) else {
            return null_mut();
        };
        // DW_ATE_boolean, float, signed, unsigned. Never invent a layout for
        // an opaque value or expose an ABI carrier as a source-level variable.
        let (bits, encoding) = match p {
            Primitive::Bool => (8, 2),
            Primitive::F16 => (16, 4),
            Primitive::F32 => (32, 4),
            Primitive::F64 => (64, 4),
            Primitive::Usize => (fcu.target_pointer_bits as u64, 7),
            Primitive::Isize => (fcu.target_pointer_bits as u64, 5),
            _ => match p.fixed_integer_layout() {
                Some((signed, width)) => (width as u64, if signed { 5 } else { 7 }),
                None => return null_mut(),
            },
        };
        let name = p.sexpr_name();
        unsafe { (self.api.scalar)(self.di, name.as_ptr().cast(), name.len(), bits, encoding, 0) }
    }

    pub(super) fn function(
        &mut self,
        fcu: &Fcu,
        u: &IirUnit,
        value: LLVMValueRef,
        lifted: Option<(&str, u32)>,
    ) {
        self.clear();
        let (symbol, start) = lifted.unwrap_or_else(|| (&u.symbol, function_start(fcu, u)));
        self.start = start;
        let Some((path, line, _)) = self.sources.lookup(self.start) else {
            return;
        };
        self.path = path.to_owned();
        let api = &self.api;
        let first = self.files.is_empty();
        let d = self.di;
        // All string arguments are borrowed only for the duration of the call.
        self.file = *self.files.entry(self.path.clone()).or_insert_with(|| {
            let p = Path::new(path);
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or(path);
            let dir = p.parent().and_then(Path::to_str).unwrap_or("");
            unsafe {
                (api.file)(
                    d,
                    name.as_ptr().cast(),
                    name.len(),
                    dir.as_ptr().cast(),
                    dir.len(),
                )
            }
        });
        let name = fcu_iir::fl3::decode(symbol)
            .map(|s| s.name)
            .unwrap_or_else(|_| {
                fcu.cold_meta
                    .decl_path(u.key.decl)
                    .unwrap_or_else(|| symbol.to_owned())
            });
        let mut tys = Vec::new();
        if self.full && lifted.is_none() {
            tys.push(self.ty(fcu, u.return_ty.core));
            tys.extend(u.params.iter().map(|p| self.ty(fcu, p.ty.core)));
        }
        unsafe {
            if first {
                let producer = "Luna (Flurry)";
                let empty = c"".as_ptr();
                // LLVM's C language enumeration and Full / LineTablesOnly.
                (api.cu)(
                    d,
                    1,
                    self.file,
                    producer.as_ptr().cast(),
                    producer.len(),
                    self.optimized,
                    empty,
                    0,
                    0,
                    empty,
                    0,
                    if self.full { 1 } else { 2 },
                    0,
                    0,
                    0,
                    empty,
                    0,
                    empty,
                    0,
                );
            }
            let sig = (api.signature)(d, self.file, tys.as_mut_ptr(), tys.len() as u32, 0);
            self.scope = (api.function)(
                d,
                self.file,
                name.as_ptr().cast(),
                name.len(),
                symbol.as_ptr().cast(),
                symbol.len(),
                self.file,
                line,
                sig,
                0,
                1,
                line,
                if lifted.is_some() { 1 << 6 } else { 0 }, // LLVMDIFlagArtificial
                self.optimized,
            );
            (api.attach)(value, self.scope);
        }
        self.location(self.start);
    }

    pub(super) fn location(&mut self, pos: u32) -> u32 {
        let prev = self.pos;
        if self.scope.is_null() || pos == prev {
            return prev;
        }
        self.pos = pos;
        let (line, col) = self
            .sources
            .lookup(pos)
            .filter(|(p, _, _)| *p == self.path)
            .map_or((0, 0), |(_, l, c)| (l, c));
        self.line = line;
        unsafe {
            self.loc = (self.api.location)(self.ctx, line, col, self.scope, null_mut());
            (self.api.set_location)(self.builder, self.loc);
        }
        prev
    }

    pub(super) fn block(&mut self, enter: bool) {
        if !self.full || self.scope.is_null() {
            return;
        }
        if enter {
            self.scopes.push(self.scope);
            let col = self.sources.lookup(self.pos).map_or(0, |(_, _, c)| c);
            self.scope =
                unsafe { (self.api.block)(self.di, self.scope, self.file, self.line, col) };
        } else if let Some(parent) = self.scopes.pop() {
            self.scope = parent;
        }
        let pos = self.pos;
        self.pos = u32::MAX;
        self.location(pos);
    }

    pub(super) fn binding(
        &self,
        fcu: &Fcu,
        u: &IirUnit,
        index: usize,
        arg: Option<u32>,
        storage: LLVMValueRef,
        value: LLVMValueRef,
    ) {
        if !self.full || self.scope.is_null() || self.line == 0 || storage.is_null() {
            return;
        }
        let Some(local) = u.locals.get(index) else {
            return;
        };
        let Some(sym) = local.name.get() else {
            return;
        };
        let name = fcu.pool.sym_str(sym);
        let ty = self.ty(fcu, local.ty.core);
        if name.is_empty() || ty.is_null() {
            return;
        }
        let a = &self.api;
        unsafe {
            let bb = (self.engine.sym.get_insert_block)(self.builder);
            if bb.is_null() {
                return;
            }
            let var = match arg {
                Some(n) => (a.param)(
                    self.di,
                    self.scope,
                    name.as_ptr().cast(),
                    name.len(),
                    n,
                    self.file,
                    self.line,
                    ty,
                    1,
                    0,
                ),
                None => (a.local)(
                    self.di,
                    self.scope,
                    name.as_ptr().cast(),
                    name.len(),
                    self.file,
                    self.line,
                    ty,
                    1,
                    0,
                    0,
                ),
            };
            let expr = (a.expression)(self.di, null_mut(), 0);
            if arg.is_none() && !local.flags.contains(body_ir::LocalFlags::MUTABLE) {
                // Start an immutable value's range only after its initializer.
                (a.value)(self.di, value, var, expr, self.loc, bb);
            } else {
                (a.declare)(self.di, storage, var, expr, self.loc, bb);
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.clear();
        unsafe {
            (self.api.finalize)(self.di);
            (self.api.dispose)(self.di);
        }
    }
}
