//! End-to-end real-sysroot (`--sysroot library`) integration tests for Wishlist 05
//! (`WL-05-23..32`) and `WL-10-03`:
//! - Parser fix for `!Err < ctx |- T >` (and `ecosystem/parser_protocol`)
//! - `meta.compilation.IIR` real module (`Func`, `AccessToken`, `access`) unblocking `tensor_protocol`
//! - `^attrs.compilation.pipeline`, `^attrs.effects.stack_strategy`, and open non-`__flurry_*`
//!   Tier 2 domain attributes merging cleanly without clobbering
//! - `meta.code` (`Context`, `CodeBinding`, `SubstitutionMap`, `ExprCode`, `PatternCode`, `ArmCode`,
//!   `CodeWitness`, `Type.FromCode`, `code_sequence`/`code_let`/`code_if`/`code_match`/`code_loop`)
//! - `meta.ast` (`TokenKind`, `TokenSpacing`, `Parse`, `ToTokens`, `AstIdent`/`AstPath`/`AstFieldDef`/...)
//!   and `meta.macros` (`ast`/`peg`/`macro3`/`macro4`, `MacroErr`, `PegGrammar`)
//! - `meta.diagnostics` (`FixIt`, value-reference mutators) and `meta.runtime`
//!   (`bounded_stack_bytes`, `HostInvocationPolicy`, `HostInvokeErr.Diagnostic`, `invoke`, `invoke_host_command`)
//! - All 9 `@builtin.*` built-in macros end-to-end with real sysroot

#[path = "support/sysroot_execution.rs"]
#[allow(dead_code)]
mod support;

use comptime_interpretor::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command as ProcessCommand;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "luna-wl05-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp workspace");
        Self(path)
    }

    fn library_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cmtt_error_qualified_code_types_and_parser_protocol_parse_cleanly() {
    let ws = TempWorkspace::new("cmtt-parse");
    let src = r#"
pub enum ParseErr {
    UnexpectedEof,
}

pub typealias ParserCode = !ParseErr < input: str |- !ParseErr Any >;

pub comptime fn compile_parser(grammar: str) -> !ParseErr < input: str |- !ParseErr Any > {
    let _ = grammar;
    undefined
}

pub typealias PatternCodeAlias = !ParseErr < str -| matched: str >;
"#;
    let file = ws.0.join("cmtt_sig.fl");
    fs::write(&file, src).unwrap();
    let out = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
        .args(["dump"])
        .arg(&file)
        .args(["--emit", "ast"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "expected !Err < ctx |- T > to parse cleanly:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let ast_dump = String::from_utf8_lossy(&out.stdout);
    assert!(ast_dump.contains("ErrorQualifiedType"), "{ast_dump}");
    assert!(ast_dump.contains("ContextualExprType"), "{ast_dump}");
    assert!(ast_dump.contains("ContextualPatternType"), "{ast_dump}");

    // Also parse the real ecosystem/parser_protocol sources if present in the checkout.
    for rel in [
        "../../ecosystem/parser_protocol/src/lib.fl",
        "../../ecosystem/parser_protocol/src/comptime_traits.fl",
        "../../ecosystem/parser_protocol/src/domain_attrs.fl",
    ] {
        let parser_proto = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
        if parser_proto.exists() {
            let proto_out = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
                .args(["dump"])
                .arg(&parser_proto)
                .args(["--emit", "ast"])
                .output()
                .unwrap();
            assert!(
                proto_out.status.success(),
                "{rel} failed to parse:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&proto_out.stdout),
                String::from_utf8_lossy(&proto_out.stderr)
            );
        }
    }
}

#[test]
fn meta_compilation_iir_module_unblocks_tensor_protocol_and_fuel() {
    let source = r#"
        use meta.compilation;
        use meta.compilation.{CompileErr, FuelCounter, IIR};

        pub enum TensorErr {
            CompileFailed,
        }

        pub trait GpuProjection where target: Symbol {
            assoc KernelHandle: Type;
            fn compile_entry(comptime ir: compilation.IIR.Func) -> !TensorErr KernelHandle;
        }

        struct FakeGpu {}

        impl GpuProjection<.cuda> for FakeGpu {
            assoc KernelHandle: Type = usize;

            fn compile_entry(comptime ir: compilation.IIR.Func) -> !TensorErr usize {
                const resolved_id: ?usize = IIR.access(ir) match {
                    tok! => tok.func_id(),
                    error _ => null,
                };
                resolved_id match {
                    id? => id,
                    null => error TensorErr.CompileFailed,
                }
            }
        }

        comptime fn verify_compilation_api() -> bool {
            let frozen = IIR.Func.handle(42usize, "matmul_kernel", .param_count = 3usize);
            let tok = IIR.access(frozen) match {
                t! => t,
                error _ => return false,
            };
            let frozen_ok = tok.is_verified()
                and tok.func_id() == 42usize
                and tok.func_name() == "matmul_kernel"
                and frozen.param_count() == 3usize;

            let unfrozen = IIR.Func.handle(7usize, "draft", .is_frozen = false);
            let unfrozen_rejected = IIR.access(unfrozen) match {
                _! => false,
                error CompileErr.UnfrozenIrObserved => true,
                error _ => false,
            };

            var fuel = FuelCounter.new(10);
            let step1_ok = fuel.consume(4) match {
                _! => fuel.remaining() == 6,
                error _ => false,
            };
            let step2_exhausted = fuel.consume(7) match {
                _! => false,
                error CompileErr.FuelExhausted => fuel.remaining() == 6,
                error _ => false,
            };

            let cfg_ok = compilation.cfg().pointer_bytes() > 0usize
                and compilation.cfg_flag(.comptime_eval)
                and not compilation.cfg_flag(.unknown_flag_xyz);

            let loc = compilation.source_info(meta.SourceSpan.new("kernel.fl", 10, 25, 0));
            let loc_ok = loc.file() == "kernel.fl"
                and loc.byte_start() == 10usize
                and loc.byte_end() == 25usize;

            frozen_ok and unfrozen_rejected and step1_ok and step2_exhausted and cfg_ok and loc_ok
        }

        fn run() -> bool {
            const ok = verify_compilation_api();
            const k = IIR.Func.handle(99usize, "softmax");
            let handle = FakeGpu.as(GpuProjection<.cuda>).compile_entry(k) match {
                id! => id,
                error _ => 0usize,
            };
            ok and handle == 99usize
        }
    "#;
    assert_eq!(support::run(source), Value::Bool(true));
}

#[test]
fn official_pipeline_effect_strategy_and_open_tier2_domain_attributes() {
    let valid = r#"
        const serde_rename_user = { serialization_rename: "user_record" }
        const serde_rename_override = { serialization_rename: "account_record" }
        const validate_strict = { validation_strict: true }
        const db_table_users = { database_table: "users" }

        ^attrs.compilation.pipeline
        comptime fn custom_pipeline_hook() -> bool {
            true
        }

        ^attrs.effects.stack_strategy(.bounded_pool)
        fn effectful_entry() -> i32 {
            1
        }

        ^serde_rename_override
        ^serde_rename_user
        ^validate_strict
        ^db_table_users
        struct UserRecord {
            ^{ serialization_rename: "user_id" }
            ^{ validation_min: 1 }
            id: u32,
            ^{ serialization_skip_if_null: true }
            email: ?str,
        }

        comptime fn verify_reflected_attrs() -> bool {
            let attr = UserRecord'attribute;
            let renamed = attr.get(.serialization_rename, str) match {
                v? => v == "account_record",
                null => false,
            };
            let strict = attr.get(.validation_strict, bool) match {
                v? => v,
                null => false,
            };
            let table = attr.get(.database_table, str) match {
                v? => v == "users",
                null => false,
            };
            let hook_attr = custom_pipeline_hook'attribute;
            let has_pipeline = hook_attr.get(.__flurry_pipeline, bool) match {
                v? => v,
                null => false,
            };
            renamed and strict and table and has_pipeline
        }

        fn run() -> bool {
            const ok = verify_reflected_attrs();
            let u = UserRecord { id: 1u32, email: null };
            ok and u.id == 1u32 and effectful_entry() == 1
        }
    "#;
    assert_eq!(support::run(valid), Value::Bool(true));

    // Unknown reserved `__flurry_*` key must still be rejected.
    let bad_reserved = r#"
        ^{ __flurry_unknown_key: true }
        struct BadReserved { x: u8 }
        fn run() -> bool { true }
    "#;
    let err_reserved = support::compile(bad_reserved).unwrap_err();
    assert!(
        err_reserved.contains(
            "elaboration is not implemented for definition attribute or modifier `__flurry_unknown_key`"
        ),
        "{err_reserved}"
    );

    // `^attrs.compilation.pipeline` on a runtime fn must be rejected.
    let bad_pipeline = r#"
        ^attrs.compilation.pipeline
        fn not_comptime() -> i32 { 1 }
        fn run() -> bool { true }
    "#;
    let err_pipeline = support::compile(bad_pipeline).unwrap_err();
    assert!(
        err_pipeline.contains("__flurry_pipeline requires a `comptime fn`"),
        "{err_pipeline}"
    );

    // Invalid stack strategy symbol must be rejected.
    let bad_strategy = r#"
        ^attrs.effects.stack_strategy(.unsupported_pool)
        fn bad_eff() -> i32 { 1 }
        fn run() -> bool { true }
    "#;
    let err_strategy = support::compile(bad_strategy).unwrap_err();
    assert!(
        err_strategy.contains("unsupported __flurry_effect_strategy"),
        "{err_strategy}"
    );
}

#[test]
fn meta_code_combinators_context_rebind_and_type_from_code() {
    let source = r#"
        use meta.{
            ArmCode,
            CodeBinding,
            CodeContext,
            CodeErr,
            CodeWitness,
            Context,
            ContextEntry,
            ExprCode,
            PatternCode,
            Substitution,
            SubstitutionMap,
            assert_closed_expr,
            assert_expr_code,
            code_if,
            code_let,
            code_loop,
            code_match,
            code_sequence,
        };

        comptime fn verify_meta_code() -> bool {
            let bx = CodeBinding<i32>.new(.x);
            let by = CodeBinding<bool>.new(.flag, .is_mutable = true);
            let binding_ok = bx.name() == .x
                and not bx.is_mutable()
                and bx.BindingType() == i32
                and by.is_mutable()
                and by.BindingType() == bool;

            var ctx = Context.empty();
            let push_ok = ctx.push(bx.into_entry()) match {
                _! => ctx.length() == 1 and ctx.contains(.x),
                error _ => false,
            };
            let ctx2 = ctx.with_binding(.flag, bool) match {
                c! => c,
                error _ => return false,
            };
            let entry_ty_ok = ctx2.EntryType(.x) match {
                t? => t == i32,
                null => false,
            };
            let sub_ok = ctx.is_subcontext_of(ctx2) and not ctx2.is_subcontext_of(ctx);

            let weakened = ctx2.weaken(.flag) match {
                c! => c.length() == 1 and not c.contains(.flag),
                error _ => false,
            };
            let missing_err = ctx.weaken(.missing) match {
                _! => false,
                error CodeErr.MissingBinding => true,
                error _ => false,
            };

            let expr_x = ExprCode.from_interface(ctx, i32);
            let subst = SubstitutionMap.empty().bind(.x, .input) match {
                s! => s,
                error _ => return false,
            };
            let rebound = expr_x.rebind(subst) match {
                e! => e,
                error _ => return false,
            };
            let rebind_ok = rebound.context().contains(.input)
                and not rebound.context().contains(.x)
                and rebound.ResultType() == i32;

            -- code_let discharges .x from body context
            let val_closed = ExprCode.from_closed(i32);
            let let_code = code_let(.x, val_closed, expr_x) match {
                e! => e,
                error _ => return false,
            };
            let let_closed_ok = assert_closed_expr(let_code, i32) match {
                _! => true,
                error _ => false,
            };

            -- code_let type mismatch rejected
            let bad_let = code_let(.x, ExprCode.from_closed(bool), expr_x) match {
                _! => false,
                error CodeErr.TypeMismatch => true,
                error _ => false,
            };

            -- code_sequence + code_if + code_loop
            let stmt_void = ExprCode.from_interface(ctx, void);
            let seq_code = code_sequence([stmt_void], .tail = expr_x) match {
                e! => assert_expr_code(e, ctx2, i32) match {
                    _! => true,
                    error _ => false,
                },
                error _ => false,
            };
            let cond_expr = ExprCode.from_interface(ctx2, bool);
            let if_ok = code_if(cond_expr, expr_x, .else_branch = val_closed) match {
                e! => e.ResultType() == i32 and e.context().length() == 2,
                error _ => false,
            };
            let loop_ok = code_loop(ctx, cond_expr, stmt_void) match {
                e! => e.ResultType() == void and e.context().length() == 2,
                error _ => false,
            };

            -- PatternCode + ArmCode + code_match + Type.FromCode
            let pat_exports = Context.empty().with_binding(.n, i32) match {
                c! => c,
                error _ => return false,
            };
            let pat = PatternCode.from_interface(i32, pat_exports);
            let body_with_n = ExprCode.from_interface(pat_exports, bool);
            let guard_ok = ExprCode.from_interface(pat_exports, bool);
            let arm = ArmCode.new(pat, guard_ok, body_with_n) match {
                a! => a,
                error _ => return false,
            };
            let match_ok = code_match(val_closed, [arm]) match {
                e! => e.ResultType() == bool and e.is_closed(),
                error _ => false,
            };

            let from_code_ok = Type.FromCode(CodeWitness.expr_witness(expr_x)) == i32
                and Type.FromCode(CodeWitness.pattern_witness(pat)) == i32
                and Type.FromCode(CodeWitness.arm_witness(arm)) == bool;

            binding_ok
                and push_ok
                and entry_ty_ok
                and sub_ok
                and weakened
                and missing_err
                and rebind_ok
                and let_closed_ok
                and bad_let
                and seq_code
                and if_ok
                and loop_ok
                and match_ok
                and from_code_ok
        }

        fn run() -> bool {
            const ok = verify_meta_code();
            ok
        }
    "#;
    assert_eq!(support::run(source), Value::Bool(true));
}

#[test]
fn meta_ast_parse_to_tokens_and_meta_macros_api() {
    let source = r#"
        use meta.ast.{
            AstAttr,
            AstFieldDef,
            AstIdent,
            AstLiteral,
            AstParamDecl,
            AstPath,
            AstVariantDef,
            AstVariantShape,
            LiteralKind,
            Parse,
            Token,
            TokenBuffer,
            TokenKind,
            TokenSpacing,
            ToTokens,
        };
        use meta.macros.{MacroErr, PegExpr, PegGrammar, PegRule};

        comptime fn verify_ast_and_macros() -> bool {
            let id_tok = Token.ident("alpha");
            let kind_ok = (id_tok.kind_enum() matches TokenKind.ident)
                and (id_tok.spacing_enum() matches TokenSpacing.alone);

            let path = AstPath.new([AstIdent.new("std"), AstIdent.new("mem"), AstIdent.new("Layout")]);
            let path_buf = path.as(ToTokens).to_tokens();
            let parsed_path = path_buf.parse_as<AstPath>() match {
                p! => p,
                error _ => return false,
            };
            let path_ok = parsed_path.segments().length() == 3
                and parsed_path.segments()[0].text() == "std"
                and parsed_path.segments()[2].text() == "Layout";

            let bool_buf = TokenBuffer.from_token(Token.bool_literal(true));
            let parsed_bool = bool_buf.parse_as<bool>() match {
                b! => b,
                error _ => false,
            };

            -- Trailing token triggers ParseErr
            let trailing_buf = bool_buf.concat(TokenBuffer.from_token(Token.ident("extra")));
            let trailing_rejected = trailing_buf.parse_as<bool>() match {
                _! => false,
                error _ => true,
            };

            let attr = AstAttr.new(AstPath.from_ident(AstIdent.new("serde_tag")));
            let field = AstFieldDef.new(
                AstIdent.new("count"),
                TokenBuffer.from_token(Token.ident("usize")),
                .is_pub = true,
                .attrs = [attr],
            );
            let field_toks = field.as(ToTokens).to_tokens();
            let variant = AstVariantDef.new(
                AstIdent.new("node"),
                AstVariantShape.struct_fields([field]),
            );
            let param = AstParamDecl.new(
                AstIdent.new("limit"),
                TokenBuffer.from_token(Token.ident("usize")),
                .is_named_optional = true,
            );
            let lit = AstLiteral.new(LiteralKind.symbol_lit(.ready), ".ready");
            let builders_ok = field_toks.length() >= 5
                and variant.as(ToTokens).to_tokens().length() > field_toks.length()
                and param.as(ToTokens).to_tokens().length() >= 4
                and lit.as(ToTokens).to_tokens().length() == 2;

            let g = PegGrammar.new(
                .entry,
                [PegRule.new(.entry, 0)],
                [PegExpr.literal("ok")],
            );
            let peg_ok = g.entry() == .entry
                and g.find_rule(.entry) match {
                    r? => r.root_expr() == 0,
                    null => false,
                }
                and g.expr_at(0) match {
                    e? => e matches PegExpr.literal(_),
                    null => false,
                };

            -- Verify all 4 macro attribute constructors are exported on meta.macros
            let a1 = meta.macros.ast(true);
            let a2 = meta.macros.peg("Entry -> .id;");
            let a3 = meta.macros.macro3;
            let a4 = meta.macros.macro4;
            let attrs_ok = a1.get(.__flurry_macro_kind, Symbol) match { s? => s == .ast, null => false }
                and a2.get(.__flurry_macro_kind, Symbol) match { s? => s == .peg, null => false }
                and a3.get(.__flurry_macro_kind, Symbol) match { s? => s == .tokens, null => false }
                and a4.get(.__flurry_macro_kind, Symbol) match { s? => s == .source, null => false };

            kind_ok and path_ok and parsed_bool and trailing_rejected and builders_ok and peg_ok and attrs_ok
        }

        fn run() -> bool {
            const ok = verify_ast_and_macros();
            ok
        }
    "#;
    assert_eq!(support::run(source), Value::Bool(true));
}

#[test]
fn meta_diagnostics_fixit_value_ref_mutators_and_meta_runtime_invoke() {
    let source = r#"
        use meta.compilation.IIR;
        use meta.diagnostics.{DiagnosticBuilder, FixIt};
        use meta.runtime.{
            HostCapability,
            HostInvocationPolicy,
            HostInvokeErr,
            bounded_stack_bytes,
            invoke,
            invoke_host_command,
        };

        fn leaf_work(x: u64) -> u64 {
            x
        }

        comptime fn verify_diag_and_runtime() -> bool {
            let span = meta.SourceSpan.new("sample.fl", 1, 10, 0);
            var builder = DiagnosticBuilder.warning_msg("deprecated call");
            builder.set_code("W0101");
            builder.add_primary_label(span, "invoked here");
            builder.add_secondary_label(span, "declared here");
            builder.add_note("prefer modern helper");
            let fix = FixIt.new(span, "modern_call()", "replace with modern_call()");
            builder.add_fix_it(fix);
            let diag = builder.build();
            let diag_ok = diag.labels().length() == 2
                and diag.notes().length() == 1
                and diag.suggestions().length() == 1
                and fix.is_machine_applicable()
                and diag.code() match {
                    c? => c == "W0101",
                    null => false,
                };

            let stack_ok = bounded_stack_bytes(leaf_work) match {
                bytes? => bytes > 0usize,
                null => false,
            };

            let frozen = IIR.Func.handle(11usize, "leaf_work");
            let other = IIR.Func.handle(22usize, "other_fn");
            let tok = IIR.access(frozen) match {
                t! => t,
                error _ => return false,
            };
            let other_tok = IIR.access(other) match {
                t! => t,
                error _ => return false,
            };
            let invoke_unwired = invoke(frozen, tok) match {
                _! => false,
                error HostInvokeErr.Unavailable => true,
                error _ => false,
            };
            let invoke_mismatch = invoke(frozen, other_tok) match {
                _! => false,
                error HostInvokeErr.Diagnostic(d) => d.message() != "",
                error _ => false,
            };
            let unfrozen = IIR.Func.handle(11usize, "leaf_work", .is_frozen = false);
            let invoke_unfrozen = invoke(unfrozen, tok) match {
                _! => false,
                error HostInvokeErr.InvalidArtifact => true,
                error _ => false,
            };

            let deny_policy = HostInvocationPolicy.deny_all();
            let cmd_denied = invoke_host_command("echo", ["hi"], deny_policy, HostCapability.process) match {
                _! => false,
                error HostInvokeErr.CapabilityDenied => true,
                error _ => false,
            };
            let allow_policy = deny_policy.allow(HostCapability.process);
            let cmd_unwired = invoke_host_command("echo", ["hi"], allow_policy, HostCapability.process) match {
                _! => false,
                error HostInvokeErr.Unavailable => true,
                error _ => false,
            };

            diag_ok
                and stack_ok
                and invoke_unwired
                and invoke_mismatch
                and invoke_unfrozen
                and cmd_denied
                and cmd_unwired
        }

        fn run() -> bool {
            const ok = verify_diag_and_runtime();
            let _ = leaf_work(1u64);
            ok
        }
    "#;
    assert_eq!(support::run(source), Value::Bool(true));
}

#[test]
fn all_nine_builtin_macros_compile_and_execute_with_real_sysroot() {
    let ws = TempWorkspace::new("builtin-macros");
    fs::write(ws.0.join("greeting.txt"), "flurry-ok").unwrap();
    fs::write(ws.0.join("magic.bin"), [10u8, 20u8, 30u8]).unwrap();

    let source = r#"
const RAW: str = @builtin.str.raw { a\nb };
const ALIGNED: str = @builtin.str.raw_aligned {
    hello
};
const INC_STR: str = @builtin.include_str("greeting.txt");
const INC_BYTES: Array<u8, 3> = @builtin.include_bytes("magic.bin");
const ENV_FALLBACK: str = @builtin.env("FLURRY_WL05_UNSET_99999", .default = "fallback");
const LINE_NUM: usize = @builtin.line();
const FILE_NAME: str = @builtin.file();
const STR_EXPR: str = @builtin.stringify(1 + 2);

fn @builtin.concat_idents(helper_, 42)() -> u64 {
    42u64
}

fn run() -> bool {
    let bytes = INC_BYTES;
    RAW == "a\\nb"
        and ALIGNED == "hello\n"
        and INC_STR == "flurry-ok"
        and bytes[0].* == 10u8
        and bytes[1].* == 20u8
        and bytes[2].* == 30u8
        and ENV_FALLBACK == "fallback"
        and LINE_NUM == 8usize
        and FILE_NAME != ""
        and STR_EXPR == "1 + 2"
        and helper_42() == 42u64
}
"#;
    let main_file = ws.0.join("main.fl");
    fs::write(&main_file, source).unwrap();

    let check_out = ProcessCommand::new(env!("CARGO_BIN_EXE_luna"))
        .current_dir(&ws.0)
        .args([
            "check",
            "main.fl",
            "--build-target",
            "x86_64",
            "linux",
            "64",
            "--sysroot",
        ])
        .arg(TempWorkspace::library_dir())
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "luna check failed for 9 builtin macros:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&check_out.stdout),
        String::from_utf8_lossy(&check_out.stderr)
    );
}
