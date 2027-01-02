//! Target-specific diagnostics for native arguments and media cue usage.
use aside_compiler::{
    Diagnostic, DiagnosticCode, Fix, Severity, SyntaxKind, TextRange, TextSize,
    editor::EditorModule,
    hir::{Form, FunctionKind, Hir, HirKind, NodeId, Type},
    lowering::BranchSelection,
    strings::static_text,
};

/// Defer chapter resolution until the active configuration signatures are known.
pub(super) fn check_selected<'a>(
    modules: &[EditorModule<'a>],
    selected: &[BranchSelection],
) -> impl Iterator<Item = (EditorModule<'a>, Diagnostic)> {
    let audio = super::contract("reel::audio::play").expect("audio.play is registered");
    let mut errors = Vec::new();
    let mut plays = Vec::new();
    let mut arities = Vec::new();
    for (&module, branch) in modules.iter().zip(selected) {
        super::properties::check_module(module, branch, &mut errors);
        let hir = module.hir();
        for (index, node) in hir.nodes.iter().enumerate() {
            let id = NodeId(index as u32);
            if !branch.contains(id) {
                continue;
            }
            if let Form::Statement {
                expression,
                terminated: true,
            } = node.form
                && let Some(d) = discarded_cue(module, expression)
            {
                errors.push((module, d));
            }
            if node.kind == HirKind::Prefix
                && let Form::Unary { operator, value } = node.form
                && operator.kind == SyntaxKind::Await
                && let Some(d) = awaited_blocking_call(module, modules, id, operator.span, value)
            {
                errors.push((module, d));
            }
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

// Use the resolved return type so a project's own cue helpers get the same
// diagnostic. Commands that start playback or return an activity are valid,
// except pure-wait / query awaitables whose only purpose is to be awaited.
fn discarded_cue(module: EditorModule<'_>, expression: NodeId) -> Option<Diagnostic> {
    let hir = module.hir();
    let mut call = expression;
    while let (HirKind::Group, Form::Single { child }) = (hir.node(call).kind, hir.node(call).form)
    {
        call = child;
    }
    if hir.node(call).kind != HirKind::Call {
        return None;
    }
    let message = discarded_pure_awaitable_message(module, call).or_else(|| {
        let types = module.types();
        let ty = module.facts()[call.0 as usize].ty;
        let members = match &types[ty.0 as usize] {
            Type::Named(_) => std::slice::from_ref(&ty),
            Type::Union(members) => members.as_slice(),
            _ => return None,
        };
        let mut cue = false;
        for &id in members {
            let Type::Named(name) = types[id.0 as usize] else {
                return None;
            };
            match hir.name(name) {
                "reel::types::MediaCue" => cue = true,
                "reel::types::Completion" => (),
                _ => return None,
            }
        }
        cue.then_some(
            "creating a media cue does not wait for playback. Use `await` to wait here or keep the cue for later",
        )
    })?;
    let range = hir.node(expression).span;
    let mut parent = hir.node(expression).parent;
    let mut fix = None;
    while let Some(id) = parent {
        let node = hir.node(id);
        match node.kind {
            HirKind::Children | HirKind::Finally | HirKind::Parameter => break,
            HirKind::Function | HirKind::Closure => {
                if let Some(f) = module.facts()[id.0 as usize].function
                    && !module.functions()[f.0 as usize].declared_context.no_wait
                {
                    fix = Some(Fix {
                        range: TextRange::empty(range.start()),
                        replacement: "await ".into(),
                    });
                }
                break;
            }
            _ => parent = node.parent,
        }
    }
    Some(Diagnostic {
        code: DiagnosticCode::UnusedResult,
        severity: Severity::Error,
        range,
        message: message.into(),
        related: Vec::new(),
        fix,
    })
}

fn discarded_pure_awaitable_message(
    module: EditorModule<'_>,
    call: NodeId,
) -> Option<&'static str> {
    let Form::Call { callee, .. } = module.hir().node(call).form else {
        return None;
    };
    let reference = module.canonical_reference(callee)?;
    match (reference.module.as_str(), reference.export.as_deref()) {
        ("reel", Some("wait")) => Some(
            "`wait(...)` returns an awaitable activity and does not pause by itself. Use `await` to wait here or keep the activity",
        ),
        ("reel::stage", Some("presented")) => Some(
            "`stage.presented()` returns an awaitable presentation and does not wait by itself. Use `await` to wait here",
        ),
        ("reel::stage", Some("geometry")) => Some(
            "`stage.geometry(...)` returns an awaitable geometry request. Use `await` or keep the request",
        ),
        ("reel::stage", Some("capture")) => Some(
            "`stage.capture()` returns an awaitable capture. Use `await` or keep the capture",
        ),
        ("reel::assets", Some("read")) => Some(
            "`assets.read(...)` returns an awaitable read. Use `await` or keep the read",
        ),
        _ => None,
    }
}

/// Soundly diagnose `await` on blocking host calls (`stage.show`, `scope`, `reading`,
/// `story.record`, `story.play`) when the returned value is statically known to be
/// non-awaitable. Dynamic or possibly-awaitable results are never flagged.
fn awaited_blocking_call(
    module: EditorModule<'_>,
    modules: &[EditorModule<'_>],
    _await_node: NodeId,
    await_span: TextRange,
    operand: NodeId,
) -> Option<Diagnostic> {
    let hir = module.hir();
    let mut call = operand;
    while let (HirKind::Group, Form::Single { child }) = (hir.node(call).kind, hir.node(call).form)
    {
        call = child;
    }
    let Form::Call {
        callee,
        arguments: Some(args),
        ..
    } = hir.node(call).form
    else {
        return None;
    };
    let reference = module.canonical_reference(callee)?;
    let label = match (reference.module.as_str(), reference.export.as_deref()) {
        ("reel::stage", Some("show")) => {
            let build = find_call_arg(hir, args, 1, "build")?;
            if !closure_finishes_non_awaitable(module, build, false) {
                return None;
            }
            "stage.show"
        }
        ("reel::stage", Some("transition")) => {
            let change = find_call_arg(hir, args, 0, "change")?;
            if !closure_finishes_non_awaitable(module, change, true) {
                return None;
            }
            "stage.transition"
        }
        ("reel", Some(name @ ("scope" | "reading"))) => {
            let body = find_call_arg(hir, args, 0, "body")?;
            if !closure_finishes_non_awaitable(module, body, true) {
                return None;
            }
            name
        }
        ("reel::story", Some("record")) => {
            let run = find_call_arg(hir, args, 1, "run")?;
            if !closure_return_non_awaitable(module, run) {
                return None;
            }
            "story.record"
        }
        ("reel::story", Some("play")) => {
            let chapter_arg = find_call_arg(hir, args, 0, "chapter_id")?;
            let chapter = static_text(hir, chapter_arg)?;
            let (path, name) = chapter
                .rsplit_once("::")
                .unwrap_or((module.canonical_path(), &chapter));
            let target = modules
                .iter()
                .find(|m| crate::aside::story::chapter_module(m.canonical_path(), path))?;
            let func = target.functions().iter().find(|f| {
                f.parent.is_none()
                    && f.lexical_class.is_none()
                    && matches!(target.hir().node(f.node).form,
                        Form::Function { name: Some(token), .. }
                        if token.name.is_some_and(|n| target.hir().name(n) == name))
            })?;
            if !function_body_non_awaitable(*target, func.node) {
                return None;
            }
            "story.play"
        }
        _ => return None,
    };

    let between = TextRange::new(await_span.end(), hir.node(operand).span.start());
    let spaces = hir
        .text(between)
        .bytes()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    Some(Diagnostic {
        code: DiagnosticCode::TypeMismatch,
        severity: Severity::Error,
        range: await_span,
        message: format!(
            "`{label}` already waits directly and returns a non-awaitable value; remove `await`"
        ),
        related: Vec::new(),
        fix: Some(Fix {
            range: TextRange::new(
                await_span.start(),
                await_span.end() + TextSize::from(spaces as u32),
            ),
            replacement: String::new(),
        }),
    })
}

fn find_call_arg(hir: &Hir, args: NodeId, pos: usize, name: &str) -> Option<NodeId> {
    let mut index = 0usize;
    let mut positional = true;
    for arg in hir.children(args) {
        let Form::Argument {
            name: arg_name,
            value,
        } = hir.node(arg).form
        else {
            positional = false;
            continue;
        };
        if hir.node(value).kind == HirKind::Spread {
            positional = false;
            continue;
        }
        if let Some(tok) = arg_name {
            if tok.name.is_some_and(|n| hir.name(n) == name) {
                return Some(value);
            }
        } else if positional {
            if index == pos {
                return Some(value);
            }
            index += 1;
        }
    }
    None
}

fn closure_finishes_non_awaitable(
    module: EditorModule<'_>,
    closure: NodeId,
    check_return: bool,
) -> bool {
    let hir = module.hir();
    let mut node = closure;
    while let (HirKind::Group, Form::Single { child }) = (hir.node(node).kind, hir.node(node).form)
    {
        node = child;
    }
    if hir.node(node).kind != HirKind::Closure {
        return false;
    }
    if check_return && !closure_return_non_awaitable(module, node) {
        return false;
    }
    let scope_param = match hir.node(node).form {
        Form::Function {
            parameters: Some(params),
            ..
        } => hir.children(params).next().and_then(|param| {
            let Form::Parameter { name, .. } = hir.node(param).form else {
                return None;
            };
            name.name
        }),
        _ => None,
    };
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        let cur_node = hir.node(current);
        if let Form::Call {
            callee,
            arguments,
            ..
        } = cur_node.form
        {
            let is_scope_finish = module.canonical_reference(callee).is_some_and(|r| {
                r.module == "reel::scope" && r.export.as_deref() == Some("finish")
            }) || matches!(
                hir.node(callee).form,
                Form::Member { object, key, .. }
                    if key.name.is_some_and(|n| hir.name(n) == "finish")
                        && scope_param.is_some_and(|sp| matches!(
                            hir.node(object).form,
                            Form::Name { name } if name.name == Some(sp)
                        ))
            );
            if is_scope_finish {
                let value_pos = usize::from(!matches!(hir.node(callee).form, Form::Member { .. }));
                if let Some(args) = arguments
                    && let Some(val) = find_call_arg(hir, args, value_pos, "value")
                    && !expr_is_statically_non_awaitable(module, val)
                {
                    return false;
                }
            }
        }
        for child in hir.children(current) {
            stack.push(child);
        }
    }
    true
}

fn closure_return_non_awaitable(module: EditorModule<'_>, closure: NodeId) -> bool {
    let hir = module.hir();
    let mut node = closure;
    while let (HirKind::Group, Form::Single { child }) = (hir.node(node).kind, hir.node(node).form)
    {
        node = child;
    }
    if hir.node(node).kind != HirKind::Closure {
        return false;
    }
    function_body_non_awaitable(module, node)
}

fn function_body_non_awaitable(module: EditorModule<'_>, func_node: NodeId) -> bool {
    let hir = module.hir();
    if let Some(f) = module.facts().get(func_node.0 as usize).and_then(|f| f.function) {
        let ret_ty = module.functions()[f.0 as usize].return_type;
        if type_is_statically_non_awaitable(module, ret_ty) {
            return true;
        }
    }
    let body = match hir.node(func_node).form {
        Form::Function { body, .. } => body,
        _ => return false,
    };
    let mut stack = vec![body];
    while let Some(current) = stack.pop() {
        let cur = hir.node(current);
        // Do not descend into nested functions or closures when scanning return statements.
        if current != body && matches!(cur.kind, HirKind::Function | HirKind::Closure) {
            continue;
        }
        if cur.kind == HirKind::Return {
            if let Form::Single { child } = cur.form
                && !expr_is_statically_non_awaitable(module, child)
            {
                return false;
            }
            continue;
        }
        for child in hir.children(current) {
            stack.push(child);
        }
    }
    match hir.node(body).form {
        Form::Block { tail: Some(tail) } => expr_is_statically_non_awaitable(module, tail),
        Form::Block { tail: None } => true,
        _ => expr_is_statically_non_awaitable(module, body),
    }
}

fn expr_is_statically_non_awaitable(module: EditorModule<'_>, expr: NodeId) -> bool {
    let hir = module.hir();
    let mut current = expr;
    while let (HirKind::Group, Form::Single { child }) =
        (hir.node(current).kind, hir.node(current).form)
    {
        current = child;
    }
    let node = hir.node(current);
    if matches!(
        node.kind,
        HirKind::Literal | HirKind::String | HirKind::Array | HirKind::Tuple | HirKind::Object
    ) {
        return true;
    }
    let Some(fact) = module.facts().get(current.0 as usize) else {
        return false;
    };
    type_is_statically_non_awaitable(module, fact.ty)
}

fn type_is_statically_non_awaitable(
    module: EditorModule<'_>,
    ty: aside_compiler::hir::TypeId,
) -> bool {
    let Some(resolved) = module.types().get(ty.0 as usize) else {
        return false;
    };
    match resolved {
        Type::Null
        | Type::Bool
        | Type::Int
        | Type::Float
        | Type::String
        | Type::StringLiteral(_)
        | Type::Array
        | Type::TypedArray(_)
        | Type::Dict
        | Type::Record(_)
        | Type::Tuple(_)
        | Type::Enum(..)
        | Type::Class(_) => true,
        Type::Union(members) => {
            !members.is_empty()
                && members
                    .iter()
                    .all(|&m| type_is_statically_non_awaitable(module, m))
        }
        Type::Named(name) => {
            let s = module.hir().name(*name);
            (s.starts_with("reel::types::") && s.ends_with("Node"))
                || matches!(
                    s,
                    "reel::types::Speech"
                        | "reel::types::Character"
                        | "reel::types::CharacterLine"
                        | "reel::types::Scope"
                        | "reel::types::Appearance"
                        | "reel::types::Override"
                        | "reel::types::RichText"
                        | "reel::types::LinearGradient"
                        | "reel::types::Mask"
                        | "reel::types::Effect"
                        | "reel::types::Geometry"
                        | "reel::types::Reading"
                        | "reel::types::Action"
                )
        }
        _ => false,
    }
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
    fn media_cues_wait_only_when_awaited() {
        let src = r#"
            fn cue(track: Playback) -> MediaCue | Completion { track.at(1.0) }
            fn main() {
                let track = audio.play("sound.wav");
                let saved = track.started();
                await saved;
                track.volume(0.5);
                EXPR;
            }
        "#;
        for expr in ["track.at(1.0)", "track.started()", "cue(track)"] {
            let mut code = src.replace("EXPR", expr);
            let compile =
                |s: &str| super::super::compile_module(s, "game::main", "src/main.aside", 1);
            let Some(super::super::SourceError::NativeArgument(e)) = compile(&code).err() else {
                panic!("expected a discarded cue diagnostic for {expr}");
            };
            assert_eq!(&code[aside_compiler::byte_range(e.diagnostic.range)], expr);
            let fix = e.diagnostic.fix.unwrap();
            code.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
            compile(&code).unwrap_or_else(|e| panic!("{e:?}"));
        }
    }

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

    #[test]
    fn discarded_pure_awaitables_require_await_with_autofix() {
        let cases = [
            "wait(1.0)",
            "stage.presented()",
            "stage.geometry(n)",
            "stage.capture()",
            r#"assets.read("data/info.txt")"#,
        ];
        for expr in cases {
            let mut code = format!(
                r#"
                fn lazy_page(flag: bool) {{
                    let n = column();
                    if flag {{
                        {expr};
                    }}
                }}
                "#
            );
            let compile =
                |s: &str| super::super::compile_module(s, "game::main", "src/main.aside", 1);
            let Some(super::super::SourceError::NativeArgument(e)) = compile(&code).err() else {
                panic!("expected discarded awaitable diagnostic for {expr}");
            };
            let fix = e.diagnostic.fix.expect("expected `await ` autofix");
            code.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
            compile(&code).unwrap_or_else(|err| panic!("fixed code failed for {expr}: {err:?}"));
        }

        // Binding or returning the handle without awaiting is allowed.
        let bound = r#"
            fn lazy_page() {
                let w = wait(1.0);
                let p = stage.presented();
                return (w, p);
            }
        "#;
        super::super::compile_module(bound, "game::main", "src/main.aside", 1).unwrap();
    }

    #[test]
    fn awaited_blocking_calls_flagged_only_when_statically_non_awaitable() {
        let bad_cases = [
            r#"
            fn lazy_page() {
                let n = column();
                await stage.show(n, build: |s| { s.finish(null); return n; });
            }
            "#,
            r#"
            fn lazy_page() {
                await scope(body: |s| { s.finish(123); });
            }
            "#,
            r#"
            fn lazy_page() {
                await stage.transition(change: || { return 123; });
            }
            "#,
            r#"
            fn chapter(s) { return "done"; }
            fn lazy_page() {
                await story.play("main::chapter", {});
            }
            "#,
        ];
        for src in bad_cases {
            let compile =
                |s: &str| super::super::compile_module(s, "game::main", "src/main.aside", 1);
            let Some(super::super::SourceError::NativeArgument(e)) = compile(src).err() else {
                panic!("expected awaited blocking call diagnostic for:\n{src}");
            };
            let fix = e
                .diagnostic
                .fix
                .expect("expected autofix removing `await `");
            let mut fixed = src.to_owned();
            fixed.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
            compile(&fixed).unwrap_or_else(|err| panic!("fixed code failed: {err:?}\n{fixed}"));
        }

        // When the blocking call finishes with an awaitable handle or dynamic value, `await` is valid.
        let ok_cases = [
            r#"
            fn lazy_page() {
                let n = column();
                await stage.show(n, build: |s| { s.finish(wait(1.0)); return n; });
            }
            "#,
            r#"
            fn lazy_page(dyn_val: any) {
                await scope(body: |s| { s.finish(dyn_val); });
            }
            "#,
        ];
        for src in ok_cases {
            super::super::compile_module(src, "game::main", "src/main.aside", 1)
                .unwrap_or_else(|err| panic!("unexpected error on valid await:\n{src}\n{err:?}"));
        }
    }
}
