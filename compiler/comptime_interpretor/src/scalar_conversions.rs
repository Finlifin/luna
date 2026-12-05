//! Exact integer conversion and representation reads after operand evaluation.
use super::*;

impl Interpreter<'_> {
    pub(super) fn convert_comptime_integer(
        &mut self,
        scalar: Scalar<'_>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        self.check_retained_value(&value, scalar.left, Some(source))?;
        let integer = match value {
            Value::Integer(value) => value,
            Value::UnsignedInteger(value) => comptime_runtime::Integer::from_u128(value),
            Value::SignedInteger(value) => comptime_runtime::Integer::from_i128(value),
            _ => return Err(self.failure(ErrorKind::Type, Some(source))),
        };
        let Term::Primitive(target) = *scalar.result else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        if target == Primitive::Integer {
            return Ok(Value::Integer(integer));
        }
        let (signed, width) = self
            .integer_layout(target)
            .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
        self.tick(Some(source))?;
        if signed {
            integer.to_signed(width).map(Value::SignedInteger)
        } else {
            integer.to_unsigned(width).map(Value::UnsignedInteger)
        }
        .map_err(|_| self.failure(ErrorKind::MachineOverflow, Some(source)))
    }

    pub(super) fn convert_comptime_float(
        &mut self,
        scalar: Scalar<'_>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        self.check_retained_value(&value, scalar.left, Some(source))?;
        let Term::Primitive(target) = *scalar.result else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        let decimal = match value {
            Value::Float(decimal) => decimal,
            Value::Integer(int) => self.integer_operation(Some(source), |budget| {
                comptime_runtime::decimal::DecimalValue::from_integer(&int, budget)
            })?,
            _ => return Err(self.failure(ErrorKind::Type, Some(source))),
        };
        if target == Primitive::Float {
            return Ok(Value::Float(decimal));
        }
        self.tick(Some(source))?;
        self.integer_operation(Some(source), |budget| match target {
            Primitive::F16 => decimal.to_f16_bits(budget).map(Value::Float16),
            Primitive::Bf16 => decimal.to_bf16_bits(budget).map(Value::BFloat16),
            Primitive::F32 => decimal.to_f32_bits(budget).map(Value::Float32),
            Primitive::F64 => decimal.to_f64_bits(budget).map(Value::Float64),
            _ => Err(comptime_runtime::Error::InvalidLiteral),
        })
    }

    pub(super) fn read_integer_representation(
        &mut self,
        scalar: Scalar<'_>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let Term::Primitive(primitive) = *scalar.left else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        let (_, width) = self
            .integer_layout(primitive)
            .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
        self.check_retained_value(&value, scalar.left, Some(source))?;
        let bits = match value {
            Value::UnsignedInteger(value) => value,
            Value::SignedInteger(value) => value as u128,
            _ => return Err(self.failure(ErrorKind::Type, Some(source))),
        };
        Ok(Value::UnsignedInteger(bits & (u128::MAX >> (128 - width))))
    }

    pub(super) fn try_convert_integer(
        &mut self,
        scalar: Scalar<'_>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let Term::Primitive(src) = *scalar.left else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        let (src_signed, src_width) = self
            .integer_layout(src)
            .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
        let Term::Optional(inner) = scalar.result else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        let Term::Primitive(dst) = inner.as_ref() else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        if *dst == Primitive::Char {
            if src != Primitive::U32 {
                return Err(self.failure(ErrorKind::Type, Some(source)));
            }
            self.check_retained_value(&value, scalar.left, Some(source))?;
            let Value::UnsignedInteger(raw) = value else {
                return Err(self.failure(ErrorKind::Type, Some(source)));
            };
            MachineInteger::from_unsigned(raw, 32)
                .map_err(|_| self.failure(ErrorKind::Type, Some(source)))?;
            self.tick(Some(source))?;
            let converted = u32::try_from(raw)
                .ok()
                .and_then(char::from_u32)
                .map(Value::Char);
            return self.complete_optional(scalar.result, converted, source);
        }
        let (dst_signed, dst_width) = self
            .integer_layout(*dst)
            .ok_or_else(|| self.failure(ErrorKind::Type, Some(source)))?;
        self.check_retained_value(&value, scalar.left, Some(source))?;
        let integer = match (&value, src_signed) {
            (Value::UnsignedInteger(raw), false) => {
                MachineInteger::from_unsigned(*raw, src_width as u16)
                    .map_err(|_| self.failure(ErrorKind::Type, Some(source)))?;
                comptime_runtime::Integer::from_u128(*raw)
            }
            (Value::SignedInteger(raw), true) => {
                MachineInteger::from_signed(*raw, src_width as u16)
                    .map_err(|_| self.failure(ErrorKind::Type, Some(source)))?;
                comptime_runtime::Integer::from_i128(*raw)
            }
            _ => return Err(self.failure(ErrorKind::Type, Some(source))),
        };
        self.tick(Some(source))?;
        let converted = if dst_signed {
            integer.to_signed(dst_width).ok().map(Value::SignedInteger)
        } else {
            integer
                .to_unsigned(dst_width)
                .ok()
                .map(Value::UnsignedInteger)
        };
        self.complete_optional(scalar.result, converted, source)
    }

    pub(super) fn convert_primitive(
        &mut self,
        scalar: Scalar<'_>,
        value: Value,
        source: SourceRange,
    ) -> Result<Value, Error> {
        let (Term::Primitive(src), Term::Primitive(dst)) = (scalar.left, scalar.result) else {
            return Err(self.failure(ErrorKind::Type, Some(source)));
        };
        self.check_retained_value(&value, scalar.left, Some(source))?;
        self.tick(Some(source))?;
        if src == dst {
            return Ok(value);
        }
        if matches!(value, Value::AbstractValue { .. }) {
            return Err(self.failure(ErrorKind::AbstractValueUnresolved, Some(source)));
        }
        let invalid = || self.failure(ErrorKind::Type, Some(source));
        match (*src, *dst) {
            (Primitive::Bool, d) => {
                let Value::Bool(flag) = value else {
                    return Err(invalid());
                };
                let (dst_signed, _) = self.integer_layout(d).ok_or_else(invalid)?;
                if dst_signed {
                    Ok(Value::SignedInteger(i128::from(flag)))
                } else {
                    Ok(Value::UnsignedInteger(u128::from(flag)))
                }
            }
            (Primitive::Char, d) => {
                let Value::Char(ch) = value else {
                    return Err(invalid());
                };
                let (dst_signed, dst_width) = self.integer_layout(d).ok_or_else(invalid)?;
                if dst_signed || dst_width < 32 {
                    return Err(invalid());
                }
                Ok(Value::UnsignedInteger(u128::from(u32::from(ch))))
            }
            (Primitive::U8, Primitive::Char) => {
                let Value::UnsignedInteger(raw) = value else {
                    return Err(invalid());
                };
                let byte = u8::try_from(raw).map_err(|_| invalid())?;
                Ok(Value::Char(char::from(byte)))
            }
            (Primitive::F16, Primitive::F32) => {
                let Value::Float16(bits) = value else {
                    return Err(invalid());
                };
                Ok(Value::Float32(f16_to_f32_bits(bits)))
            }
            (Primitive::F16, Primitive::F64) => {
                let Value::Float16(bits) = value else {
                    return Err(invalid());
                };
                let widened = f64::from(f32::from_bits(f16_to_f32_bits(bits)));
                Ok(Value::Float64(widened.to_bits()))
            }
            (Primitive::Bf16, Primitive::F32) => {
                let Value::BFloat16(bits) = value else {
                    return Err(invalid());
                };
                Ok(Value::Float32(bf16_to_f32_bits(bits)))
            }
            (Primitive::Bf16, Primitive::F64) => {
                let Value::BFloat16(bits) = value else {
                    return Err(invalid());
                };
                let widened = f64::from(f32::from_bits(bf16_to_f32_bits(bits)));
                Ok(Value::Float64(widened.to_bits()))
            }
            (Primitive::F32, Primitive::F64) => {
                let Value::Float32(bits) = value else {
                    return Err(invalid());
                };
                let widened = f64::from(f32::from_bits(bits));
                Ok(Value::Float64(widened.to_bits()))
            }
            (Primitive::U8 | Primitive::U16, Primitive::F32) => {
                let Value::UnsignedInteger(raw) = value else {
                    return Err(invalid());
                };
                Ok(Value::Float32((raw as f32).to_bits()))
            }
            (Primitive::I8 | Primitive::I16, Primitive::F32) => {
                let Value::SignedInteger(raw) = value else {
                    return Err(invalid());
                };
                Ok(Value::Float32((raw as f32).to_bits()))
            }
            (Primitive::U8 | Primitive::U16 | Primitive::U32, Primitive::F64) => {
                let Value::UnsignedInteger(raw) = value else {
                    return Err(invalid());
                };
                Ok(Value::Float64((raw as f64).to_bits()))
            }
            (Primitive::I8 | Primitive::I16 | Primitive::I32, Primitive::F64) => {
                let Value::SignedInteger(raw) = value else {
                    return Err(invalid());
                };
                Ok(Value::Float64((raw as f64).to_bits()))
            }
            (s, Primitive::Integer) => {
                let (src_signed, _) = self.integer_layout(s).ok_or_else(invalid)?;
                match (value, src_signed) {
                    (Value::UnsignedInteger(raw), false) => {
                        Ok(Value::Integer(comptime_runtime::Integer::from_u128(raw)))
                    }
                    (Value::SignedInteger(raw), true) => {
                        Ok(Value::Integer(comptime_runtime::Integer::from_i128(raw)))
                    }
                    _ => Err(invalid()),
                }
            }
            (s, d) => {
                let (Some((src_signed, src_width)), Some((dst_signed, dst_width))) =
                    (self.integer_layout(s), self.integer_layout(d))
                else {
                    return Err(invalid());
                };
                match (src_signed, dst_signed, value) {
                    (false, false, Value::UnsignedInteger(raw)) if src_width <= dst_width => {
                        Ok(Value::UnsignedInteger(raw))
                    }
                    (true, true, Value::SignedInteger(raw)) if src_width <= dst_width => {
                        Ok(Value::SignedInteger(raw))
                    }
                    (false, true, Value::UnsignedInteger(raw)) if src_width < dst_width => {
                        let signed = i128::try_from(raw).map_err(|_| invalid())?;
                        Ok(Value::SignedInteger(signed))
                    }
                    _ => Err(invalid()),
                }
            }
        }
    }
}

fn bf16_to_f32_bits(bits: u16) -> u32 {
    let wide = u32::from(bits) << 16;
    if (bits & 0x7fff) > 0x7f80 {
        wide | 0x0040_0000
    } else {
        wide
    }
}

fn f16_to_f32_bits(bits: u16) -> u32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = (bits >> 10) & 0x1f;
    let frac = u32::from(bits & 0x03ff);
    if exp == 0 {
        if frac == 0 {
            return sign;
        }
        let mut mantissa = frac;
        let mut exponent: i32 = -14;
        while (mantissa & 0x0400) == 0 {
            mantissa <<= 1;
            exponent -= 1;
        }
        let f32_exp = ((exponent + 127) as u32) << 23;
        let f32_frac = (mantissa & 0x03ff) << 13;
        sign | f32_exp | f32_frac
    } else if exp == 0x1f {
        if frac == 0 {
            sign | 0x7f80_0000
        } else {
            sign | 0x7fc0_0000 | (frac << 13)
        }
    } else {
        let f32_exp = (u32::from(exp) + 112) << 23;
        let f32_frac = frac << 13;
        sign | f32_exp | f32_frac
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nir::program::Place;

    const SOURCE: SourceRange = SourceRange { start: 7, end: 11 };

    const INPUT: LocalId = LocalId { owner: 1, index: 0 };

    const TRACE: LocalId = LocalId { owner: 1, index: 1 };

    fn expr(ty: Primitive, kind: K) -> Expr {
        Expr {
            source: SOURCE,
            ty: Term::Primitive(ty),
            kind,
        }
    }

    fn body(representation: bool, input: Primitive, output: Primitive) -> Expr {
        let operand = Box::new(expr(
            input,
            K::Block {
                statements: vec![expr(
                    Primitive::Void,
                    K::Assign {
                        place: Place {
                            root: TRACE,
                            fields: vec![],
                        },
                        value: Box::new(expr(
                            Primitive::Bool,
                            K::Not(Box::new(expr(Primitive::Bool, K::Local(TRACE)))),
                        )),
                    },
                )],
                result: Some(Box::new(expr(input, K::Local(INPUT)))),
            },
        ));
        expr(
            output,
            if representation {
                K::IntegerRepresentation(operand)
            } else {
                K::ComptimeIntegerConvert(operand)
            },
        )
    }

    fn execute(
        vm: &mut Interpreter<'_>,
        body: &Expr,
        env: &mut Environment,
        compiled: bool,
    ) -> Result<Flow, Error> {
        if compiled {
            let code = Arc::new(comptime_compiler::compile(body, &mut 10000).unwrap());
            vm.execute_code(&code, env)
        } else {
            vm.eval(body, env)
        }
    }

    #[test]
    fn scalar_conversion_admission_and_value_errors_keep_operand_effect_order() {
        let package = Package::default();
        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            for (representation, input, output, value, error, observed) in [
                (
                    false,
                    Primitive::Bool,
                    Primitive::U8,
                    Value::Bool(true),
                    ErrorKind::Type,
                    false,
                ),
                (
                    true,
                    Primitive::I8,
                    Primitive::U8,
                    Value::SignedInteger(-1),
                    ErrorKind::Type,
                    false,
                ),
                (
                    false,
                    Primitive::Integer,
                    Primitive::U8,
                    Value::Integer(comptime_runtime::Integer::from_i128(256)),
                    ErrorKind::MachineOverflow,
                    true,
                ),
                (
                    false,
                    Primitive::Integer,
                    Primitive::Usize,
                    Value::Integer(comptime_runtime::Integer::from_i128(1)),
                    ErrorKind::Type,
                    true,
                ),
                (
                    true,
                    Primitive::Isize,
                    Primitive::U128,
                    Value::SignedInteger(-1),
                    ErrorKind::Type,
                    true,
                ),
            ] {
                let mut env = Environment::from([(INPUT, value), (TRACE, Value::Bool(false))]);
                assert_eq!(
                    execute(
                        &mut vm,
                        &body(representation, input, output),
                        &mut env,
                        compiled
                    )
                    .unwrap_err()
                    .kind,
                    error
                );
                assert_eq!(
                    vm.local_value(&env, TRACE, Some(SOURCE)).unwrap(),
                    Value::Bool(observed)
                );
            }
            let query = body(false, Primitive::Integer, Primitive::U8);
            let mut env = Environment::from([
                (
                    INPUT,
                    Value::Integer(comptime_runtime::Integer::from_i128(255)),
                ),
                (TRACE, Value::Bool(false)),
            ]);
            assert!(matches!(
                execute(&mut vm, &query, &mut env, compiled).unwrap(),
                Flow::Value(Value::UnsignedInteger(255))
            ));
            env.insert(TRACE, Value::Bool(false));
            vm.comptime_only = false;
            assert_eq!(
                execute(&mut vm, &query, &mut env, compiled)
                    .unwrap_err()
                    .kind,
                ErrorKind::PhaseMismatch
            );
            assert_eq!(
                vm.local_value(&env, TRACE, Some(SOURCE)).unwrap(),
                Value::Bool(false)
            );
        }
    }

    #[test]
    fn primitive_convert_covers_lossless_conversions_and_display() {
        let mut package = Package::default();
        package.target = Some(nir::target::TargetData::new(64).unwrap());

        let convert_expr = |input: Primitive, output: Primitive| {
            expr(
                output,
                K::PrimitiveConvert(Box::new(expr(input, K::Local(INPUT)))),
            )
        };

        let sample = convert_expr(Primitive::U8, Primitive::U32);
        let (scalar, _, _) = Scalar::expression(&sample).unwrap();
        assert!(scalar.to_string().starts_with("(primitive-convert "));

        for compiled in [false, true] {
            let mut vm = Interpreter::for_comptime(&package, Budget::default()).unwrap();
            let cases: Vec<(Primitive, Primitive, Value, Value)> = vec![
                // Machine integer widening (including usize/isize)
                (
                    Primitive::U8,
                    Primitive::U32,
                    Value::UnsignedInteger(255),
                    Value::UnsignedInteger(255),
                ),
                (
                    Primitive::U8,
                    Primitive::I16,
                    Value::UnsignedInteger(200),
                    Value::SignedInteger(200),
                ),
                (
                    Primitive::I8,
                    Primitive::I64,
                    Value::SignedInteger(-128),
                    Value::SignedInteger(-128),
                ),
                (
                    Primitive::U32,
                    Primitive::Usize,
                    Value::UnsignedInteger(u32::MAX as u128),
                    Value::UnsignedInteger(u32::MAX as u128),
                ),
                (
                    Primitive::Usize,
                    Primitive::U64,
                    Value::UnsignedInteger(123456),
                    Value::UnsignedInteger(123456),
                ),
                (
                    Primitive::Isize,
                    Primitive::I128,
                    Value::SignedInteger(-987654),
                    Value::SignedInteger(-987654),
                ),
                // Bool -> machine integer
                (
                    Primitive::Bool,
                    Primitive::U8,
                    Value::Bool(false),
                    Value::UnsignedInteger(0),
                ),
                (
                    Primitive::Bool,
                    Primitive::I32,
                    Value::Bool(true),
                    Value::SignedInteger(1),
                ),
                (
                    Primitive::Bool,
                    Primitive::Usize,
                    Value::Bool(true),
                    Value::UnsignedInteger(1),
                ),
                // Char <-> unsigned integer
                (
                    Primitive::Char,
                    Primitive::U32,
                    Value::Char('λ'),
                    Value::UnsignedInteger('λ' as u128),
                ),
                (
                    Primitive::Char,
                    Primitive::Usize,
                    Value::Char('A'),
                    Value::UnsignedInteger(65),
                ),
                (
                    Primitive::U8,
                    Primitive::Char,
                    Value::UnsignedInteger(65),
                    Value::Char('A'),
                ),
                // Float widening: f16 -> f32/f64
                (
                    Primitive::F16,
                    Primitive::F32,
                    Value::Float16(0x3c00), // 1.0
                    Value::Float32(1.0_f32.to_bits()),
                ),
                (
                    Primitive::F16,
                    Primitive::F32,
                    Value::Float16(0x8000), // -0.0
                    Value::Float32((-0.0_f32).to_bits()),
                ),
                (
                    Primitive::F16,
                    Primitive::F32,
                    Value::Float16(0x0001), // smallest subnormal 2^-24
                    Value::Float32(f32::from_bits(103 << 23).to_bits()),
                ),
                (
                    Primitive::F16,
                    Primitive::F64,
                    Value::Float16(0xfc00), // -inf
                    Value::Float64(f64::NEG_INFINITY.to_bits()),
                ),
                // Float widening: bf16 -> f32/f64
                (
                    Primitive::Bf16,
                    Primitive::F32,
                    Value::BFloat16(0x3f80), // 1.0
                    Value::Float32(1.0_f32.to_bits()),
                ),
                (
                    Primitive::Bf16,
                    Primitive::F64,
                    Value::BFloat16(0x8000), // -0.0
                    Value::Float64((-0.0_f64).to_bits()),
                ),
                // Float widening: f32 -> f64
                (
                    Primitive::F32,
                    Primitive::F64,
                    Value::Float32((-3.5_f32).to_bits()),
                    Value::Float64((-3.5_f64).to_bits()),
                ),
                // Exact integer -> float
                (
                    Primitive::U16,
                    Primitive::F32,
                    Value::UnsignedInteger(65535),
                    Value::Float32((65535.0_f32).to_bits()),
                ),
                (
                    Primitive::I16,
                    Primitive::F32,
                    Value::SignedInteger(-32768),
                    Value::Float32((-32768.0_f32).to_bits()),
                ),
                (
                    Primitive::U32,
                    Primitive::F64,
                    Value::UnsignedInteger(u32::MAX as u128),
                    Value::Float64((u32::MAX as f64).to_bits()),
                ),
                (
                    Primitive::I32,
                    Primitive::F64,
                    Value::SignedInteger(i32::MIN as i128),
                    Value::Float64((i32::MIN as f64).to_bits()),
                ),
                // Machine integer -> comptime Integer
                (
                    Primitive::I64,
                    Primitive::Integer,
                    Value::SignedInteger(-42),
                    Value::Integer(comptime_runtime::Integer::from_i128(-42)),
                ),
                (
                    Primitive::Usize,
                    Primitive::Integer,
                    Value::UnsignedInteger(99),
                    Value::Integer(comptime_runtime::Integer::from_u128(99)),
                ),
                // Identity
                (
                    Primitive::U8,
                    Primitive::U8,
                    Value::UnsignedInteger(7),
                    Value::UnsignedInteger(7),
                ),
            ];
            for (input, output, val, expected) in cases {
                let mut env = Environment::from([(INPUT, val)]);
                let Flow::Value(actual) =
                    execute(&mut vm, &convert_expr(input, output), &mut env, compiled).unwrap()
                else {
                    panic!("expected value for {input:?} -> {output:?}");
                };
                assert_eq!(actual, expected, "{input:?} -> {output:?}");
            }

            // Signaling NaN widens to quiet NaN for f16 and bf16.
            let mut env = Environment::from([(INPUT, Value::Float16(0x7c01))]);
            let Flow::Value(Value::Float32(bits)) = execute(
                &mut vm,
                &convert_expr(Primitive::F16, Primitive::F32),
                &mut env,
                compiled,
            )
            .unwrap() else {
                panic!("expected f32");
            };
            assert!(f32::from_bits(bits).is_nan() && (bits & 0x0040_0000) != 0);

            let mut env = Environment::from([(INPUT, Value::BFloat16(0x7f81))]);
            let Flow::Value(Value::Float32(bits)) = execute(
                &mut vm,
                &convert_expr(Primitive::Bf16, Primitive::F32),
                &mut env,
                compiled,
            )
            .unwrap() else {
                panic!("expected f32");
            };
            assert!(f32::from_bits(bits).is_nan() && (bits & 0x0040_0000) != 0);

            // Narrowing or lossy conversions are rejected.
            let mut env = Environment::from([(INPUT, Value::UnsignedInteger(1))]);
            assert_eq!(
                execute(
                    &mut vm,
                    &convert_expr(Primitive::U16, Primitive::U8),
                    &mut env,
                    compiled,
                )
                .unwrap_err()
                .kind,
                ErrorKind::Type
            );
            assert_eq!(
                execute(
                    &mut vm,
                    &convert_expr(Primitive::U32, Primitive::F32),
                    &mut env,
                    compiled,
                )
                .unwrap_err()
                .kind,
                ErrorKind::Type
            );

            // Conversion to comptime Integer is rejected in runtime phase.
            vm.comptime_only = false;
            assert_eq!(
                execute(
                    &mut vm,
                    &convert_expr(Primitive::U8, Primitive::Integer),
                    &mut env,
                    compiled,
                )
                .unwrap_err()
                .kind,
                ErrorKind::PhaseMismatch
            );
        }
    }
}
