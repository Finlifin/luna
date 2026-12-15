//! `anar` — Language Server library backing `luna lsp` for the Flurry programming language.
//!
//! Combines Flurry's lexer, parser, macro expander, multi-package early name resolver (`resolve`),
//! HIR lowering (`ast_lowering`), pluggable full-FCU semantic provider (`fcu_elab` + `fcu_verify`),
//! and canonical formatter (`fmt`) to deliver full IDE features (diagnostics matching `luna check`,
//! go-to-definition, find-references, hover, completions, signature help, rename, outline/workspace
//! symbols, semantic tokens, folding, and formatting).

pub mod analysis;
pub mod cli;
pub mod index;
pub mod json;
pub mod position;
pub mod rpc;
pub mod server;

pub use analysis::{
    FcuImplLocation, FcuPackageSemantics, FcuSymbolSemantics, LspDiagnostic, PackageSnapshot,
    SemanticProvider, WorkspaceAnalyzer,
};
pub use index::{Occurrence, SymbolIndex, SymbolInfo, SymbolKey};
pub use json::{JsonParseError, JsonValue};
pub use position::{LineIndex, LspPosition, LspRange, path_to_uri, uri_to_path};
pub use rpc::{RequestId, RpcError, RpcMessage};
pub use server::{ANAR_VERSION, LanguageServer};
