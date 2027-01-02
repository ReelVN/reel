//! Static compile-time validation for literal Reel node properties and native call arguments.
//!
//! Only statically known literals (strings, numbers, tuples, arrays) are checked.
//! Dynamic variables, calls, bindings, and expressions are never rejected.
use crate::aside::registry;
use aside_compiler::{
    Diagnostic, DiagnosticCode, Fix, Severity, SyntaxKind, TextRange,
    editor::EditorModule,
    hir::{Form, Hir, HirKind, NodeId, Type},
    lowering::BranchSelection,
    strings::static_text,
};

/// Collect static property and argument diagnostics across all selected nodes in `module`.
pub(super) fn check_module<'a>(
    module: EditorModule<'a>,
    branch: &BranchSelection,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    for (index, node) in hir.nodes.iter().enumerate() {
        let id = NodeId(index as u32);
        if !branch.contains(id) {
            continue;
        }
        match node.form {
            Form::Call {
                callee,
                arguments: Some(args),
                ..
            } => {
                let Some(reference) = module.canonical_reference(callee) else {
                    continue;
                };
                let Some(export) = reference.export.as_deref() else {
                    continue;
                };
                check_call_arguments(module, &reference.module, export, args, errors);
            }
            Form::Binary {
                left,
                operator,
                right,
            } if node.kind == HirKind::Assignment && operator.kind == SyntaxKind::Eq => {
                check_property_assignment(module, left, right, errors);
            }
            _ => {}
        }
    }
}

fn check_call_arguments<'a>(
    module: EditorModule<'a>,
    mod_path: &str,
    export: &str,
    args: NodeId,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let full_symbol = format!("{mod_path}::{export}");
    let contract = super::contract(&full_symbol);
    let is_node_ctor = mod_path == "reel" && registry::is_node_constructor(&full_symbol);
    let is_appearance = mod_path == "reel" && export == "appearance";

    let mut positional_index = 0usize;
    let mut positional_valid = true;

    for arg in hir.children(args) {
        let Form::Argument { name, value } = hir.node(arg).form else {
            positional_valid = false;
            continue;
        };
        if hir.node(value).kind == HirKind::Spread {
            positional_valid = false;
            continue;
        }
        let param_name = if let Some(tok) = name {
            let Some(name_id) = tok.name else {
                continue;
            };
            hir.name(name_id)
        } else if positional_valid {
            let idx = positional_index;
            positional_index += 1;
            let Some(param) = contract.and_then(|c| c.parameters.get(idx)) else {
                continue;
            };
            param.name.as_str()
        } else {
            continue;
        };

        // 1. Validate literal enum/choice arguments via the shared host choices registry.
        let choices = super::super::literal_argument_choices(mod_path, export, param_name);
        if !choices.is_empty()
            && let Some(text) = static_text(hir, value)
            && !choices.contains(&text.as_str())
        {
            errors.push((
                module,
                choice_diagnostic(hir.node(value).span, param_name, &text, &choices),
            ));
            continue;
        }

        // 2. Validate node property literals on node constructors and appearance(...).
        if (is_node_ctor || is_appearance)
            && let Some(diag) = validate_node_property_literal(hir, param_name, value)
        {
            errors.push((module, diag));
            continue;
        }

        // 3. Validate image/video geometry tuple/array literals.
        if mod_path == "reel"
            && matches!(export, "image" | "video")
            && let Some(diag) = validate_image_property_literal(hir, param_name, value)
        {
            errors.push((module, diag));
        }
    }
}

fn check_property_assignment<'a>(
    module: EditorModule<'a>,
    target: NodeId,
    value: NodeId,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let Form::Member { object, key, .. } = hir.node(target).form else {
        return;
    };
    let ty = module.facts()[object.0 as usize].ty;
    let Type::Named(type_name) = module.types()[ty.0 as usize] else {
        return;
    };
    let type_str = hir.name(type_name);
    if !is_reel_node_type(type_str) {
        return;
    }
    let prop = hir.text(key.span);

    // Check choice-based node properties on assignment.
    let choices = node_property_choices(type_str, prop);
    if !choices.is_empty()
        && let Some(text) = static_text(hir, value)
        && !choices.contains(&text.as_str())
    {
        errors.push((
            module,
            choice_diagnostic(hir.node(value).span, prop, &text, &choices),
        ));
        return;
    }

    if let Some(diag) = validate_node_property_literal(hir, prop, value) {
        errors.push((module, diag));
        return;
    }

    if matches!(
        type_str,
        "reel::types::ImageNode" | "reel::types::VideoNode"
    ) && let Some(diag) = validate_image_property_literal(hir, prop, value)
    {
        errors.push((module, diag));
    }
}

fn is_reel_node_type(name: &str) -> bool {
    name.starts_with("reel::types::") && name.ends_with("Node")
}

fn node_property_choices(type_str: &str, prop: &str) -> Vec<&'static str> {
    let ctor = match type_str {
        "reel::types::ImageNode" => "image",
        "reel::types::VideoNode" => "video",
        "reel::types::TextInputNode" => "text_input",
        "reel::types::TextAreaNode" => "text_area",
        "reel::types::ScrollNode" => "scroll",
        "reel::types::PopupNode" => "popup",
        "reel::types::TooltipNode" => "tooltip",
        _ => "column",
    };
    super::super::literal_argument_choices("reel", ctor, prop)
}

fn choice_diagnostic(
    span: TextRange,
    param_name: &str,
    actual: &str,
    choices: &[&'static str],
) -> Diagnostic {
    let fix = suggest_choice_fix(actual, choices).map(|suggested| Fix {
        range: span,
        replacement: format!("{suggested:?}"),
    });
    let listed = choices
        .iter()
        .map(|c| format!("{c:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    Diagnostic {
        code: DiagnosticCode::InvalidCall,
        severity: Severity::Error,
        range: span,
        message: format!("invalid {param_name} {actual:?}; expected one of: {listed}"),
        related: Vec::new(),
        fix,
    }
}

/// Match kebab-case / snake_case / case-insensitive typos to a unique valid choice.
fn suggest_choice_fix(actual: &str, choices: &[&'static str]) -> Option<&'static str> {
    let normalize = |s: &str| {
        s.chars()
            .filter(|c| *c != '-' && *c != '_' && *c != ' ')
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    let needle = normalize(actual);
    if needle.is_empty() {
        return None;
    }
    let mut matched = None;
    for &choice in choices {
        if normalize(choice) == needle {
            if matched.is_some() {
                return None;
            }
            matched = Some(choice);
        }
    }
    matched
}

fn validate_node_property_literal(hir: &Hir, prop: &str, value: NodeId) -> Option<Diagnostic> {
    let span = hir.node(value).span;
    // Color string literals.
    if matches!(
        prop,
        "color" | "background" | "border_color" | "text_outline_color" | "text_shadow_color"
    ) {
        if let Some(text) = static_text(hir, value) {
            return validate_color_literal(span, prop, &text);
        }
        return None;
    }

    // Bounded numeric literals.
    let num = static_number(hir, value)?;
    if !num.is_finite() {
        return Some(invalid_prop(
            span,
            format!("{prop} must be a finite number"),
            None,
        ));
    }
    match prop {
        "opacity" | "invert" | "align_x" | "align_y" | "feedback_alpha" | "mask_progress" => {
            if !(0.0..=1.0).contains(&num) {
                return Some(invalid_prop(
                    span,
                    format!("{prop} must be between 0 and 1, got {num}"),
                    None,
                ));
            }
        }
        "effect_resolution_scale" => {
            if !(num > 0.0 && num <= 1.0) {
                return Some(invalid_prop(
                    span,
                    format!("{prop} must be in (0, 1], got {num}"),
                    None,
                ));
            }
        }
        "font_weight" => {
            if !(1.0..=1000.0).contains(&num) {
                return Some(invalid_prop(
                    span,
                    format!("font_weight must be between 1 and 1000, got {num}"),
                    None,
                ));
            }
        }
        "flex" | "width" | "height" | "max_width" | "max_height" | "gap" | "padding"
        | "font_size" | "border_width" | "corner_radius" | "reveal_fade_step" | "line_height"
        | "min_font_size" | "text_outline" | "mask_softness" | "reveal" | "reveal_fade_from"
            if num < 0.0 =>
        {
            return Some(invalid_prop(
                span,
                format!("{prop} must be nonnegative, got {num}"),
                None,
            ));
        }
        _ => {}
    }
    None
}

fn validate_color_literal(span: TextRange, prop: &str, text: &str) -> Option<Diagnostic> {
    let bytes = text.as_bytes();
    let valid = bytes.first() == Some(&b'#')
        && matches!(bytes.len(), 7 | 9)
        && bytes[1..].iter().all(u8::is_ascii_hexdigit);
    if valid {
        return None;
    }
    // Offer an automatic expansion fix for #rgb -> #rrggbb and #rgba -> #rrggbbaa.
    let fix = if bytes.first() == Some(&b'#')
        && matches!(bytes.len(), 4 | 5)
        && bytes[1..].iter().all(u8::is_ascii_hexdigit)
    {
        let mut expanded = String::with_capacity(1 + (bytes.len() - 1) * 2);
        expanded.push('#');
        for &b in &bytes[1..] {
            let ch = (b as char).to_ascii_lowercase();
            expanded.push(ch);
            expanded.push(ch);
        }
        Some(Fix {
            range: span,
            replacement: format!("{expanded:?}"),
        })
    } else {
        None
    };
    Some(invalid_prop(
        span,
        format!("invalid {prop} color {text:?}; expected #rrggbb or #rrggbbaa"),
        fix,
    ))
}

fn validate_image_property_literal(hir: &Hir, prop: &str, value: NodeId) -> Option<Diagnostic> {
    let node = hir.node(value);
    let span = node.span;
    match prop {
        "source_rect" => {
            if node.kind == HirKind::Array {
                return Some(invalid_prop(
                    span,
                    "source_rect requires a 4-tuple (x, y, width, height), not an array".into(),
                    None,
                ));
            }
            if node.kind == HirKind::Tuple {
                let items: Vec<NodeId> = hir.children(value).collect();
                if items
                    .iter()
                    .any(|&item| hir.node(item).kind == HirKind::Spread)
                {
                    return None;
                }
                if items.len() != 4 {
                    return Some(invalid_prop(
                        span,
                        format!(
                            "source_rect requires a 4-tuple (x, y, width, height), got {} elements",
                            items.len()
                        ),
                        None,
                    ));
                }
                if let Some(w) = static_number(hir, items[2])
                    && w <= 0.0
                {
                    return Some(invalid_prop(
                        hir.node(items[2]).span,
                        format!("source_rect width must be positive, got {w}"),
                        None,
                    ));
                }
                if let Some(h) = static_number(hir, items[3])
                    && h <= 0.0
                {
                    return Some(invalid_prop(
                        hir.node(items[3]).span,
                        format!("source_rect height must be positive, got {h}"),
                        None,
                    ));
                }
            }
        }
        "corners" => {
            if node.kind == HirKind::Array {
                return Some(invalid_prop(
                    span,
                    "corners requires a 4-tuple of (x, y) point tuples, not an array".into(),
                    None,
                ));
            }
            if node.kind == HirKind::Tuple {
                let items: Vec<NodeId> = hir.children(value).collect();
                if items
                    .iter()
                    .any(|&item| hir.node(item).kind == HirKind::Spread)
                {
                    return None;
                }
                if items.len() != 4 {
                    return Some(invalid_prop(
                        span,
                        format!(
                            "corners requires four (x, y) point tuples, got {} elements",
                            items.len()
                        ),
                        None,
                    ));
                }
                for item in items {
                    let kind = hir.node(item).kind;
                    if kind == HirKind::Array {
                        return Some(invalid_prop(
                            hir.node(item).span,
                            "each corner must be an (x, y) 2-tuple, not an array".into(),
                            None,
                        ));
                    }
                    if kind == HirKind::Tuple {
                        let coords: Vec<NodeId> = hir.children(item).collect();
                        if !coords.iter().any(|&c| hir.node(c).kind == HirKind::Spread)
                            && coords.len() != 2
                        {
                            return Some(invalid_prop(
                                hir.node(item).span,
                                format!(
                                    "each corner must be an (x, y) 2-tuple, got {} elements",
                                    coords.len()
                                ),
                                None,
                            ));
                        }
                    }
                }
            }
        }
        "slice" => {
            if let Some(num) = static_number(hir, value) {
                if num < 0.0 {
                    return Some(invalid_prop(
                        span,
                        format!("slice border must be nonnegative, got {num}"),
                        None,
                    ));
                }
            } else if matches!(node.kind, HirKind::Array | HirKind::Tuple) {
                let items: Vec<NodeId> = hir.children(value).collect();
                if items
                    .iter()
                    .any(|&item| hir.node(item).kind == HirKind::Spread)
                {
                    return None;
                }
                if items.len() != 4 {
                    return Some(invalid_prop(
                        span,
                        format!(
                            "slice requires a nonnegative number or 4 insets [left, top, right, bottom], got {} elements",
                            items.len()
                        ),
                        None,
                    ));
                }
                for item in items {
                    if let Some(n) = static_number(hir, item)
                        && n < 0.0
                    {
                        return Some(invalid_prop(
                            hir.node(item).span,
                            format!("slice inset must be nonnegative, got {n}"),
                            None,
                        ));
                    }
                }
            }
        }
        _ => {}
    }
    None
}

fn static_number(hir: &Hir, id: NodeId) -> Option<f64> {
    let node = hir.node(id);
    match node.form {
        Form::Single { child } if node.kind == HirKind::Group => static_number(hir, child),
        Form::Unary { operator, value } => {
            let value = static_number(hir, value)?;
            match operator.kind {
                SyntaxKind::Minus => Some(-value),
                SyntaxKind::Plus => Some(value),
                _ => None,
            }
        }
        Form::Literal { token } => match token.kind {
            SyntaxKind::Number => {
                let raw = hir.text(token.span).replace('_', "");
                raw.parse::<f64>().ok()
            }
            _ => None,
        },
        _ => None,
    }
}

fn invalid_prop(range: TextRange, message: String, fix: Option<Fix>) -> Diagnostic {
    Diagnostic {
        code: DiagnosticCode::InvalidCall,
        severity: Severity::Error,
        range,
        message,
        related: Vec::new(),
        fix,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{SourceError, compile_module, resource_literals};
    use aside_compiler::editor::EditorModule;

    fn expect_prop_error(source: &str) -> aside_compiler::Diagnostic {
        match compile_module(source, "game::main", "src/main.aside", 1) {
            Err(SourceError::NativeArgument(diag)) => diag.diagnostic,
            Ok(_) => panic!("expected static property error for:\n{source}"),
            Err(other) => panic!("expected NativeArgument error, got {other:?} for:\n{source}"),
        }
    }

    #[test]
    fn validates_colors_and_offers_short_hex_expansion_fix() {
        let diag = expect_prop_error(r#"fn ui() { let n = text("hi", color: "red"); return n; }"#);
        assert!(diag.message.contains("color"), "{diag:?}");
        assert!(diag.fix.is_none());

        let source = r##"fn ui() { let n = text("hi", color: "#fff"); return n; }"##;
        let diag = expect_prop_error(source);
        let fix = diag.fix.expect("expected #fff -> #ffffff fix");
        assert_eq!(fix.replacement, r##""#ffffff""##);
        let mut fixed = source.to_owned();
        fixed.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
        compile_module(&fixed, "game::main", "src/main.aside", 1).unwrap();
    }

    #[test]
    fn validates_choices_and_offers_kebab_snake_case_fix() {
        let source = r#"fn ui() { let n = image("a.png", alpha_layout: "top-bottom"); return n; }"#;
        let diag = expect_prop_error(source);
        assert!(diag.message.contains("alpha_layout"), "{diag:?}");
        let fix = diag.fix.expect("expected top-bottom -> top_bottom fix");
        assert_eq!(fix.replacement, r#""top_bottom""#);
        let mut fixed = source.to_owned();
        fixed.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
        compile_module(&fixed, "game::main", "src/main.aside", 1).unwrap();

        let source2 = r#"fn ui() { let n = text("hi", writing_mode: "horizontal_tb"); return n; }"#;
        let diag2 = expect_prop_error(source2);
        let fix2 = diag2
            .fix
            .expect("expected horizontal_tb -> horizontal-tb fix");
        assert_eq!(fix2.replacement, r#""horizontal-tb""#);
    }

    #[test]
    fn validates_numeric_bounds_and_image_shapes() {
        for bad in [
            r#"fn ui() { let n = column(opacity: 1.5); return n; }"#,
            r#"fn ui() { let n = column(opacity: -0.1); return n; }"#,
            r#"fn ui() { let n = text("hi", font_weight: 0); return n; }"#,
            r#"fn ui() { let n = column(effect_resolution_scale: 0); return n; }"#,
            r#"fn ui() { let n = column(width: -10); return n; }"#,
            r#"fn ui() { let n = image("a.png", source_rect: (0, 0, -5, 10)); return n; }"#,
            r#"fn ui() { let n = image("a.png", slice: [1, 2]); return n; }"#,
            r#"fn ui() { let n = image("a.png", slice: -4); return n; }"#,
        ] {
            let _ = expect_prop_error(bad);
        }
    }

    #[test]
    fn validates_literal_property_assignments_and_allows_dynamic_values() {
        let diag = expect_prop_error(r#"fn ui() { let n = column(); n.opacity = 2.0; return n; }"#);
        assert!(diag.message.contains("opacity"), "{diag:?}");

        // Dynamic variables and expressions must never be rejected statically.
        let dynamic = r#"
            fn ui(op: float, col: string, f: string, rect: any) {
                let n = image("a.png", opacity: op, fit: f, source_rect: rect);
                n.color = col;
                return n;
            }
        "#;
        compile_module(dynamic, "game::main", "src/main.aside", 1).unwrap();
    }

    #[test]
    fn resource_literals_extracts_layered_image_mask_and_resources_prefix() {
        let source = r#"
            fn gallery() {
                let pages = ["resources/cg/page1.png", "resources/cg/page2.png"];
                let bg = column(mask: "masks/wipe.png");
                let sprite = layered_image([{ source: "chars/hero.png" }]);
                return (pages, bg, sprite);
            }
        "#;
        let compiled = compile_module(source, "game::main", "src/main.aside", 1).unwrap();
        let found: Vec<String> = resource_literals(EditorModule::from(&compiled.module), None)
            .map(|r| r.path)
            .collect();
        assert!(
            found.contains(&"resources/cg/page1.png".to_owned()),
            "{found:?}"
        );
        assert!(
            found.contains(&"resources/cg/page2.png".to_owned()),
            "{found:?}"
        );
        assert!(found.contains(&"masks/wipe.png".to_owned()), "{found:?}");
        assert!(found.contains(&"chars/hero.png".to_owned()), "{found:?}");
    }
}
