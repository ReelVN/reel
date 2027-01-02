//! Recognize literal paths passed to registered Reel resource arguments.
use crate::aside::stage::image_skin;
use aside_compiler::{
    Diagnostic, DiagnosticCode, Severity, TextRange,
    editor::EditorModule,
    hir::{FieldKey, Form, Hir, HirElement, HirKind, NodeId},
    lowering::BranchSelection,
    strings::static_text,
};

/// One statically known logical resource path and its editable source range.
pub struct ResourceLiteral {
    pub path: String,
    pub range: TextRange,
}

impl ResourceLiteral {
    /// Report a missing path in the selected target's source resources.
    pub fn missing(&self, target: &str) -> Diagnostic {
        Diagnostic {
            code: DiagnosticCode::InvalidCall,
            severity: Severity::Warning,
            range: self.range,
            message: format!(
                "resource {:?} was not found for target {target:?}",
                self.path
            ),
            related: Vec::new(),
            fix: None,
        }
    }
}

#[derive(Clone, Copy)]
enum ResourceArgs {
    Source(usize),
    Named(&'static str),
    PosOrNamed(usize, &'static str),
    Skin,
    List(usize, &'static str),
    LayeredImage,
    MaskParam,
    VoiceParam,
    OverrideMask,
}

impl ResourceArgs {
    fn accepts(self, index: usize, label: Option<&str>) -> bool {
        match (self, label) {
            (Self::Source(position), None) => index == position,
            (Self::Source(_), Some(name)) => name == "source",
            (Self::Named(key), Some(name)) => name == key,
            (Self::Named(_), None) => false,
            (Self::PosOrNamed(position, _), None) => index == position,
            (Self::PosOrNamed(_, key), Some(name)) => name == key,
            (Self::List(position, _), None) => index == position,
            (Self::List(_, key), Some(name)) => name == key,
            // The first image_skin argument is the control. All others are states.
            (Self::Skin, None) => (1..=image_skin::STATE_NAMES.len()).contains(&index),
            (Self::Skin, Some(name)) => image_skin::STATE_NAMES.contains(&name),
            (Self::LayeredImage, None) => index == 0,
            (Self::LayeredImage, Some(name)) => name == "layers",
            (Self::MaskParam, Some("mask")) => true,
            (Self::MaskParam, _) => false,
            (Self::VoiceParam, Some("voice")) => true,
            (Self::VoiceParam, _) => false,
            (Self::OverrideMask, None) => index == 1,
            (Self::OverrideMask, Some("properties")) => true,
            (Self::OverrideMask, _) => false,
        }
    }
}

/// Inspect literal sources, including queued audio, skin states, font lists,
/// image strips, layered images, particles, masks, dialogue voice paths,
/// asset reads, node property assignments, and explicit `resources/...` asset literals.
/// Resolved identities distinguish imports from similarly named author functions.
/// Dynamic values and atlas crop tuples have no editable path.
pub fn resource_literals<'a>(
    module: EditorModule<'a>,
    selected: Option<&'a BranchSelection>,
) -> impl Iterator<Item = ResourceLiteral> + 'a {
    let hir = module.hir();
    let mut results = Vec::new();
    let mut seen_ranges = std::collections::BTreeSet::<(u32, u32)>::new();

    for (index, node) in hir.nodes.iter().enumerate() {
        let id = NodeId(index as u32);
        if selected.is_some_and(|selected| !selected.contains(id)) {
            continue;
        }
        if let Form::Call {
            callee,
            arguments: Some(arguments),
            ..
        } = node.form
        {
            let mut arg_modes = Vec::new();
            if let Some(reference) = module.canonical_reference(callee)
                && let Some(export) = reference.export.as_deref()
            {
                match (reference.module.as_str(), export) {
                    ("reel", "image" | "video" | "particles")
                    | ("reel::audio", "play")
                    | ("reel::mask", "alpha" | "gray") => {
                        arg_modes.push(ResourceArgs::Source(0));
                    }
                    ("reel::audio", "queue") => arg_modes.push(ResourceArgs::Source(1)),
                    ("reel::video", "play") => arg_modes.push(ResourceArgs::Named("cover")),
                    ("reel::assets", "read") => arg_modes.push(ResourceArgs::PosOrNamed(0, "path")),
                    ("reel::stage", "transition") => arg_modes.push(ResourceArgs::MaskParam),
                    ("reel::scope", "override") => arg_modes.push(ResourceArgs::OverrideMask),
                    ("reel", "narrator" | "say")
                    | ("reel::character", "speak")
                    | ("reel::speech", "append") => arg_modes.push(ResourceArgs::VoiceParam),
                    ("reel", "image_skin") => arg_modes.push(ResourceArgs::Skin),
                    ("reel::game", "configure") => arg_modes.push(ResourceArgs::List(3, "fonts")),
                    ("reel", "image_strip") => arg_modes.push(ResourceArgs::List(0, "sources")),
                    ("reel", "layered_image") => arg_modes.push(ResourceArgs::LayeredImage),
                    _ => {}
                }
                if reference.module == "reel"
                    && crate::aside::registry::is_node_constructor(&format!("reel::{export}"))
                {
                    arg_modes.push(ResourceArgs::MaskParam);
                }
            } else if matches!(
                hir.node(callee).form,
                Form::Member { key, .. } if key.name.is_some_and(|n| hir.name(n) == "override")
            ) && hir.children(arguments).next().is_some_and(|first| {
                matches!(
                    hir.node(first).form,
                    Form::Argument { value, .. } if module.facts().get(value.0 as usize).is_some_and(|f| {
                        matches!(
                            module.types().get(f.ty.0 as usize),
                            Some(aside_compiler::hir::Type::Named(n)) if {
                                let name = hir.name(*n);
                                name.starts_with("reel::types::") && name.ends_with("Node")
                            }
                        )
                    })
                )
            }) {
                arg_modes.push(ResourceArgs::OverrideMask);
            }
            for paths in arg_modes {
                let mut positional = true;
                for (arg_idx, argument) in hir.children(arguments).enumerate() {
                    let Form::Argument { name, value } = hir.node(argument).form else {
                        positional = false;
                        continue;
                    };
                    let label = match name {
                        Some(token) => match token.name {
                            Some(n) => Some(hir.name(n)),
                            None => continue,
                        },
                        None if positional && hir.node(value).kind != HirKind::Spread => None,
                        None => {
                            positional = false;
                            continue;
                        }
                    };
                    if !paths.accepts(arg_idx, label) {
                        continue;
                    }
                    match (paths, hir.node(value).kind) {
                        (ResourceArgs::Skin, HirKind::Object) => {
                            if let Some(src) = object_field(hir, value, "source") {
                                push_literal(hir, src, &mut seen_ranges, &mut results);
                            }
                        }
                        (ResourceArgs::OverrideMask, HirKind::Object) => {
                            if let Some(mask) = object_field(hir, value, "mask") {
                                push_literal(hir, mask, &mut seen_ranges, &mut results);
                            }
                        }
                        (ResourceArgs::OverrideMask, _) => {}
                        (ResourceArgs::VoiceParam, HirKind::Array | HirKind::Tuple) => {
                            for child in hir.children(value) {
                                if hir.node(child).kind == HirKind::Object {
                                    if let Some(src) = object_field(hir, child, "source") {
                                        push_literal(hir, src, &mut seen_ranges, &mut results);
                                    }
                                } else {
                                    push_literal(hir, child, &mut seen_ranges, &mut results);
                                }
                            }
                        }
                        (ResourceArgs::VoiceParam, HirKind::Object) => {
                            if let Some(src) = object_field(hir, value, "source") {
                                push_literal(hir, src, &mut seen_ranges, &mut results);
                            }
                        }
                        (ResourceArgs::List(..), HirKind::Array | HirKind::Tuple) => {
                            for child in hir.children(value) {
                                push_literal(hir, child, &mut seen_ranges, &mut results);
                            }
                        }
                        (ResourceArgs::LayeredImage, HirKind::Array | HirKind::Tuple) => {
                            for layer in hir.children(value) {
                                if hir.node(layer).kind == HirKind::Object
                                    && let Some(src) = object_field(hir, layer, "source")
                                {
                                    push_literal(hir, src, &mut seen_ranges, &mut results);
                                }
                            }
                        }
                        _ => push_literal(hir, value, &mut seen_ranges, &mut results),
                    }
                }
            }
        } else if node.kind == HirKind::Assignment
            && let Form::Binary {
                left,
                operator,
                right,
            } = node.form
            && operator.kind == aside_compiler::SyntaxKind::Eq
            && let Form::Member { object, key, .. } = hir.node(left).form
            && let aside_compiler::hir::Type::Named(type_name) =
                module.types()[module.facts()[object.0 as usize].ty.0 as usize]
            && hir.name(type_name).starts_with("reel::types::")
            && hir.name(type_name).ends_with("Node")
            && matches!(hir.text(key.span), "source" | "mask")
        {
            push_literal(hir, right, &mut seen_ranges, &mut results);
        } else if node.kind == HirKind::String
            && let Some(path) = static_text(hir, id)
            && is_explicit_resource_path(&path)
            && seen_ranges.insert((u32::from(node.span.start()), u32::from(node.span.end())))
        {
            results.push(ResourceLiteral {
                path,
                range: node.span,
            });
        }
    }

    results.into_iter()
}

fn push_literal(
    hir: &Hir,
    node: NodeId,
    seen: &mut std::collections::BTreeSet<(u32, u32)>,
    out: &mut Vec<ResourceLiteral>,
) {
    let span = hir.node(node).span;
    if let Some(path) = static_text(hir, node)
        && seen.insert((u32::from(span.start()), u32::from(span.end())))
    {
        out.push(ResourceLiteral { path, range: span });
    }
}

fn is_explicit_resource_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("resources/") else {
        return false;
    };
    !rest.is_empty() && !rest.ends_with('/') && !rest.contains("://")
}

// Skin variants and property dicts can override a field. A spread or
// computed key can replace an earlier field, just like a duplicate field.
fn object_field(hir: &Hir, object: NodeId, field_name: &str) -> Option<NodeId> {
    for element in hir.elements(object).iter().rev() {
        let HirElement::Node(field) = *element else {
            continue;
        };
        let Form::Field { key, value } = hir.node(field).form else {
            return None;
        };
        let matches = match key {
            FieldKey::Name(token) => hir.name(token.name?) == field_name,
            FieldKey::Expression(key) => static_text(hir, key)? == field_name,
        };
        if matches {
            return Some(value);
        }
    }
    None
}
