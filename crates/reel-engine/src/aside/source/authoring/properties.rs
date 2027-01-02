//! Static compile-time validation for literal Reel node properties and native call arguments.
//!
//! Only statically known literals (strings, numbers, tuples, arrays) are checked.
//! Dynamic variables, calls, bindings, and expressions are never rejected.
use crate::aside::{
    activity::easing,
    registry,
    stage::{self, NodeProperty, interaction_appearance},
};
use aside_compiler::{
    Diagnostic, DiagnosticCode, Fix, Severity, SyntaxKind, TextRange,
    editor::EditorModule,
    hir::{FieldKey, Form, Hir, HirElement, HirKind, NodeId, Type},
    lowering::BranchSelection,
    strings::static_text,
};
use aside_host::PropertySchema;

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
                    if is_untyped_scope_override(module, callee, args) {
                        check_call_arguments(module, callee, "reel::scope", "override", args, errors);
                    }
                    continue;
                };
                let Some(export) = reference.export.as_deref() else {
                    continue;
                };
                check_call_arguments(module, callee, &reference.module, export, args, errors);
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

fn is_untyped_scope_override(module: EditorModule<'_>, callee: NodeId, args: NodeId) -> bool {
    let hir = module.hir();
    let Form::Member { key, .. } = hir.node(callee).form else {
        return false;
    };
    if key.name.is_none_or(|n| hir.name(n) != "override") {
        return false;
    }
    let Some(first_arg) = hir.children(args).next() else {
        return false;
    };
    let Form::Argument { value, .. } = hir.node(first_arg).form else {
        return false;
    };
    node_type_of(module, value).is_some()
}

fn check_call_arguments<'a>(
    module: EditorModule<'a>,
    callee: NodeId,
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
    let is_tween = mod_path == "reel" && export == "tween";
    let is_motion = mod_path == "reel" && export == "motion";
    let is_keyframes = mod_path == "reel" && export == "keyframes";
    let is_scope_override = mod_path == "reel::scope" && export == "override";
    let is_image_or_video = mod_path == "reel" && matches!(export, "image" | "video");

    // Bound method calls (e.g. `s.override(node, {...})`) omit the receiver from `args`.
    let method_offset = usize::from(
        is_scope_override
            && matches!(hir.node(callee).form, Form::Member { .. })
            && contract
                .and_then(|c| c.parameters.first())
                .is_some_and(|p| p.name == "scope"),
    );

    let mut positional_index = method_offset;
    let mut positional_valid = true;
    let mut has_spread = false;
    let mut named_args: Vec<(&str, NodeId)> = Vec::new();

    for arg in hir.children(args) {
        let Form::Argument { name, value } = hir.node(arg).form else {
            positional_valid = false;
            continue;
        };
        if hir.node(value).kind == HirKind::Spread {
            positional_valid = false;
            has_spread = true;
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
        named_args.push((param_name, value));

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

        // 2. Validate node property literals on node constructors and tween(...).
        if (is_node_ctor || is_tween)
            && let Some(diag) = validate_node_property_literal(hir, param_name, value)
        {
            errors.push((module, diag));
            continue;
        }

        // 3. Validate image/video geometry tuple/array and numeric literals.
        if (is_image_or_video || is_tween)
            && let Some(diag) = validate_image_property_literal(hir, param_name, value)
        {
            errors.push((module, diag));
            continue;
        }

        // 4. Validate particles size_scale and other host numeric/choice bounds.
        if let Some(diag) = validate_host_call_param(hir, mod_path, export, param_name, value) {
            errors.push((module, diag));
        }
    }

    // 5. Cross-argument and dict-based NodeProperty validation.
    if is_appearance {
        for &(_, value) in &named_args {
            check_appearance_dict(module, value, errors);
        }
    } else if is_scope_override {
        let target_type = named_args
            .iter()
            .find(|(k, _)| *k == "node")
            .and_then(|(_, v)| node_type_of(module, *v));
        if let Some(&(_, props)) = named_args.iter().find(|(k, _)| *k == "properties") {
            check_override_dict(module, target_type, props, errors);
        }
    } else if is_tween {
        if let Some(&(_, from_dict)) = named_args.iter().find(|(k, _)| *k == "from") {
            check_tween_from_dict(module, from_dict, &named_args, has_spread, errors);
        }
    } else if is_motion {
        let target_type = named_args
            .iter()
            .find(|(k, _)| *k == "target")
            .and_then(|(_, v)| node_type_of(module, *v));
        if let Some(node_ty) = target_type {
            for &(key, value) in &named_args {
                if matches!(key, "to" | "from") {
                    check_animatable_dict(module, Some(node_ty), value, errors);
                }
            }
        }
    } else if is_keyframes {
        let target_type = named_args
            .iter()
            .find(|(k, _)| *k == "target")
            .and_then(|(_, v)| node_type_of(module, *v));
        if let Some(&(_, frames)) = named_args.iter().find(|(k, _)| *k == "frames") {
            check_keyframes_list(module, target_type, frames, errors);
        }
    } else if is_image_or_video {
        check_image_mutual_exclusions(module, &named_args, errors);
    } else if matches!((mod_path, export), ("reel::audio" | "reel::video", "play")) {
        check_media_start_end(module, &named_args, errors);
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

    // 4-side padding: number, (vertical, horizontal), or (top, right, bottom, left).
    if prop == "padding" {
        let node = hir.node(value);
        if node.kind == HirKind::Array {
            return Some(invalid_prop(
                span,
                "padding requires a number, (vertical, horizontal), or (top, right, bottom, left) tuple, not an array".into(),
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
            if !matches!(items.len(), 2 | 4) {
                return Some(invalid_prop(
                    span,
                    format!(
                        "padding requires a number, 2-tuple (vertical, horizontal), or 4-tuple (top, right, bottom, left), got {} elements",
                        items.len()
                    ),
                    None,
                ));
            }
            for item in items {
                if let Some(n) = static_number(hir, item)
                    && (!n.is_finite() || n < 0.0)
                {
                    return Some(invalid_prop(
                        hir.node(item).span,
                        format!("padding inset must be finite and nonnegative, got {n}"),
                        None,
                    ));
                }
            }
            return None;
        }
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
            } else if node.kind == HirKind::Array {
                return Some(invalid_prop(
                    span,
                    "slice requires null, a nonnegative number, or a 4-tuple (left, top, right, bottom), not an array".into(),
                    None,
                ));
            } else if node.kind == HirKind::Tuple {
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
                            "slice requires a nonnegative number or 4 insets (left, top, right, bottom), got {} elements",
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
        "tile_scale" => {
            if let Some(num) = static_number(hir, value)
                && (!num.is_finite() || num <= 0.0)
            {
                return Some(invalid_prop(
                    span,
                    format!("tile_scale must be positive, got {num}"),
                    None,
                ));
            }
        }
        "saturation" => {
            if let Some(num) = static_number(hir, value)
                && (!num.is_finite() || num < 0.0)
            {
                return Some(invalid_prop(
                    span,
                    format!("saturation must be nonnegative, got {num}"),
                    None,
                ));
            }
        }
        "brightness" | "color_offset" => {
            let nonnegative = prop == "brightness";
            if let Some(num) = static_number(hir, value) {
                if !num.is_finite() || (nonnegative && num < 0.0) {
                    return Some(invalid_prop(
                        span,
                        if nonnegative {
                            format!("{prop} must be nonnegative, got {num}")
                        } else {
                            format!("{prop} must be finite, got {num}")
                        },
                        None,
                    ));
                }
            } else if node.kind == HirKind::Array {
                return Some(invalid_prop(
                    span,
                    format!("{prop} requires a number or a 3-tuple (red, green, blue), not an array"),
                    None,
                ));
            } else if node.kind == HirKind::Tuple {
                let items: Vec<NodeId> = hir.children(value).collect();
                if !items
                    .iter()
                    .any(|&item| hir.node(item).kind == HirKind::Spread)
                {
                    if items.len() != 3 {
                        return Some(invalid_prop(
                            span,
                            format!(
                                "{prop} requires a number or (red, green, blue), got {} elements",
                                items.len()
                            ),
                            None,
                        ));
                    }
                    for item in items {
                        if let Some(n) = static_number(hir, item)
                            && (!n.is_finite() || (nonnegative && n < 0.0))
                        {
                            return Some(invalid_prop(
                                hir.node(item).span,
                                if nonnegative {
                                    format!("{prop} channel must be nonnegative, got {n}")
                                } else {
                                    format!("{prop} channel must be finite, got {n}")
                                },
                                None,
                            ));
                        }
                    }
                }
            }
        }
        "corner_colors" => {
            if node.kind == HirKind::Array {
                return Some(invalid_prop(
                    span,
                    "corner_colors requires null or a 4-tuple (top_left, top_right, bottom_right, bottom_left), not an array".into(),
                    None,
                ));
            } else if node.kind == HirKind::Tuple {
                let items: Vec<NodeId> = hir.children(value).collect();
                if !items
                    .iter()
                    .any(|&item| hir.node(item).kind == HirKind::Spread)
                {
                    if items.len() != 4 {
                        return Some(invalid_prop(
                            span,
                            format!(
                                "corner_colors requires 4 hex colors (top_left, top_right, bottom_right, bottom_left), got {} elements",
                                items.len()
                            ),
                            None,
                        ));
                    }
                    for item in items {
                        if let Some(text) = static_text(hir, item)
                            && let Some(diag) =
                                validate_color_literal(hir.node(item).span, "corner_colors", &text)
                        {
                            return Some(diag);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    None
}

fn node_type_of<'a>(module: EditorModule<'a>, expr: NodeId) -> Option<&'a str> {
    let ty = module.facts().get(expr.0 as usize)?.ty;
    let Type::Named(type_name) = module.types().get(ty.0 as usize)? else {
        return None;
    };
    let name = module.hir().name(*type_name);
    is_reel_node_type(name).then_some(name)
}

fn validate_host_call_param(
    hir: &Hir,
    mod_path: &str,
    export: &str,
    param_name: &str,
    value: NodeId,
) -> Option<Diagnostic> {
    let span = hir.node(value).span;
    if matches!(
        (mod_path, export, param_name),
        ("reel", "linear_gradient", "from" | "to") | ("reel", "box_shadow", "color")
    ) && let Some(text) = static_text(hir, value)
    {
        return validate_color_literal(span, param_name, &text);
    }
    if (mod_path, export, param_name) == ("reel::stage", "transition", "skip")
        && let Some(text) = static_text(hir, value)
        && !matches!(text.as_str(), "keep" | "finish")
    {
        return Some(choice_diagnostic(span, "skip", &text, &["keep", "finish"]));
    }
    let num = static_number(hir, value)?;
    if !num.is_finite() {
        return Some(invalid_prop(
            span,
            format!("{param_name} must be a finite number"),
            None,
        ));
    }
    match (mod_path, export, param_name) {
        ("reel", "particles" | "tween", "size_scale") if num < 0.0 => Some(invalid_prop(
            span,
            format!("size_scale must be nonnegative, got {num}"),
            None,
        )),
        ("reel", "box_shadow", "blur") if num < 0.0 => Some(invalid_prop(
            span,
            format!("blur must be nonnegative, got {num}"),
            None,
        )),
        ("reel", "tween" | "motion", "duration")
        | ("reel::stage", "transition", "duration" | "mask_softness")
        | ("reel", "wait" | "delay", "seconds")
            if num < 0.0 =>
        {
            Some(invalid_prop(
                span,
                format!("{param_name} must be nonnegative, got {num}"),
                None,
            ))
        }
        ("reel", "spring", "frequency") if !(0.01..=60.0).contains(&num) => Some(invalid_prop(
            span,
            format!("spring frequency must be between 0.01 and 60 Hz, got {num}"),
            None,
        )),
        ("reel", "spring", "damping") if !(0.01..=1.0).contains(&num) => Some(invalid_prop(
            span,
            format!("spring damping must be between 0.01 and 1, got {num}"),
            None,
        )),
        ("reel::audio" | "reel::video", "play", "rate") if !(0.25..=4.0).contains(&num) => {
            Some(invalid_prop(
                span,
                format!("playback rate must be between 0.25 and 4, got {num}"),
                None,
            ))
        }
        ("reel::audio" | "reel::video", "play", "volume" | "start" | "fade_in")
        | ("reel::audio", "stop", "fade_out")
            if num < 0.0 =>
        {
            Some(invalid_prop(
                span,
                format!("{param_name} must be nonnegative, got {num}"),
                None,
            ))
        }
        _ => None,
    }
}

fn check_image_mutual_exclusions<'a>(
    module: EditorModule<'a>,
    args: &[(&str, NodeId)],
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let repeat_arg = args.iter().find(|(k, _)| *k == "repeat").map(|(_, v)| *v);
    let slice_arg = args.iter().find(|(k, _)| *k == "slice").map(|(_, v)| *v);
    let corners_arg = args.iter().find(|(k, _)| *k == "corners").map(|(_, v)| *v);

    let repeat_active = repeat_arg.is_some_and(|v| {
        static_text(hir, v).is_some_and(|t| matches!(t.as_str(), "x" | "y" | "both"))
    });
    let slice_active = slice_arg.is_some_and(|v| {
        static_number(hir, v).is_some() || hir.node(v).kind == HirKind::Tuple
    });
    let corners_active = corners_arg.is_some_and(|v| hir.node(v).kind == HirKind::Tuple);

    if repeat_active
        && slice_active
        && let Some(rep) = repeat_arg
    {
        errors.push((
            module,
            invalid_prop(
                hir.node(rep).span,
                "image repeat and slice are mutually exclusive".into(),
                None,
            ),
        ));
    }
    if corners_active
        && (slice_active || repeat_active)
        && let Some(corners) = corners_arg
    {
        errors.push((
            module,
            invalid_prop(
                hir.node(corners).span,
                "image corners cannot be combined with slice or repeat".into(),
                None,
            ),
        ));
    }
}

fn check_media_start_end<'a>(
    module: EditorModule<'a>,
    args: &[(&str, NodeId)],
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let start = args
        .iter()
        .find(|(k, _)| *k == "start")
        .and_then(|(_, v)| static_number(hir, *v))
        .unwrap_or(0.0);
    if let Some(&(_, end_node)) = args.iter().find(|(k, _)| *k == "end")
        && let Some(end) = static_number(hir, end_node)
        && end.is_finite()
        && start.is_finite()
        && end <= start
    {
        errors.push((
            module,
            invalid_prop(
                hir.node(end_node).span,
                format!("playback end ({end}) must be greater than start ({start})"),
                None,
            ),
        ));
    }
}

fn object_static_fields(hir: &Hir, object: NodeId) -> Vec<(TextRange, String, bool, NodeId)> {
    let mut fields = Vec::new();
    if hir.node(object).kind != HirKind::Object {
        return fields;
    }
    for &element in hir.elements(object) {
        let HirElement::Node(field) = element else {
            continue;
        };
        let Form::Field { key, value } = hir.node(field).form else {
            continue;
        };
        match key {
            FieldKey::Name(tok) => {
                if let Some(name_id) = tok.name {
                    fields.push((tok.span, hir.name(name_id).to_owned(), false, value));
                }
            }
            FieldKey::Expression(expr) => {
                if let Some(text) = static_text(hir, expr) {
                    fields.push((hir.node(expr).span, text, true, value));
                }
            }
        }
    }
    fields
}

fn check_appearance_dict<'a>(
    module: EditorModule<'a>,
    dict: NodeId,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    for (key_span, key_name, quoted, value) in object_static_fields(hir, dict) {
        if !interaction_appearance::PROPERTIES.contains(&key_name.as_str()) {
            errors.push((
                module,
                unknown_property_diagnostic(
                    key_span,
                    &key_name,
                    quoted,
                    "appearance property",
                    interaction_appearance::PROPERTIES,
                ),
            ));
            continue;
        }
        if is_binding_call(module, value) {
            errors.push((
                module,
                invalid_prop(
                    hir.node(value).span,
                    format!("appearance property {key_name:?} does not accept bindings"),
                    None,
                ),
            ));
            continue;
        }
        if let Some(diag) = validate_node_property_dict_value(hir, None, &key_name, value) {
            errors.push((module, diag));
        }
    }
}

fn check_override_dict<'a>(
    module: EditorModule<'a>,
    node_type: Option<&str>,
    dict: NodeId,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let allowed: Vec<&'static str> = NodeProperty::NAMES
        .iter()
        .copied()
        .filter(|&name| name != "on_interaction")
        .collect();
    for (key_span, key_name, quoted, value) in object_static_fields(hir, dict) {
        if !allowed.contains(&key_name.as_str()) {
            errors.push((
                module,
                unknown_property_diagnostic(
                    key_span,
                    &key_name,
                    quoted,
                    "override property",
                    &allowed,
                ),
            ));
            continue;
        }
        if let Some(diag) = validate_node_property_dict_value(hir, node_type, &key_name, value) {
            errors.push((module, diag));
        }
    }
}

fn animatable_property_names() -> Vec<&'static str> {
    NodeProperty::PROPERTIES
        .iter()
        .chain(
            stage::animation_prefixes()
                .into_iter()
                .flat_map(|(_, fields)| fields),
        )
        .filter(|p| p.animatable)
        .map(|p| p.name)
        .collect()
}

fn check_tween_from_dict<'a>(
    module: EditorModule<'a>,
    dict: NodeId,
    args: &[(&str, NodeId)],
    has_spread: bool,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let animatable = animatable_property_names();
    for (key_span, key_name, quoted, value) in object_static_fields(hir, dict) {
        if !animatable.contains(&key_name.as_str()) {
            errors.push((
                module,
                unknown_property_diagnostic(
                    key_span,
                    &key_name,
                    quoted,
                    "animatable property",
                    &animatable,
                ),
            ));
            continue;
        }
        if !has_spread {
            let has_endpoint = args.iter().any(|(k, v)| {
                *k == key_name
                    && !matches!(
                        hir.node(*v).form,
                        Form::Literal { token } if token.kind == SyntaxKind::Null
                    )
            });
            if !has_endpoint {
                errors.push((
                    module,
                    invalid_prop(
                        key_span,
                        format!(
                            "tween 'from' key {key_name:?} requires a matching target endpoint on tween(...)"
                        ),
                        None,
                    ),
                ));
                continue;
            }
        }
        if let Some(diag) = validate_animatable_value(hir, &key_name, value) {
            errors.push((module, diag));
        }
    }
}

fn check_animatable_dict<'a>(
    module: EditorModule<'a>,
    _node_type: Option<&str>,
    dict: NodeId,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    let animatable = animatable_property_names();
    for (key_span, key_name, quoted, value) in object_static_fields(hir, dict) {
        if !animatable.contains(&key_name.as_str()) {
            errors.push((
                module,
                unknown_property_diagnostic(
                    key_span,
                    &key_name,
                    quoted,
                    "animatable node property",
                    &animatable,
                ),
            ));
            continue;
        }
        if let Some(diag) = validate_animatable_value(hir, &key_name, value) {
            errors.push((module, diag));
        }
    }
}

fn check_keyframes_list<'a>(
    module: EditorModule<'a>,
    node_type: Option<&str>,
    frames: NodeId,
    errors: &mut Vec<(EditorModule<'a>, Diagnostic)>,
) {
    let hir = module.hir();
    if hir.node(frames).kind != HirKind::Array {
        return;
    }
    let mut prev_time: Option<f64> = None;
    let mut saw_spread = false;
    for (idx, frame) in hir.children(frames).enumerate() {
        let frame_node = hir.node(frame);
        if frame_node.kind == HirKind::Spread {
            saw_spread = true;
            prev_time = None;
            continue;
        }
        if frame_node.kind != HirKind::Tuple {
            prev_time = None;
            continue;
        }
        let elems: Vec<NodeId> = hir.children(frame).collect();
        if elems
            .iter()
            .any(|&e| hir.node(e).kind == HirKind::Spread)
        {
            prev_time = None;
            continue;
        }
        if !(2..=3).contains(&elems.len()) {
            errors.push((
                module,
                invalid_prop(
                    frame_node.span,
                    format!(
                        "keyframe entry must be (seconds, values) or (seconds, values, easing), got {} elements",
                        elems.len()
                    ),
                    None,
                ),
            ));
            continue;
        }
        if let Some(time) = static_number(hir, elems[0]) {
            if !time.is_finite() || time < 0.0 {
                errors.push((
                    module,
                    invalid_prop(
                        hir.node(elems[0]).span,
                        format!("keyframe time must be a finite nonnegative number, got {time}"),
                        None,
                    ),
                ));
            } else if idx == 0 && !saw_spread && time != 0.0 {
                errors.push((
                    module,
                    invalid_prop(
                        hir.node(elems[0]).span,
                        format!("first keyframe must start at time 0, got {time}"),
                        None,
                    ),
                ));
            } else if let Some(prev) = prev_time
                && time <= prev
            {
                errors.push((
                    module,
                    invalid_prop(
                        hir.node(elems[0]).span,
                        format!(
                            "keyframe times must be strictly increasing ({time} is not greater than {prev})"
                        ),
                        None,
                    ),
                ));
            }
            prev_time = Some(time);
        } else {
            prev_time = None;
        }
        if let Some(node_ty) = node_type {
            check_animatable_dict(module, Some(node_ty), elems[1], errors);
        }
        if let Some(&seg_easing) = elems.get(2)
            && let Some(text) = static_text(hir, seg_easing)
            && !easing::CHOICES.contains(&text.as_str())
        {
            errors.push((
                module,
                choice_diagnostic(hir.node(seg_easing).span, "easing", &text, easing::CHOICES),
            ));
        }
    }
}

fn is_binding_call(module: EditorModule<'_>, expr: NodeId) -> bool {
    let hir = module.hir();
    let Form::Call { callee, .. } = hir.node(expr).form else {
        return false;
    };
    module
        .canonical_reference(callee)
        .is_some_and(|r| r.module == "reel" && matches!(r.export.as_deref(), Some("bind" | "derive")))
}

fn validate_animatable_value(hir: &Hir, prop: &str, value: NodeId) -> Option<Diagnostic> {
    if matches!(
        prop,
        "color" | "background" | "border_color" | "text_outline_color" | "text_shadow_color"
    ) {
        if let Some(diag) = validate_literal_kind(hir, prop, value, LiteralExpectation::String, false)
        {
            return Some(diag);
        }
        return validate_node_property_literal(hir, prop, value);
    }
    if matches!(prop, "brightness" | "color_offset") {
        let mut current = value;
        while let (HirKind::Group, Form::Single { child }) =
            (hir.node(current).kind, hir.node(current).form)
        {
            current = child;
        }
        if hir.node(current).kind != HirKind::Tuple
            && hir.node(current).kind != HirKind::Array
            && let Some(diag) =
                validate_literal_kind(hir, prop, value, LiteralExpectation::Number, false)
        {
            return Some(diag);
        }
        return validate_image_property_literal(hir, prop, value);
    }
    if let Some(diag) = validate_literal_kind(hir, prop, value, LiteralExpectation::Number, false) {
        return Some(diag);
    }
    validate_node_property_literal(hir, prop, value)
        .or_else(|| validate_image_property_literal(hir, prop, value))
        .or_else(|| validate_host_call_param(hir, "reel", "particles", prop, value))
}

#[derive(Clone, Copy)]
enum LiteralExpectation {
    Bool,
    String,
    Int,
    Number,
}

fn validate_node_property_dict_value(
    hir: &Hir,
    node_type: Option<&str>,
    prop: &str,
    value: NodeId,
) -> Option<Diagnostic> {
    let expectation = match prop {
        "visible" | "enabled" | "modal" | "clip" | "decorated" | "text_wrap" | "mask_invert"
        | "capture_included" | "feedback_paused" => Some((LiteralExpectation::Bool, false)),
        "blend" | "font" | "color" | "border_color" | "text_align" | "text_fit"
        | "text_outline_color" | "stretch" | "text_shadow_color" | "writing_mode"
        | "pointer_events" => {
            Some((LiteralExpectation::String, false))
        }
        "background" => Some((LiteralExpectation::String, true)),
        "reveal_fade_from" => Some((LiteralExpectation::Int, false)),
        "reveal" => Some((LiteralExpectation::Int, true)),
        "width" | "height" | "max_width" | "max_height" | "reveal_fade" => {
            Some((LiteralExpectation::Number, true))
        }
        "flex" | "x" | "y" | "opacity" | "invert" | "gap" | "font_size"
        | "border_width" | "corner_radius" | "rotation" | "scale_x" | "scale_y" | "anchor_x"
        | "anchor_y" | "reveal_fade_step" | "line_height" | "min_font_size" | "text_outline"
        | "mask_progress" | "mask_softness" | "mask_x" | "mask_y" | "align_x" | "align_y"
        | "font_weight" | "letter_spacing" | "word_spacing" | "text_shadow_x" | "text_shadow_y"
        | "effect_resolution_scale" | "feedback_alpha" => Some((LiteralExpectation::Number, false)),
        _ => None,
    };
    if let Some((expected, nullable)) = expectation
        && let Some(diag) = validate_literal_kind(hir, prop, value, expected, nullable)
    {
        return Some(diag);
    }
    let choices = node_property_choices(node_type.unwrap_or("reel::types::Node"), prop);
    if !choices.is_empty()
        && let Some(text) = static_text(hir, value)
        && !choices.contains(&text.as_str())
    {
        return Some(choice_diagnostic(
            hir.node(value).span,
            prop,
            &text,
            &choices,
        ));
    }
    validate_node_property_literal(hir, prop, value)
}

fn validate_literal_kind(
    hir: &Hir,
    prop: &str,
    value: NodeId,
    expected: LiteralExpectation,
    nullable: bool,
) -> Option<Diagnostic> {
    let mut current = value;
    while let (HirKind::Group, Form::Single { child }) =
        (hir.node(current).kind, hir.node(current).form)
    {
        current = child;
    }
    let node = hir.node(current);
    let span = node.span;
    let is_null = matches!(
        node.form,
        Form::Literal { token } if token.kind == SyntaxKind::Null
    );
    if is_null {
        return (!nullable).then(|| {
            invalid_prop(span, format!("{prop} does not accept null"), None)
        });
    }
    let is_bool = matches!(
        node.form,
        Form::Literal { token } if matches!(token.kind, SyntaxKind::True | SyntaxKind::False)
    );
    let is_string = static_text(hir, current).is_some();
    let is_number = static_number(hir, current).is_some();
    let is_int_literal = is_number && is_static_integer(hir, current);
    let is_container = matches!(node.kind, HirKind::Array | HirKind::Tuple | HirKind::Object);
    if !is_bool && !is_string && !is_number && !is_container {
        // Dynamic expression — never reject statically.
        return None;
    }
    let ok = match expected {
        LiteralExpectation::Bool => is_bool,
        LiteralExpectation::String => is_string,
        LiteralExpectation::Int => is_int_literal,
        LiteralExpectation::Number => is_number,
    };
    if ok {
        return None;
    }
    let expected_name = match expected {
        LiteralExpectation::Bool => "a bool",
        LiteralExpectation::String => "a string",
        LiteralExpectation::Int => "an int",
        LiteralExpectation::Number => "a number",
    };
    Some(invalid_prop(
        span,
        format!("{prop} requires {expected_name}"),
        None,
    ))
}

fn is_static_integer(hir: &Hir, id: NodeId) -> bool {
    let node = hir.node(id);
    match node.form {
        Form::Single { child } if node.kind == HirKind::Group => is_static_integer(hir, child),
        Form::Unary { operator, value }
            if matches!(operator.kind, SyntaxKind::Minus | SyntaxKind::Plus) =>
        {
            is_static_integer(hir, value)
        }
        Form::Literal { token } if token.kind == SyntaxKind::Number => {
            let raw = hir.text(token.span);
            !raw.contains('.') && !raw.contains('e') && !raw.contains('E')
        }
        _ => false,
    }
}

fn unknown_property_diagnostic(
    span: TextRange,
    actual: &str,
    quoted: bool,
    label: &str,
    allowed: &[&'static str],
) -> Diagnostic {
    let suggested =
        suggest_choice_fix(actual, allowed).or_else(|| closest_edit_match(actual, allowed));
    let fix = suggested.map(|suggestion| Fix {
        range: span,
        replacement: if quoted {
            format!("{suggestion:?}")
        } else {
            suggestion.to_owned()
        },
    });
    let message = match suggested {
        Some(suggestion) => format!("unknown {label} {actual:?}; did you mean {suggestion:?}?"),
        None => format!("unknown {label} {actual:?}"),
    };
    invalid_prop(span, message, fix)
}

fn closest_edit_match(actual: &str, candidates: &[&'static str]) -> Option<&'static str> {
    let max_dist = if actual.len() <= 4 { 1 } else { 2 };
    let mut best: Option<(&'static str, usize)> = None;
    let mut tied = false;
    for &candidate in candidates {
        let dist = levenshtein(actual, candidate);
        if dist <= max_dist {
            match best {
                None => {
                    best = Some((candidate, dist));
                    tied = false;
                }
                Some((_, best_dist)) if dist < best_dist => {
                    best = Some((candidate, dist));
                    tied = false;
                }
                Some((_, best_dist)) if dist == best_dist => {
                    tied = true;
                }
                _ => {}
            }
        }
    }
    (!tied).then(|| best.map(|(c, _)| c)).flatten()
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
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

        let source2 = r#"fn ui() { let n = text("hi", writing_mode: "horizontal-tb"); return n; }"#;
        let diag2 = expect_prop_error(source2);
        let fix2 = diag2
            .fix
            .expect("expected horizontal-tb -> horizontal_tb fix");
        assert_eq!(fix2.replacement, r#""horizontal_tb""#);

        let source3 = r#"fn ui() { let n = popup(placement: "bottom-start"); return n; }"#;
        let diag3 = expect_prop_error(source3);
        let fix3 = diag3
            .fix
            .expect("expected bottom-start -> bottom_start fix");
        assert_eq!(fix3.replacement, r#""bottom_start""#);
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
            r#"fn ui() { let n = image("a.png", slice: (1, -2, 3, 4)); return n; }"#,
            r#"fn ui() { let n = image("a.png", slice: -4); return n; }"#,
            r#"fn ui() { let n = image("a.png", brightness: (1, -0.5, 1)); return n; }"#,
            r#"fn ui() { audio.play("a.ogg").stop(fade_out: -1); }"#,
        ] {
            let _ = expect_prop_error(bad);
        }
        // Wrong-arity tuples and arrays are rejected by static type checking.
        for bad_type in [
            r#"fn ui() { let n = image("a.png", slice: [1, 2, 3, 4]); return n; }"#,
            r#"fn ui() { let n = image("a.png", slice: (1, 2)); return n; }"#,
            r#"fn ui() { let n = image("a.png", brightness: [1, 1, 1]); return n; }"#,
            r##"fn ui() { let n = image("a.png", corner_colors: ["#ffffff", "#ffffff", "#ffffff", "#ffffff"]); return n; }"##,
        ] {
            assert!(
                matches!(
                    compile_module(bad_type, "game::main", "src/main.aside", 1),
                    Err(SourceError::Analysis(_))
                ),
                "expected static type error for: {bad_type}"
            );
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

    #[test]
    fn validates_appearance_and_scope_override_dicts_with_typo_fixes() {
        // Typo in appearance state dict offers replacement fix.
        let src = r#"fn lazy_cg_page() { return appearance(hover: { opactiy: 0.5 }); }"#;
        let diag = expect_prop_error(src);
        let fix = diag.fix.expect("expected typo fix for opactiy");
        assert_eq!(fix.replacement, "opacity");
        let mut fixed = src.to_owned();
        fixed.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
        compile_module(&fixed, "game::main", "src/main.aside", 1).unwrap();

        // Non-appearance property, bind(), and out-of-range values are rejected.
        for bad in [
            r#"fn lazy_page() { return appearance(pressed: { x: 10 }); }"#,
            r#"fn lazy_page() { let m = model({ v: 1 }); return appearance(hover: { opacity: bind(m.v) }); }"#,
            r#"fn lazy_page() { return appearance(hover: { opacity: 2.0 }); }"#,
            r#"fn lazy_page() { return appearance(hover: { color: "red" }); }"#,
        ] {
            let _ = expect_prop_error(bad);
        }

        // Typo in scope.override dict offers replacement fix.
        let ov_src = r#"fn lazy_page() {
            let n = column();
            scope(body: |s| { s.override(n, { opactiy: 0.5 }); });
        }"#;
        let diag = expect_prop_error(ov_src);
        let fix = diag.fix.expect("expected typo fix for opactiy");
        assert_eq!(fix.replacement, "opacity");
        let mut fixed = ov_src.to_owned();
        fixed.replace_range(aside_compiler::byte_range(fix.range), &fix.replacement);
        compile_module(&fixed, "game::main", "src/main.aside", 1).unwrap();

        for bad in [
            r#"fn lazy_page() { let n = column(); scope(body: |s| { s.override(n, { on_interaction: |e| {} }); }); }"#,
            r#"fn lazy_page() { let n = column(); scope(body: |s| { s.override(n, { blend: "bogus" }); }); }"#,
            r#"fn lazy_page() { let n = column(); scope(body: |s| { s.override(n, { opacity: -0.2 }); }); }"#,
        ] {
            let _ = expect_prop_error(bad);
        }

        // Dynamic dicts and dynamic values never produce false positives.
        let dynamic = r#"
            fn lazy_page(d: any, v: any) {
                let n = column();
                let a = appearance(hover: d, pressed: { opacity: v });
                scope(body: |s| { s.override(n, d); s.override(n, { opacity: v }); });
                return a;
            }
        "#;
        compile_module(dynamic, "game::main", "src/main.aside", 1).unwrap();
    }

    #[test]
    fn validates_animation_image_media_and_transition_bounds_across_branches() {
        for bad in [
            r#"fn lazy_page(flag: bool) { let n = column(); if flag { tween(n, x: 10, duration: -1); } }"#,
            r#"fn lazy_page() { let n = column(); tween(n, opacity: 1.5, duration: 0.5); }"#,
            r#"fn lazy_page() { let n = column(); tween(n, x: 10, from: { opactiy: 0 }); }"#,
            r#"fn lazy_page() { let n = stack(); motion(n, { visible: 1 }); }"#,
            r#"fn lazy_page() { let n = stack(); keyframes(n, [(1, { x: 0 }), (0.5, { x: 10 })]); }"#,
            r#"fn lazy_page() { return image("a.png", repeat: "tile", slice: 4); }"#,
            r#"fn lazy_page() { return image("a.png", corners: ((0, 0), (1, 0), (1, 1), (0, 1)), slice: 4); }"#,
            r#"fn lazy_page() { return image("a.png", tile_scale: 0); }"#,
            r#"fn lazy_page() { return image("a.png", saturation: -1); }"#,
            r##"fn lazy_page() { return image("a.png", corner_colors: ("#ffffff", "#gggggg", "#ffffff", "#ffffff")); }"##,
            r#"fn lazy_page() { let n = stack(); spring(n, { x: 10 }, damping: 0); }"#,
            r#"fn lazy_page() { audio.play("a.ogg", rate: 0.1); }"#,
            r#"fn lazy_page() { audio.play("a.ogg", start: 5, end: 2); }"#,
            r#"fn lazy_page() { stage.transition(change: || {}, duration: -1); }"#,
            r#"fn lazy_page() { stage.transition(change: || {}, mask_softness: -1); }"#,
        ] {
            let _ = expect_prop_error(bad);
        }

        // Model targets in motion/keyframes allow arbitrary custom model keys without false positives.
        let model_ok = r#"
            fn lazy_page() {
                let pose = model({ custom_sway: 0 });
                let m = motion(pose, { custom_sway: 1 }, duration: 0.5);
                let k = keyframes(pose, [(0, { custom_sway: 0 }), (1, { custom_sway: 1 })]);
                return (m, k);
            }
        "#;
        compile_module(model_ok, "game::main", "src/main.aside", 1).unwrap();
    }

    #[test]
    fn resource_literals_covers_all_asset_sites_in_uncalled_cg_pages() {
        let source = r#"
            fn lazy_cg_page(flag: bool) {
                if flag {
                    let fx = particles("fx/snow.json");
                    let m1 = mask.alpha("masks/alpha.png");
                    let m2 = mask.gray("masks/gray.png");
                    let vid = video("video/op.mp4");
                    let _ = vid.play(cover: "covers/op.png");
                    let data = await assets.read("data/lore.json");
                    stage.transition(change: || {}, duration: 0.5, mask: "masks/curtain.png");
                    narrator("hello", voice: "voice/01.ogg");
                    let hero = character("Hero");
                    say([hero.line("line")], voice: ["voice/02.ogg", { source: "voice/03.ogg" }]);
                    let img = image("img/base.png");
                    img.source = "img/updated.png";
                    img.mask = "masks/updated.png";
                    scope(body: |s| { s.override(img, { mask: "masks/override.png" }); });
                    return (fx, m1, m2, data);
                }
            }
        "#;
        let compiled = compile_module(source, "game::main", "src/main.aside", 1).unwrap();
        let found: Vec<String> = resource_literals(EditorModule::from(&compiled.module), None)
            .map(|r| r.path)
            .collect();
        for expected in [
            "fx/snow.json",
            "masks/alpha.png",
            "masks/gray.png",
            "video/op.mp4",
            "covers/op.png",
            "data/lore.json",
            "masks/curtain.png",
            "voice/01.ogg",
            "voice/02.ogg",
            "voice/03.ogg",
            "img/base.png",
            "img/updated.png",
            "masks/updated.png",
            "masks/override.png",
        ] {
            assert!(
                found.iter().any(|p| p == expected),
                "missing resource literal {expected:?} in {found:?}"
            );
        }
    }
}
