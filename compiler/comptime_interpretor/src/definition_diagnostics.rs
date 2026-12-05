//! Source draft failures retain their definition/member identity at the VM boundary.
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefinitionBuildError {
    FieldCount {
        names: usize,
        types: usize,
    },
    DuplicateField {
        owner: String,
        name: String,
    },
    DuplicateVariant {
        name: String,
    },
    VariantShape {
        name: String,
        shape: String,
        names: usize,
        types: usize,
    },
    SymbolCodeCount {
        variants: usize,
        codes: usize,
    },
    SymbolPayload {
        name: String,
    },
    SymbolEncoding {
        reason: String,
    },
    FixedEncoding {
        reason: String,
    },
    InvalidPath,
}

impl fmt::Display for DefinitionBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use nir::QuotedDisplay as Q;
        match self {
            Self::FieldCount { names, types } => {
                write!(
                    f,
                    "struct definition has {names} field names but {types} field types"
                )
            }
            Self::DuplicateField { owner, name } => {
                write!(f, "duplicate field {} in definition {}", Q(name), Q(owner))
            }
            Self::DuplicateVariant { name } => write!(f, "duplicate enum variant {}", Q(name)),
            Self::VariantShape {
                name,
                shape,
                names,
                types,
            } => write!(
                f,
                "enum variant {} with shape {} has {names} field names and {types} field types",
                Q(name),
                Q(shape)
            ),
            Self::SymbolCodeCount { variants, codes } => write!(
                f,
                "symbol-encoded enum has {variants} variants but {codes} symbol codes"
            ),
            Self::SymbolPayload { name } => {
                write!(
                    f,
                    "symbol-encoded enum variant {} cannot carry a payload",
                    Q(name)
                )
            }
            Self::SymbolEncoding { reason } => {
                write!(f, "invalid symbol enum encoding: {}", Q(reason))
            }
            Self::FixedEncoding { reason } => {
                write!(f, "invalid fixed enum encoding: {}", Q(reason))
            }
            Self::InvalidPath => f.write_str(
                "invalid definition path: expected nonempty symbol segments without dots",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn definition_errors_escape_names_and_retain_source_ranges() {
        let error = crate::Error {
            kind: crate::ErrorKind::InvalidDefinition(DefinitionBuildError::DuplicateField {
                owner: "owner\n\"".into(),
                name: "field\\name".into(),
            }),
            source: Some(nir::program::SourceRange { start: 3, end: 9 }),
        };
        assert_eq!(
            error.to_string(),
            "invalid comptime definition: duplicate field \"field\\\\name\" in definition \"owner\\n\\\"\" at (source 3 9)"
        );
    }

    #[test]
    fn comptime_errors_format_as_human_readable_sentences() {
        let cases = [
            (
                crate::ErrorKind::DivisionByZero,
                "division or remainder by zero during comptime evaluation",
            ),
            (
                crate::ErrorKind::IndexOutOfBounds,
                "index out of bounds during comptime evaluation",
            ),
            (
                crate::ErrorKind::Type,
                "type mismatch during comptime evaluation",
            ),
            (
                crate::ErrorKind::Arity,
                "wrong number of arguments in comptime call",
            ),
            (
                crate::ErrorKind::Unsupported,
                "unsupported operation in comptime evaluation",
            ),
            (
                crate::ErrorKind::NonExhaustiveMatch,
                "non-exhaustive match during comptime evaluation",
            ),
        ];
        for (kind, expected) in cases {
            let err = crate::Error { kind, source: None };
            assert_eq!(err.to_string(), expected);
        }
    }
}
