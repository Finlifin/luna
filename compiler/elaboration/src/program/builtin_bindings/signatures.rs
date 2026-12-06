//! Compiler-operation contracts use ordinary callable telescopes, including
//! explicit Type inputs and dependent result domains.
use super::*;

pub(super) fn callable(
    name: &str,
    list_head: Option<DeclarationId>,
    call_context: Option<DeclarationId>,
    call_description: Option<DeclarationId>,
    source_span: Option<DeclarationId>,
) -> Result<Option<Term>, &'static str> {
    match name {
        "mem_read" | "mem_write" | "mem_kill" | "mem_move" => {
            return Ok(Some(Term::Function {
                parameters: vec![Parameter {
                    sort: Sort::Runtime,
                    ty: p(P::MemoryView),
                }],
                result: Box::new(p(P::MemoryEffect)),
            }));
        }
        "mem_connect" => {
            return Ok(Some(Term::Function {
                parameters: vec![
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::MemoryView),
                    },
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::MemoryView),
                    },
                ],
                result: Box::new(p(P::MemoryEffect)),
            }));
        }
        "mem_system" | "mem_empty_effect" => {
            return Ok(Some(Term::Function {
                parameters: vec![],
                result: Box::new(p(P::MemoryEffect)),
            }));
        }
        "mem_empty_view" => {
            return Ok(Some(Term::Function {
                parameters: vec![],
                result: Box::new(p(P::MemoryView)),
            }));
        }
        "mem_union_view" => {
            return Ok(Some(Term::Function {
                parameters: vec![Parameter {
                    sort: Sort::Runtime,
                    ty: p(P::MemoryView),
                }],
                result: Box::new(p(P::MemoryView)),
            }));
        }
        "mem_separated" => {
            return Ok(Some(Term::Function {
                parameters: vec![
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::MemoryView),
                    },
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::MemoryView),
                    },
                ],
                result: Box::new(p(P::Bool)),
            }));
        }
        "mem_str_view" => {
            return Ok(Some(Term::Function {
                parameters: vec![Parameter {
                    sort: Sort::Runtime,
                    ty: p(P::Str),
                }],
                result: Box::new(p(P::MemoryView)),
            }));
        }
        _ => {}
    }
    if let Some(query) = text_query(name) {
        let signature = match query {
            n::TextQueryKind::Slice => Term::Function {
                parameters: vec![
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::Str),
                    },
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::U64),
                    },
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::U64),
                    },
                ],
                result: Box::new(Term::Optional(Box::new(p(P::Str)))),
            },
            n::TextQueryKind::Concat => Term::ComptimeFunction(Box::new(Term::Function {
                parameters: vec![
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::Str),
                    },
                    Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::Str),
                    },
                ],
                result: Box::new(p(P::Str)),
            })),
            n::TextQueryKind::FromChar => Term::ComptimeFunction(Box::new(Term::Function {
                parameters: vec![Parameter {
                    sort: Sort::Runtime,
                    ty: p(P::Char),
                }],
                result: Box::new(p(P::Str)),
            })),
            _ => {
                let mut parameters = vec![Parameter {
                    sort: Sort::Runtime,
                    ty: p(if query.is_symbol() { P::Symbol } else { P::Str }),
                }];
                if !query.is_length() {
                    parameters.push(Parameter {
                        sort: Sort::Runtime,
                        ty: p(P::U64),
                    });
                }
                Term::Function {
                    parameters,
                    result: Box::new(if query.is_length() {
                        p(P::U64)
                    } else {
                        Term::Optional(Box::new(p(P::U8)))
                    }),
                }
            }
        };
        return Ok(Some(signature));
    }
    if matches!(name, "object_append" | "object_replace") {
        return Ok(Some(Term::ComptimeFunction(Box::new(Term::Function {
            parameters: vec![
                Parameter {
                    sort: Sort::Type,
                    ty: p(P::Type),
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: p(P::Object),
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: if name == "object_append" {
                        Term::Optional(Box::new(p(P::Symbol)))
                    } else {
                        p(P::Integer)
                    },
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: Term::Bound {
                        depth: 0,
                        index: 0,
                        sort: Sort::Type,
                    },
                },
            ],
            result: Box::new(p(P::Object)),
        }))));
    }

    if matches!(name, "object_value" | "object_get") {
        return Ok(Some(Term::ComptimeFunction(Box::new(Term::Function {
            parameters: vec![
                Parameter {
                    sort: Sort::Type,
                    ty: p(P::Type),
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: p(P::Object),
                },
                Parameter {
                    sort: Sort::Runtime,
                    ty: p(if name == "object_get" {
                        P::Symbol
                    } else {
                        P::Integer
                    }),
                },
            ],
            result: Box::new(Term::Optional(Box::new(Term::Bound {
                depth: 0,
                index: 0,
                sort: Sort::Type,
            }))),
        }))));
    }
    let list = |ty| {
        Ok::<_, &'static str>(Term::NormalForm {
            head: list_head.ok_or("compiler operation signature requires a bound meta.List")?,
            sort: Sort::Type,
            arguments: vec![ty],
        })
    };
    if name == "bounded_stack_bytes" {
        return Ok(Some(Term::PureFunction(Box::new(Term::ComptimeFunction(
            Box::new(Term::Function {
                parameters: vec![
                    Parameter {
                        sort: Sort::Type,
                        ty: p(P::Type),
                    },
                    Parameter {
                        sort: Sort::Runtime,
                        ty: Term::Bound {
                            depth: 0,
                            index: 0,
                            sort: Sort::Type,
                        },
                    },
                ],
                result: Box::new(Term::Optional(Box::new(p(P::Usize)))),
            }),
        )))));
    }
    if matches!(name, "list_length" | "list_concat") {
        let element = Term::Bound {
            depth: 0,
            index: 0,
            sort: Sort::Type,
        };
        let domain = list(element)?;
        let mut parameters = vec![
            Parameter {
                sort: Sort::Type,
                ty: p(P::Type),
            },
            Parameter {
                sort: Sort::Runtime,
                ty: domain.clone(),
            },
        ];
        let result = if name == "list_concat" {
            parameters.push(Parameter {
                sort: Sort::Runtime,
                ty: domain.clone(),
            });
            domain
        } else {
            p(P::Integer)
        };
        return Ok(Some(Term::ComptimeFunction(Box::new(Term::Function {
            parameters,
            result: Box::new(result),
        }))));
    }
    let (inputs, output) = match name {
        "comptime_integer_div_trunc" | "comptime_integer_rem_trunc" => {
            (vec![p(P::Integer), p(P::Integer)], p(P::Integer))
        }
        "object_length" => (vec![p(P::Object)], p(P::Integer)),
        "object_key" => (
            vec![p(P::Object), p(P::Integer)],
            Term::Optional(Box::new(p(P::Symbol))),
        ),
        "object_entry_type" => (vec![p(P::Object), p(P::Integer)], p(P::Type)),
        "object_concat" => (vec![p(P::Object), p(P::Object)], p(P::Object)),
        "object_remove" => (vec![p(P::Object), p(P::Integer)], p(P::Object)),
        "object_slice" => (
            vec![p(P::Object), p(P::Integer), p(P::Integer)],
            p(P::Object),
        ),
        "build_newtype" => (vec![p(P::Symbol), p(P::Type)], p(P::Type)),
        "build_struct" => (
            vec![p(P::Symbol), list(p(P::Symbol))?, list(p(P::Type))?],
            p(P::Type),
        ),
        "build_enum" | "build_enum_paths" | "build_symbol_enum_paths" | "build_bits_enum_paths" => {
            let paths = if name == "build_enum" {
                list(p(P::Symbol))?
            } else {
                list(list(p(P::Symbol))?)?
            };
            let mut inputs = vec![
                p(P::Symbol),
                paths.clone(),
                paths,
                list(p(P::Symbol))?,
                list(list(p(P::Symbol))?)?,
                list(list(p(P::Type))?)?,
            ];
            if name == "build_symbol_enum_paths" {
                inputs.push(list(p(P::Symbol))?);
            } else if name == "build_bits_enum_paths" {
                inputs.extend([
                    p(P::Integer),
                    Term::Optional(Box::new(p(P::Type))),
                    list(p(P::Integer))?,
                    list(p(P::Integer))?,
                    list(list(p(P::Integer))?)?,
                ]);
            }
            (inputs, p(P::Type))
        }
        "newtype_representation" => (vec![p(P::Type)], p(P::Type)),
        "reflect_callable" => (vec![p(P::Type)], p(P::Object)),
        "type_id" => (vec![p(P::Type)], p(P::U128)),
        "type_name" => (vec![p(P::Type)], p(P::Str)),
        "struct_field_types" | "record_field_types" => (vec![p(P::Type)], list(p(P::Type))?),
        "struct_field_spans" | "record_field_spans" | "enum_variant_spans" => {
            let Some(span_decl) = source_span else {
                return Ok(None);
            };
            (
                vec![p(P::Type)],
                list(Term::Nominal {
                    declaration: span_decl,
                    arguments: vec![],
                })?,
            )
        }
        "declaration_span" => {
            let Some(span_decl) = source_span else {
                return Ok(None);
            };
            (
                vec![p(P::Type)],
                Term::Nominal {
                    declaration: span_decl,
                    arguments: vec![],
                },
            )
        }
        "enum_variant_field_spans" => {
            let Some(span_decl) = source_span else {
                return Ok(None);
            };
            (
                vec![p(P::Type)],
                list(list(Term::Nominal {
                    declaration: span_decl,
                    arguments: vec![],
                })?)?,
            )
        }
        "struct_field_names"
        | "record_field_names"
        | "enum_variant_shapes"
        | "enum_symbol_values" => (vec![p(P::Type)], list(p(P::Symbol))?),
        "enum_group_paths" | "enum_variant_paths" | "enum_variant_field_names" => {
            (vec![p(P::Type)], list(list(p(P::Symbol))?)?)
        }
        "enum_variant_field_types" => (vec![p(P::Type)], list(list(p(P::Type))?)?),
        "enum_bit_width" => (vec![p(P::Type)], p(P::Integer)),
        "enum_bit_base_type" => (vec![p(P::Type)], Term::Optional(Box::new(p(P::Type)))),
        "enum_bit_masks" | "enum_bit_values" => (vec![p(P::Type)], list(p(P::Integer))?),
        "enum_bit_offsets" => (vec![p(P::Type)], list(list(p(P::Integer))?)?),
        "implicit_caller" | "implicit_module" | "implicit_package" => {
            let Some(context_decl) = call_context else {
                return Ok(None);
            };
            (
                vec![Term::Nominal {
                    declaration: context_decl,
                    arguments: vec![],
                }],
                p(P::Str),
            )
        }
        "implicit_file" => {
            let Some(desc_decl) = call_description else {
                return Ok(None);
            };
            (
                vec![Term::Nominal {
                    declaration: desc_decl,
                    arguments: vec![],
                }],
                p(P::Str),
            )
        }
        "implicit_line" => {
            let Some(desc_decl) = call_description else {
                return Ok(None);
            };
            (
                vec![Term::Nominal {
                    declaration: desc_decl,
                    arguments: vec![],
                }],
                p(P::U32),
            )
        }
        "implicit_src" => {
            let (Some(desc_decl), Some(span_decl)) = (call_description, source_span) else {
                return Ok(None);
            };
            (
                vec![Term::Nominal {
                    declaration: desc_decl,
                    arguments: vec![],
                }],
                Term::Nominal {
                    declaration: span_decl,
                    arguments: vec![],
                },
            )
        }
        "tuple_len" => (vec![p(P::Type)], Term::Optional(Box::new(p(P::Usize)))),
        "tuple_elem" => (
            vec![p(P::Type), p(P::Usize)],
            Term::Optional(Box::new(p(P::Type))),
        ),
        "compile_error" => (vec![p(P::Str)], p(P::Never)),
        "emit_diagnostic" => (
            vec![p(P::U8), p(P::Str), p(P::Str), p(P::Usize), p(P::Usize)],
            p(P::Void),
        ),
        _ => return Ok(None),
    };
    let comptime_fn = Term::ComptimeFunction(Box::new(Term::Function {
        parameters: inputs
            .into_iter()
            .map(|ty| Parameter {
                sort: Sort::Runtime,
                ty,
            })
            .collect(),
        result: Box::new(output),
    }));
    Ok(Some(if matches!(name, "tuple_len" | "tuple_elem") {
        Term::PureFunction(Box::new(comptime_fn))
    } else {
        comptime_fn
    }))
}

pub(super) fn text_query(name: &str) -> Option<n::TextQueryKind> {
    Some(match name {
        "str_byte_length" => n::TextQueryKind::ByteLength,
        "str_byte" => n::TextQueryKind::Byte,
        "str_slice" => n::TextQueryKind::Slice,
        "str_concat" => n::TextQueryKind::Concat,
        "str_from_char" => n::TextQueryKind::FromChar,
        "symbol_byte_length" => n::TextQueryKind::SymbolByteLength,
        "symbol_byte" => n::TextQueryKind::SymbolByte,
        _ => return None,
    })
}

// Definition publication allocates a new nominal identity on every invocation.
// A Type result alone does not make these operations pure or memoizable.
pub(super) fn publishes_definition(name: &str) -> bool {
    matches!(
        name,
        "build_newtype"
            | "build_struct"
            | "build_enum"
            | "build_enum_paths"
            | "build_symbol_enum_paths"
            | "build_bits_enum_paths"
    )
}

/// Concrete operation bindings select a machine domain without granting a
/// coercion, a host-sized interpretation, or a new generic language rule.
pub(super) fn integer_representation(ty: &Term) -> bool {
    let signature = match ty {
        Term::ComptimeFunction(signature) => signature.as_ref(),
        ty => ty,
    };
    let Term::Function { parameters, result } = signature else {
        return false;
    };
    parameters.len() == 1
        && parameters[0].sort == Sort::Runtime
        && **result == p(P::U128)
        && n::integer_representation_valid(&parameters[0].ty, result)
}

/// Checked runtime/comptime machine-integer conversion returns `?Dst`.
pub(super) fn try_integer_convert(ty: &Term) -> bool {
    let signature = match ty {
        Term::ComptimeFunction(signature) => signature.as_ref(),
        ty => ty,
    };
    let Term::Function { parameters, result } = signature else {
        return false;
    };
    parameters.len() == 1
        && parameters[0].sort == Sort::Runtime
        && parameters[0].ty != p(P::Never)
        && n::try_integer_convert_valid(&parameters[0].ty, result)
}

/// Checked Integer conversions are comptime-only. Their result domain is part
/// of the callable signature, not inferred from the representation of a value.
pub(super) fn integer_conversion(ty: &Term) -> bool {
    let Term::ComptimeFunction(signature) = ty else {
        return false;
    };
    let Term::Function { parameters, result } = signature.as_ref() else {
        return false;
    };
    parameters.len() == 1
        && parameters[0].sort == Sort::Runtime
        && parameters[0].ty != p(P::Never)
        && n::comptime_integer_conversion_valid(&parameters[0].ty, result)
}

/// Checked comptime Float-to-IEEE conversions are comptime-only.
pub(super) fn float_conversion(ty: &Term) -> bool {
    let Term::ComptimeFunction(signature) = ty else {
        return false;
    };
    let Term::Function { parameters, result } = signature.as_ref() else {
        return false;
    };
    parameters.len() == 1
        && parameters[0].sort == Sort::Runtime
        && parameters[0].ty != p(P::Never)
        && n::comptime_float_conversion_valid(&parameters[0].ty, result)
}
