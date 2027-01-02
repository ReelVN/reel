//! Early lowering-admission checks run during semantic analysis.
//!
//! Surfacing unsupported constructs here gives editors (`aside-lsp`) and `reel check`
//! immediate, actionable diagnostics instead of failing later at bytecode lowering.
use super::{AnalysisContext, AnalysisLimits, ModuleDiagnostic};
use crate::{
    Diagnostic, DiagnosticCode as D, Fix, SyntaxKind as K, TextRange,
    hir::{
        AnalyzedModule, BindingOrigin, ExternalBindingKind, ExternalTarget, Form, FunctionKind,
        Hir, HirKind as H, NodeId,
    },
    semantic::Intrinsic,
};

/// Check analyzed modules for constructs that semantic binding accepts but bytecode
/// lowering does not support.
pub(crate) fn check(
    modules: &[AnalyzedModule],
    limits: AnalysisLimits,
    diagnostics: &mut Vec<ModuleDiagnostic>,
) -> usize {
    let mut work = 0usize;
    let max_diags = limits.max_diagnostics.max(1);
    for module in modules {
        if diagnostics.len() >= max_diags {
            break;
        }
        let hir = module.hir();
        let canonical = module.canonical_path().to_owned();
        let mut emit = |diagnostic: Diagnostic| {
            if diagnostics.len() < max_diags {
                diagnostics.push(ModuleDiagnostic {
                    module: canonical.clone(),
                    diagnostic,
                });
            }
        };

        // 0. Non-module entry-context checks (mirrors lowering/build/admission.rs).
        if module.entry_context() != AnalysisContext::Module {
            let root_scope = module.facts().first().and_then(|fact| fact.scope);
            for symbol in module.symbols() {
                work = work.saturating_add(1);
                if symbol.origin == BindingOrigin::EntryLocal {
                    emit(Diagnostic::error(
                        D::InvalidControl,
                        symbol.declaration,
                        "entry-local bindings require a module initializer or a real author function",
                    ));
                }
            }
            for &sym in module.exports() {
                work = work.saturating_add(1);
                let symbol = &module.symbols()[sym.0 as usize];
                if root_scope != Some(symbol.scope) {
                    emit(Diagnostic::error(
                        D::InvalidControl,
                        symbol.declaration,
                        "only root module declarations may be exported",
                    ));
                }
            }
        }

        // 1. Function-level checks (async fn, combined derived+init).
        for func in module.functions() {
            work = work.saturating_add(1);
            if func.kind == FunctionKind::Async {
                let node = hir.node(func.node);
                let mut diagnostic = Diagnostic::error(
                    D::InvalidControl,
                    node.span,
                    "async functions are not supported; Aside functions can await directly without the 'async' keyword",
                );
                if let Some(async_tok) = hir.tokens(func.node).find(|token| token.kind == K::Async)
                {
                    let end = async_tok.span.end();
                    let trailing_end = hir
                        .tokens(func.node)
                        .find(|token| token.kind == K::Fn)
                        .map_or(end, |fn_tok| fn_tok.span.start());
                    // Keep comments and line breaks between the modifier and fn.
                    let spaces = hir
                        .text(TextRange::new(end, trailing_end.max(end)))
                        .bytes()
                        .take_while(|b| matches!(b, b' ' | b'\t'))
                        .count();
                    let fix_range = TextRange::new(
                        async_tok.span.start(),
                        end + crate::TextSize::from(spaces as u32),
                    );
                    diagnostic.range = async_tok.span;
                    diagnostic.fix = Some(Fix {
                        range: fix_range,
                        replacement: String::new(),
                    });
                }
                emit(diagnostic);
            }
            if func.declared_context.derived && func.declared_context.init {
                emit(Diagnostic::error(
                    D::InvalidEffect,
                    hir.node(func.node).span,
                    "functions cannot be declared as both derived and init",
                ));
            }
        }

        // 2. Node-level checks.
        for (index, node) in hir.nodes.iter().enumerate() {
            work = work.saturating_add(1);
            let id = NodeId(index as u32);
            match (node.kind, node.form) {
                (H::ArrayPattern, _) => {
                    emit(Diagnostic::error(
                        D::ExpectedPattern,
                        node.span,
                        "array destructuring patterns are not supported; index into the array instead",
                    ));
                }
                (H::RestPattern, Form::Name { .. }) => {
                    emit(Diagnostic::error(
                        D::ExpectedPattern,
                        node.span,
                        "rest pattern bindings ('..name') are not supported",
                    ));
                }
                (H::Spread, _) => {
                    if node.parent.is_none_or(|parent| {
                        !matches!(
                            hir.node(parent).kind,
                            H::Arguments | H::Array | H::Object | H::ExpressionStatement
                        )
                    }) {
                        emit(Diagnostic::error(
                            D::InvalidRest,
                            node.span,
                            "spread ('...') is only supported in call arguments, array literals, and object literals",
                        ));
                    }
                }
                (
                    H::While,
                    Form::Condition {
                        pattern: Some(_), ..
                    },
                ) => {
                    emit(Diagnostic::error(
                        D::InvalidControl,
                        node.span,
                        "'while let' loops are not supported; use 'loop' with 'match' instead",
                    ));
                }
                (
                    H::For,
                    Form::For {
                        asynchronous: true, ..
                    },
                ) => {
                    emit(Diagnostic::error(
                        D::InvalidControl,
                        node.span,
                        "'for await' loops are not supported",
                    ));
                }
                (H::For, Form::For { pattern, .. }) => {
                    check_binding_pattern(hir, pattern, &mut emit);
                }
                (H::Let, Form::Binding { pattern, .. }) => {
                    if !is_class_member(hir, id) {
                        check_binding_pattern(hir, pattern, &mut emit);
                    }
                }
                (H::Assignment, Form::Binary { left, .. }) => {
                    check_assignment_target(module, left, &mut emit);
                }
                (
                    H::Call,
                    Form::Call {
                        callee,
                        arguments,
                        children,
                        ..
                    },
                ) => {
                    check_intrinsic_call(module, id, callee, arguments, children, &mut emit);
                }
                (H::Prefix, Form::Unary { operator, .. }) if operator.kind == K::Yield => {
                    emit(Diagnostic::error(
                        D::InvalidControl,
                        node.span,
                        "'yield' is only supported inside a generator function",
                    ));
                }
                _ => {}
            }
        }
    }
    work
}

fn is_class_member(hir: &Hir, id: NodeId) -> bool {
    let Some(parent) = hir.node(id).parent else {
        return false;
    };
    let parent_node = hir.node(parent);
    if parent_node.kind == H::Class {
        return true;
    }
    if matches!(parent_node.form, Form::Modified { .. })
        && let Some(grandparent) = parent_node.parent
    {
        return hir.node(grandparent).kind == H::Class;
    }
    false
}

fn check_binding_pattern(hir: &Hir, pattern: NodeId, emit: &mut impl FnMut(Diagnostic)) {
    let node = hir.node(pattern);
    match node.kind {
        H::NamePattern | H::WildcardPattern => {}
        H::GroupPattern => {
            if let Form::Single { child } = node.form {
                check_binding_pattern(hir, child, emit);
            }
        }
        H::TypePattern => {
            if let Form::TypePattern { pattern, .. } = node.form {
                check_binding_pattern(hir, pattern, emit);
            }
        }
        H::ArrayPattern => {
            // Already reported at the node level.
        }
        H::RestPattern if matches!(node.form, Form::Name { .. }) => {
            // Already reported at the node level.
        }
        H::TuplePattern => {
            for child in hir.children(pattern) {
                check_binding_pattern(hir, child, emit);
            }
        }
        H::ObjectPattern => {
            for field in hir.children(pattern) {
                let field_node = hir.node(field);
                match field_node.form {
                    Form::PatternField {
                        default: Some(_), ..
                    } => {
                        emit(Diagnostic::error(
                            D::ExpectedPattern,
                            field_node.span,
                            "default values in object destructuring bindings are not supported; use '??' after binding instead",
                        ));
                    }
                    Form::PatternField {
                        pattern: Some(sub),
                        default: None,
                        ..
                    } => {
                        check_binding_pattern(hir, sub, emit);
                    }
                    Form::PatternField {
                        pattern: None,
                        default: None,
                        ..
                    } => {}
                    _ => {
                        emit(Diagnostic::error(
                            D::ExpectedPattern,
                            field_node.span,
                            "binding patterns only support names, '_', fixed tuples, and object fields",
                        ));
                    }
                }
            }
        }
        _ => {
            emit(Diagnostic::error(
                D::ExpectedPattern,
                node.span,
                "binding patterns only support names, '_', fixed tuples, and object fields",
            ));
        }
    }
}

fn unwrap_group(hir: &Hir, mut node: NodeId) -> NodeId {
    let mut depth = 0usize;
    while let (H::Group, Form::Single { child }) = (hir.node(node).kind, hir.node(node).form) {
        depth += 1;
        if depth > 128 {
            break;
        }
        node = child;
    }
    node
}

fn check_assignment_target(
    module: &AnalyzedModule,
    left: NodeId,
    emit: &mut impl FnMut(Diagnostic),
) {
    let hir = module.hir();
    let target = unwrap_group(hir, left);
    let node = hir.node(target);
    match (node.kind, node.form) {
        (H::Name, _) => {}
        (H::Member, Form::Member { optional: true, .. })
        | (H::Member, Form::Member { chain: true, .. })
        | (H::Index, Form::Index { optional: true, .. })
        | (H::Index, Form::Index { chain: true, .. }) => {
            emit(Diagnostic::error(
                D::InvalidAssignment,
                node.span,
                "cannot assign through an optional chain ('?.')",
            ));
        }
        (
            H::Member,
            Form::Member {
                optional: false,
                chain: false,
                ..
            },
        ) => {
            if let Some(binding) = module.external_binding(ExternalTarget::Node(target))
                && binding.kind == ExternalBindingKind::Reference
                && binding.descriptor.reference.is_some()
            {
                emit(Diagnostic::error(
                    D::ImmutableBinding,
                    node.span,
                    "imported bindings are read-only and cannot be reassigned",
                ));
            }
        }
        (
            H::Index,
            Form::Index {
                optional: false,
                chain: false,
                ..
            },
        ) => {}
        _ => {
            emit(Diagnostic::error(
                D::InvalidAssignment,
                node.span,
                "destructuring assignment is not supported; assign to each target separately",
            ));
        }
    }
}

fn callee_intrinsic(module: &AnalyzedModule, callee: NodeId) -> Option<Intrinsic> {
    if let Some(binding) = module.external_binding(ExternalTarget::Node(callee))
        && let Some(intrinsic) = binding.descriptor.intrinsic
    {
        return Some(intrinsic);
    }
    let sym = module.facts()[callee.0 as usize].symbol?;
    module
        .external_binding(ExternalTarget::Symbol(sym))
        .and_then(|binding| binding.descriptor.intrinsic)
}

fn check_intrinsic_call(
    module: &AnalyzedModule,
    call: NodeId,
    callee: NodeId,
    arguments: Option<NodeId>,
    children: Option<NodeId>,
    emit: &mut impl FnMut(Diagnostic),
) {
    let Some(intrinsic) = callee_intrinsic(module, callee) else {
        return;
    };
    let hir = module.hir();
    let call_span = hir.node(call).span;
    match intrinsic {
        Intrinsic::ValueOf => {
            let mut args = arguments.into_iter().flat_map(|list| hir.children(list));
            let valid = children.is_none()
                && matches!(
                    args.next().map(|arg| hir.node(arg).form),
                    Some(Form::Argument { name: None, .. })
                )
                && args.next().is_none();
            if !valid {
                emit(Diagnostic::error(
                    D::InvalidCall,
                    call_span,
                    "'value_of' requires exactly one positional argument",
                ));
            }
        }
        Intrinsic::Bind => {
            if children.is_some() {
                emit(Diagnostic::error(
                    D::InvalidCall,
                    call_span,
                    "'bind' does not accept a children block",
                ));
                return;
            }
            let mut args = arguments.into_iter().flat_map(|list| hir.children(list));
            let first = match args.next().map(|arg| hir.node(arg).form) {
                Some(Form::Argument { name: None, value }) => value,
                _ => {
                    emit(Diagnostic::error(
                        D::InvalidCall,
                        call_span,
                        "'bind' requires a positional property location as its first argument",
                    ));
                    return;
                }
            };
            let target = unwrap_group(hir, first);
            let target_node = hir.node(target);
            match (target_node.kind, target_node.form) {
                (
                    H::Member,
                    Form::Member {
                        optional: false,
                        chain: false,
                        ..
                    },
                )
                | (
                    H::Index,
                    Form::Index {
                        optional: false,
                        chain: false,
                        ..
                    },
                ) => {}
                _ => {
                    emit(Diagnostic::error(
                        D::InvalidCall,
                        target_node.span,
                        "'bind' requires a property or index location (for example, 'model.field')",
                    ));
                }
            }
            for arg in args {
                let arg_node = hir.node(arg);
                match arg_node.form {
                    Form::Argument {
                        name: Some(name_tok),
                        ..
                    } => {
                        if let Some(name_id) = name_tok.name
                            && !matches!(hir.name(name_id), "scale" | "offset")
                        {
                            emit(Diagnostic::error(
                                D::InvalidCall,
                                name_tok.span,
                                format!(
                                    "unknown 'bind' option '{}'; expected 'scale' or 'offset'",
                                    hir.name(name_id)
                                ),
                            ));
                        }
                    }
                    _ => {
                        emit(Diagnostic::error(
                            D::InvalidCall,
                            arg_node.span,
                            "'bind' only accepts named 'scale' and 'offset' options after the property location",
                        ));
                    }
                }
            }
        }
        _ => {}
    }
}
