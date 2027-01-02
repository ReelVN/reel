//! Fold pure host-constant conditions after ordinary semantic analysis.
use super::*;
use crate::semantic::CompileConstant;

use std::cmp::Ordering;

enum Step {
    Read(h::NodeId),
    Unary(K),
    Binary(K),
    Right(K, h::NodeId),
}

pub(super) struct Evaluator<'m, 'b> {
    pub(super) m: &'m h::AnalyzedModule,
    pub(super) b: &'b mut Budget,
}

impl Evaluator<'_, '_> {
    pub(super) fn external_constant(
        &mut self,
        node: h::NodeId,
    ) -> Result<Option<bc::Const>, Box<Error>> {
        if !matches!(self.m.hir().node(node).kind, H::Name | H::Member) {
            return Ok(None);
        }
        self.b
            .work(1 + 2 * ExternalTarget::lookup_work(self.m.external_bindings().len()) as u64)?;
        let Some(value) = self
            .m
            .bound_external(node)
            .filter(|binding| {
                binding.kind == h::ExternalBindingKind::Reference
                    || (binding.descriptor.intrinsic == Some(crate::semantic::Intrinsic::EnumCase)
                        && binding.descriptor.signature.is_none())
            })
            .and_then(|binding| binding.descriptor.constant.as_deref())
        else {
            return Ok(None);
        };
        Ok(Some(match value {
            CompileConstant::Null => bc::Const::Null,
            CompileConstant::Bool(v) => bc::Const::Bool(*v),
            CompileConstant::Int(v) => bc::Const::Int(*v),
            CompileConstant::FloatBits(v) => bc::Const::FloatBits(*v),
            CompileConstant::Utf8(v) => bc::Const::Utf8(self.b.string(v)?.into()),
        }))
    }

    fn release_constant(&mut self, value: Option<bc::Const>) {
        if let Some(bc::Const::Utf8(text)) = value {
            self.b.release_bytes(text.len());
        }
    }

    /// Evaluate a pure constant scalar expression iteratively with work accounting.
    /// Any dynamic operand, overflow, division by zero, NaN result, or type error
    /// returns `Ok(None)` so runtime lowering preserves exact fault behavior and spans.
    pub(super) fn constant_value(
        &mut self,
        root: h::NodeId,
    ) -> Result<Option<bc::Const>, Box<Error>> {
        let mut steps = Vec::new();
        let mut values = Vec::new();
        self.b.push(&mut steps, Step::Read(root))?;
        while let Some(step) = steps.pop() {
            self.b.work(1)?;
            match step {
                Step::Read(node) => {
                    self.b.span = self.m.hir().node(node).span;
                    if let Some(value) = self.external_constant(node)? {
                        self.b.push(&mut values, Some(value))?;
                        continue;
                    }
                    match (self.m.hir().node(node).kind, self.m.hir().node(node).form) {
                        (H::Group, Form::Single { child }) => {
                            self.b.push(&mut steps, Step::Read(child))?;
                        }
                        (H::Prefix, Form::Unary { operator, value })
                            if operator.kind == K::Minus
                                && matches!(
                                    self.m.hir().node(value).form,
                                    Form::Literal { token } if token.kind == K::Number
                                ) =>
                        {
                            let Form::Literal { token } = self.m.hir().node(value).form else {
                                unreachable!()
                            };
                            let text = self.m.hir().text(token.span);
                            let constant = self.number(text, true)?;
                            self.b.push(&mut values, Some(constant))?;
                        }
                        (H::Prefix, Form::Unary { operator, value })
                            if matches!(operator.kind, K::Bang | K::Minus | K::Plus | K::Tilde) =>
                        {
                            self.b.push(&mut steps, Step::Unary(operator.kind))?;
                            self.b.push(&mut steps, Step::Read(value))?;
                        }
                        (
                            H::Binary,
                            Form::Binary {
                                left,
                                operator,
                                right,
                            },
                        ) if is_foldable_binary(operator.kind) => {
                            self.b.push(&mut steps, Step::Right(operator.kind, right))?;
                            self.b.push(&mut steps, Step::Read(left))?;
                        }
                        _ => {
                            let value = self.literal_constant(node)?;
                            self.b.push(&mut values, value)?;
                        }
                    }
                }
                Step::Unary(operator) => {
                    let value = values.pop().expect("constant operand");
                    let result = value.as_ref().and_then(|v| fold_unary(operator, v));
                    self.release_constant(value);
                    self.b.push(&mut values, result)?;
                }
                Step::Right(operator, right) => {
                    let left = values.last().expect("left constant");
                    let skip = left.is_none()
                        || matches!(
                            (operator, left),
                            (K::AndAnd, Some(bc::Const::Bool(false)))
                                | (K::OrOr, Some(bc::Const::Bool(true)))
                        );
                    if !skip {
                        self.b.push(&mut steps, Step::Binary(operator))?;
                        self.b.push(&mut steps, Step::Read(right))?;
                    }
                }
                Step::Binary(operator) => {
                    let right = values.pop().expect("right constant");
                    let left = values.pop().expect("left constant");
                    if let (Some(bc::Const::Utf8(a)), Some(bc::Const::Utf8(b))) = (&left, &right) {
                        self.b.work(a.len().min(b.len()) as u64)?;
                    }
                    let result = match (&left, &right) {
                        (Some(a), Some(b)) => fold_binary(operator, a, b),
                        _ => None,
                    };
                    self.release_constant(left);
                    self.release_constant(right);
                    self.b.push(&mut values, result)?;
                }
            }
        }
        let value = values.pop().expect("root constant");
        self.b.release(steps);
        self.b.release(values);
        Ok(value)
    }

    /// Use an explicit stack so long boolean chains do not grow the Rust stack.
    /// Unknown operands keep their original runtime evaluation and diagnostics.
    pub(super) fn constant_condition(
        &mut self,
        root: h::NodeId,
    ) -> Result<Option<bool>, Box<Error>> {
        let value = self.constant_value(root)?;
        let result = match value {
            Some(bc::Const::Bool(v)) => Some(v),
            _ => None,
        };
        self.release_constant(value);
        Ok(result)
    }
}

fn is_foldable_binary(op: K) -> bool {
    matches!(
        op,
        K::Plus
            | K::Minus
            | K::Star
            | K::Slash
            | K::Percent
            | K::Amp
            | K::Pipe
            | K::Caret
            | K::Shl
            | K::Shr
            | K::Lt
            | K::Le
            | K::Gt
            | K::Ge
            | K::EqEq
            | K::NotEq
            | K::AndAnd
            | K::OrOr
    )
}

fn fold_unary(op: K, value: &bc::Const) -> Option<bc::Const> {
    match (op, value) {
        (K::Bang, bc::Const::Bool(v)) => Some(bc::Const::Bool(!v)),
        (K::Tilde, bc::Const::Int(v)) => Some(bc::Const::Int(!v)),
        (K::Plus, bc::Const::Int(v)) if (-(1i64 << 47)..(1i64 << 47)).contains(v) => {
            Some(bc::Const::Int(*v))
        }
        (K::Plus, bc::Const::FloatBits(bits)) => Some(bc::Const::FloatBits(*bits)),
        (K::Minus, bc::Const::Int(v)) => v.checked_neg().map(bc::Const::Int),
        (K::Minus, bc::Const::FloatBits(bits)) => {
            let f = -f64::from_bits(*bits);
            (!f.is_nan()).then(|| bc::Const::FloatBits(f.to_bits()))
        }
        _ => None,
    }
}

fn fold_binary(op: K, left: &bc::Const, right: &bc::Const) -> Option<bc::Const> {
    match op {
        K::AndAnd => match (left, right) {
            (bc::Const::Bool(a), bc::Const::Bool(b)) => Some(bc::Const::Bool(*a && *b)),
            _ => None,
        },
        K::OrOr => match (left, right) {
            (bc::Const::Bool(a), bc::Const::Bool(b)) => Some(bc::Const::Bool(*a || *b)),
            _ => None,
        },
        K::EqEq | K::NotEq => {
            scalar_equal(left, right).map(|equal| bc::Const::Bool(equal == (op == K::EqEq)))
        }
        K::Lt | K::Le | K::Gt | K::Ge => {
            let order = numeric_compare(left, right)?;
            let matched = match op {
                K::Lt => order == Some(Ordering::Less),
                K::Le => matches!(order, Some(Ordering::Less | Ordering::Equal)),
                K::Gt => order == Some(Ordering::Greater),
                K::Ge => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
                _ => unreachable!(),
            };
            Some(bc::Const::Bool(matched))
        }
        _ => fold_arithmetic(op, left, right),
    }
}

fn fold_arithmetic(op: K, left: &bc::Const, right: &bc::Const) -> Option<bc::Const> {
    if let (bc::Const::Int(x), bc::Const::Int(y)) = (left, right) {
        let out = match op {
            K::Plus => x.checked_add(*y)?,
            K::Minus => x.checked_sub(*y)?,
            K::Star => x.checked_mul(*y)?,
            K::Slash | K::Percent => {
                if *y == 0 || (*x == i64::MIN && *y == -1) {
                    return None;
                }
                if op == K::Slash { x / y } else { x % y }
            }
            K::Amp => x & y,
            K::Pipe => x | y,
            K::Caret => x ^ y,
            K::Shl | K::Shr => {
                if !(0..64).contains(y) {
                    return None;
                }
                if op == K::Shl {
                    x.wrapping_shl(*y as u32)
                } else {
                    x >> y
                }
            }
            _ => return None,
        };
        return Some(bc::Const::Int(out));
    }
    let (x, y) = match (left, right) {
        (bc::Const::FloatBits(a), bc::Const::FloatBits(b)) => {
            (f64::from_bits(*a), f64::from_bits(*b))
        }
        (bc::Const::FloatBits(a), bc::Const::Int(b)) => (f64::from_bits(*a), *b as f64),
        (bc::Const::Int(a), bc::Const::FloatBits(b)) => (*a as f64, f64::from_bits(*b)),
        _ => return None,
    };
    let out = match op {
        K::Plus => x + y,
        K::Minus => x - y,
        K::Star => x * y,
        K::Slash | K::Percent => {
            if y == 0.0 {
                return None;
            }
            if op == K::Slash { x / y } else { x % y }
        }
        _ => return None,
    };
    (!out.is_nan()).then(|| bc::Const::FloatBits(out.to_bits()))
}

/// Match `aside-vm`'s exact `compare_int_float` semantics.
fn compare_int_float(integer: i64, float: f64) -> Option<Ordering> {
    if float.is_nan() {
        return None;
    }
    if float >= 9223372036854775808.0 {
        return Some(Ordering::Less);
    }
    if float < -9223372036854775808.0 {
        return Some(Ordering::Greater);
    }
    match integer.cmp(&(float as i64)) {
        Ordering::Equal => (integer as f64).partial_cmp(&float),
        other => Some(other),
    }
}

/// Returns `None` if either operand is non-numeric (caller keeps runtime fault);
/// returns `Some(None)` for unordered numeric comparisons (NaN).
fn numeric_compare(left: &bc::Const, right: &bc::Const) -> Option<Option<Ordering>> {
    match (left, right) {
        (bc::Const::Int(a), bc::Const::Int(b)) => Some(Some(a.cmp(b))),
        (bc::Const::FloatBits(a), bc::Const::FloatBits(b)) => {
            Some(f64::from_bits(*a).partial_cmp(&f64::from_bits(*b)))
        }
        (bc::Const::Int(a), bc::Const::FloatBits(b)) => {
            Some(compare_int_float(*a, f64::from_bits(*b)))
        }
        (bc::Const::FloatBits(a), bc::Const::Int(b)) => {
            Some(compare_int_float(*b, f64::from_bits(*a)).map(Ordering::reverse))
        }
        _ => None,
    }
}

fn scalar_equal(left: &bc::Const, right: &bc::Const) -> Option<bool> {
    use bc::Const;
    match (left, right) {
        (Const::Null, Const::Null) => Some(true),
        (Const::Bool(a), Const::Bool(b)) => Some(a == b),
        (Const::Int(a), Const::Int(b)) => Some(a == b),
        (Const::FloatBits(a), Const::FloatBits(b)) => {
            Some(f64::from_bits(*a) == f64::from_bits(*b))
        }
        (Const::Int(a), Const::FloatBits(b)) | (Const::FloatBits(b), Const::Int(a)) => {
            Some(compare_int_float(*a, f64::from_bits(*b)) == Some(Ordering::Equal))
        }
        (Const::Utf8(a), Const::Utf8(b)) => Some(a == b),
        _ => None,
    }
}

impl Lowerer<'_> {
    pub(super) fn external_constant(
        &mut self,
        node: h::NodeId,
    ) -> Result<Option<bc::Const>, Box<Error>> {
        Evaluator {
            m: self.m,
            b: &mut self.b,
        }
        .external_constant(node)
    }
    pub(super) fn constant_value(
        &mut self,
        node: h::NodeId,
    ) -> Result<Option<bc::Const>, Box<Error>> {
        Evaluator {
            m: self.m,
            b: &mut self.b,
        }
        .constant_value(node)
    }
    pub(super) fn constant_condition(
        &mut self,
        node: h::NodeId,
    ) -> Result<Option<bool>, Box<Error>> {
        Evaluator {
            m: self.m,
            b: &mut self.b,
        }
        .constant_condition(node)
    }
}

pub(in crate::lowering) fn selection(
    m: &h::AnalyzedModule,
    b: &mut Budget,
) -> Result<Vec<u8>, Box<Error>> {
    let mut selected = b.filled(m.hir().nodes.len(), 0)?;
    let mut pending = Vec::new();
    b.push(&mut pending, h::NodeId(0))?;
    while let Some(node) = pending.pop() {
        b.work(1)?;
        selected[node.0 as usize] = 1;
        if let (
            H::If,
            Form::Condition {
                pattern: None,
                condition,
                body,
                otherwise,
            },
        ) = (m.hir().node(node).kind, m.hir().node(node).form)
            && let Some(value) = (Evaluator { m, b }).constant_condition(condition)?
        {
            if let Some(branch) = if value { Some(body) } else { otherwise } {
                b.push(&mut pending, branch)?;
            }
            continue;
        }
        for child in m.hir().children(node) {
            b.push(&mut pending, child)?;
        }
    }
    b.release(pending);
    Ok(selected)
}

pub(in crate::lowering) fn condition(
    module: &h::AnalyzedModule,
    node: h::NodeId,
    budget: &mut Budget,
) -> Result<Option<bool>, Box<Error>> {
    Evaluator {
        m: module,
        b: budget,
    }
    .constant_condition(node)
}
