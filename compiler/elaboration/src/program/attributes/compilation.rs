//! Consume merged intrinsic-enum compilation attributes.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntrinsicEnumMarker {
    pub owner: OwnerId,
    pub enabled: bool,
    pub source: n::SourceRange,
}

impl std::fmt::Display for IntrinsicEnumMarker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "(intrinsic-enum-marker (owner {}) (enabled {}) (source {} {}))",
            self.owner, self.enabled, self.source.start, self.source.end
        )
    }
}

/// Validate the selected `__flurry_intrinsic_enum` property on enum definitions.
pub fn intrinsic_enum_markers(
    package: &hir::Package<'_>,
    merged: &[MergedTarget<'_>],
    budget: &mut comptime_runtime::Budget,
) -> Result<Vec<IntrinsicEnumMarker>, MergeFailure> {
    let mut output = Vec::new();
    for target in merged {
        let location = target.source();
        budget.consume(1).map_err(|e| MergeFailure {
            source: location,
            message: e.to_string(),
        })?;
        let Some(selected) = target.get("__flurry_intrinsic_enum") else {
            continue;
        };
        let location = selected.origin.source;
        let failure = |message: &str| MergeFailure {
            source: location,
            message: message.into(),
        };
        if selected.entry.is_none() || selected.origin.configuration_key.is_some() {
            return Err(failure(
                "__flurry_intrinsic_enum cannot be attached via definition configuration; use ^attrs.compilation.intrinsic_enum",
            ));
        }
        let hir::AttributeTarget::Definition(owner) = target.target else {
            return Err(failure(
                "__flurry_intrinsic_enum requires an enum declaration",
            ));
        };
        if !package
            .item(owner)
            .is_some_and(|item| matches!(item.kind, ItemKind::Enum(_)))
        {
            return Err(failure(
                "__flurry_intrinsic_enum requires an enum declaration",
            ));
        }
        if selected.value.ty != p(P::Bool) {
            return Err(failure("__flurry_intrinsic_enum requires the Bool domain"));
        }
        let K::Literal(n::Literal::Bool(enabled)) = selected.value.kind else {
            return Err(failure(
                "__flurry_intrinsic_enum requires a completed Bool value",
            ));
        };
        output.push(IntrinsicEnumMarker {
            owner,
            enabled,
            source: location,
        });
    }
    Ok(output)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompilationHintMarker {
    pub owner: OwnerId,
    pub inline_always: bool,
    pub inline_never: bool,
    pub cold: bool,
    pub source: n::SourceRange,
}

/// Validate `__flurry_inline_always`, `__flurry_inline_never`, and `__flurry_cold`
/// (`^attrs.compilation.{inline_always,inline_never,cold}`) on runtime function items.
pub fn compilation_hint_markers(
    package: &hir::Package<'_>,
    merged: &[MergedTarget<'_>],
    budget: &mut comptime_runtime::Budget,
) -> Result<Vec<CompilationHintMarker>, MergeFailure> {
    const KEYS: [(&str, &str); 3] = [
        ("__flurry_inline_always", "^attrs.compilation.inline_always"),
        ("__flurry_inline_never", "^attrs.compilation.inline_never"),
        ("__flurry_cold", "^attrs.compilation.cold"),
    ];
    let mut output = Vec::new();
    for target in merged {
        let location = target.source();
        budget.consume(1).map_err(|e| MergeFailure {
            source: location,
            message: e.to_string(),
        })?;
        let mut any_present = false;
        let mut inline_always = false;
        let mut inline_never = false;
        let mut cold = false;
        let mut first_source = location;
        for (key, attr_name) in KEYS {
            let Some(selected) = target.get(key) else {
                continue;
            };
            if !any_present {
                first_source = selected.origin.source;
                any_present = true;
            }
            let src = selected.origin.source;
            let failure = |message: String| MergeFailure {
                source: src,
                message,
            };
            if selected.entry.is_none() || selected.origin.configuration_key.is_some() {
                return Err(failure(format!(
                    "{key} cannot be attached via definition configuration; use {attr_name}"
                )));
            }
            let hir::AttributeTarget::Definition(owner) = target.target else {
                return Err(failure(format!("{key} requires a runtime function")));
            };
            let runtime_function = matches!(
                package.item(owner).map(|item| &item.kind),
                Some(ItemKind::Fn(sig, _) | ItemKind::Case(sig, _) | ItemKind::FnDeclaration(sig))
                    if !sig.modifiers.is_comptime
                        && !sig.modifiers.is_quote
                        && !sig.modifiers.is_normal_form_head
            );
            if !runtime_function {
                return Err(failure(format!("{key} requires a runtime function")));
            }
            if selected.value.ty != p(P::Bool) {
                return Err(failure(format!("{key} requires the Bool domain")));
            }
            let enabled = match selected.value.kind {
                K::Literal(n::Literal::Bool(v)) | K::ComptimeValue(Term::Bool(v)) => v,
                _ => {
                    return Err(failure(format!("{key} requires a completed Bool value")));
                }
            };
            match key {
                "__flurry_inline_always" => inline_always = enabled,
                "__flurry_inline_never" => inline_never = enabled,
                "__flurry_cold" => cold = enabled,
                _ => unreachable!(),
            }
        }
        if any_present {
            if inline_always && inline_never {
                return Err(MergeFailure {
                    source: first_source,
                    message: "function cannot be annotated with both ^attrs.compilation.inline_always and ^attrs.compilation.inline_never".into(),
                });
            }
            let hir::AttributeTarget::Definition(owner) = target.target else {
                unreachable!()
            };
            output.push(CompilationHintMarker {
                owner,
                inline_always,
                inline_never,
                cold,
                source: first_source,
            });
        }
    }
    Ok(output)
}
