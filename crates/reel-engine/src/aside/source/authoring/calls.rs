//! Target-specific diagnostics for literal arguments to resolved native calls.
use aside_compiler::{
    Diagnostic, DiagnosticCode, Severity,
    editor::EditorModule,
    hir::{Form, FunctionKind, Hir, HirKind, NodeId, Type},
    lowering::BranchSelection,
    strings::static_text,
};

/// Collect only chapter calls until the active configuration signatures are known.
pub(super) fn check_selected<'a>(
    modules: &[EditorModule<'a>],
    selected: &[BranchSelection],
) -> impl Iterator<Item = (EditorModule<'a>, Diagnostic)> {
    let audio = super::contract("reel::audio::play").expect("audio.play is registered");
    let mut errors = Vec::new();
    let mut plays = Vec::new();
    let mut arities = Vec::new();
    for (&module, branch) in modules.iter().zip(selected) {
        let hir = module.hir();
        for (index, node) in hir.nodes.iter().enumerate() {
            let Form::Call {
                callee,
                arguments: Some(args),
                ..
            } = node.form
            else {
                continue;
            };
            let Some(reference) = module.canonical_reference(callee) else {
                continue;
            };
            if !branch.contains(NodeId(index as u32)) {
                continue;
            }
            match (reference.module.as_str(), reference.export.as_deref()) {
                ("reel::audio", Some("play")) => {
                    if let Some(d) = check_play_arguments(hir, args, &audio.parameters) {
                        errors.push((module, d));
                    }
                }
                ("reel::story", Some("configure")) => arities.push(context_arity(module, args)),
                ("reel::story", Some("play")) => {
                    for (i, arg) in hir.children(args).enumerate() {
                        let Form::Argument { name, value } = hir.node(arg).form else {
                            continue;
                        };
                        if name.map_or(i == 0, |n| {
                            n.name.is_some_and(|n| hir.name(n) == "chapter_id")
                        }) && let Some(chapter) = static_text(hir, value)
                        {
                            plays.push((module, hir.node(value).span, chapter));
                        }
                    }
                }
                _ => (),
            }
        }
    }
    let arity = arities
        .first()
        .copied()
        .unwrap_or(Some(1))
        .filter(|n| arities.iter().all(|other| *other == Some(*n)));
    for (module, span, chapter) in plays {
        let (path, name) = chapter
            .rsplit_once("::")
            .unwrap_or((module.canonical_path(), &chapter));
        let target = modules
            .iter()
            .find(|m| crate::aside::story::chapter_module(m.canonical_path(), path));
        let function = target.and_then(|m| {
            m.functions().iter().find(|f| {
                f.parent.is_none()
                    && f.lexical_class.is_none()
                    && matches!(m.hir().node(f.node).form,
                        Form::Function { name: Some(token), .. }
                        if token.name.is_some_and(|n| m.hir().name(n) == name))
            })
        });
        let message = match function {
            None => format!(
                "unknown chapter {chapter:?} in {path:?}, check the module import and function name"
            ),
            Some(f)
                if f.kind == FunctionKind::Plain
                    && !f.declared_context.no_wait
                    && !f.parameters.iter().any(|p| p.rest)
                    && arity.map_or_else(
                        || (1..=2).contains(&f.parameters.len()),
                        |n| f.parameters.len() == n,
                    ) =>
            {
                continue;
            }
            Some(_) => {
                let args = match arity {
                    Some(1) => "(state)",
                    Some(2) => "(state, context)",
                    _ => "(state) or (state, context)",
                };
                format!("chapter {chapter:?} requires a top-level function taking {args}")
            }
        };
        errors.push((
            module,
            super::invalid_call(module.source_path(), span, message).diagnostic,
        ));
    }
    errors.into_iter()
}

fn context_arity(module: EditorModule<'_>, args: NodeId) -> Option<usize> {
    let hir = module.hir();
    for (i, arg) in hir.children(args).enumerate() {
        let Form::Argument { name, value } = hir.node(arg).form else {
            return None;
        };
        if hir.node(value).kind == HirKind::Spread {
            return None;
        }
        if name.map_or(i == 2, |n| n.name.is_some_and(|n| hir.name(n) == "context")) {
            let ty = module.facts().get(value.0 as usize)?.ty;
            return match module.types().get(ty.0 as usize)? {
                Type::Null => Some(1),
                Type::Function(_) | Type::Callable(..) => Some(2),
                _ => None,
            };
        }
    }
    Some(1)
}

fn check_play_arguments(
    hir: &Hir,
    arguments: NodeId,
    parameters: &[aside_host::NativeParameter],
) -> Option<Diagnostic> {
    let mut positional = parameters.iter();
    let mut group = None;
    let mut skip = None;
    for argument in hir.children(arguments) {
        let Form::Argument { name, value } = hir.node(argument).form else {
            return None;
        };
        let name = if let Some(name) = name {
            hir.name(name.name?)
        } else {
            positional.next()?.name.as_str()
        };
        match name {
            "group" => group = Some(value),
            "skip" => skip = Some(value),
            _ => (),
        }
    }
    let skip = skip?;
    if static_text(hir, skip)?.as_str() != "omit" {
        return None;
    }
    if let Some(group) = group
        && static_text(hir, group)?.as_str() == "voice"
    {
        return None;
    }
    Some(Diagnostic {
        code: DiagnosticCode::InvalidCall,
        severity: Severity::Error,
        range: hir.node(group.unwrap_or(skip)).span,
        message: "audio.play with skip: \"omit\" requires group: \"voice\"".into(),
        related: Vec::new(),
        fix: None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn literal_chapters_resolve_with_the_selected_context() {
        for (entry, valid) in [
            (r#""main::visit""#, true),
            (r#""missing::visit""#, false),
            (r#""main::short""#, false),
            ("name", true),
        ] {
            let source = format!(
                r#"
                fn setup(s) {{ null }}
                fn visit(s, ctx) {{}}
                fn short(s) {{}}
                fn main(name) {{
                    story.configure(context: setup);
                    story.play({entry}, {{}});
                }}"#
            );
            let compiled = super::super::compile_module(&source, "game::main", "src/main.aside", 1);
            if valid {
                assert!(compiled.is_ok(), "{:?}", compiled.err());
            } else {
                let Some(super::super::SourceError::NativeArgument(d)) = compiled.err() else {
                    panic!("expected a diagnostic on {entry}");
                };
                assert!(d.diagnostic.message.contains("chapter"));
                assert_eq!(
                    u32::from(d.diagnostic.range.start()) as usize,
                    source.rfind(entry).unwrap()
                );
            }
        }
    }

    #[test]
    fn literal_audio_omission_points_to_wrong_group() {
        for (arguments, invalid) in [
            (r#"skip: "omit""#, r#""omit""#),
            (r#"group: "music", skip: "omit""#, r#""music""#),
            (r#"group: "voice", skip: "omit""#, ""),
            (r#"group: group(), skip: "omit""#, ""),
        ] {
            let source = format!(
                r#"fn group() {{ "voice" }} fn main() {{ audio.play("a.ogg", {arguments}); }}"#
            );
            let result = super::super::compile_module(&source, "game::main", "src/main.aside", 1);
            if invalid.is_empty() {
                assert!(result.is_ok(), "{:?}", result.err());
            } else {
                let Some(super::super::SourceError::NativeArgument(error)) = result.err() else {
                    panic!("expected native argument diagnostic");
                };
                let (start, end) = (error.diagnostic.range.start(), error.diagnostic.range.end());
                assert_eq!(
                    &source[u32::from(start) as usize..u32::from(end) as usize],
                    invalid
                );
            }
        }
    }
}
