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
    Skin,
    List(usize, &'static str),
}

impl ResourceArgs {
    fn accepts(self, index: usize, label: Option<&str>) -> bool {
        match (self, label) {
            (Self::Source(position), None) => index == position,
            (Self::Source(_), Some(name)) => name == "source",
            (Self::List(position, _), None) => index == position,
            (Self::List(_, key), Some(name)) => name == key,
            // The first image_skin argument is the control. All others are states.
            (Self::Skin, None) => (1..=image_skin::STATE_NAMES.len()).contains(&index),
            (Self::Skin, Some(name)) => image_skin::STATE_NAMES.contains(&name),
        }
    }
}

/// Inspect literal sources, including queued audio, skin states, font lists and image strips.
/// Resolved identities distinguish imports from similarly named author functions.
/// Dynamic values and atlas crop tuples have no editable path.
pub fn resource_literals<'a>(
    module: EditorModule<'a>,
    selected: Option<&'a BranchSelection>,
) -> impl Iterator<Item = ResourceLiteral> + 'a {
    let hir = module.hir();
    hir.nodes
        .iter()
        .enumerate()
        .filter_map(move |(index, call)| {
            let Form::Call {
                callee,
                arguments: Some(arguments),
                ..
            } = call.form
            else {
                return None;
            };
            if selected.is_some_and(|selected| !selected.contains(NodeId(index as u32))) {
                return None;
            }
            let reference = module.canonical_reference(callee)?;
            let paths = match (reference.module.as_str(), reference.export.as_deref()?) {
                ("reel", "image" | "video") | ("reel::audio", "play") => ResourceArgs::Source(0),
                ("reel::audio", "queue") => ResourceArgs::Source(1),
                ("reel", "image_skin") => ResourceArgs::Skin,
                ("reel::game", "configure") => ResourceArgs::List(3, "fonts"),
                ("reel", "image_strip") => ResourceArgs::List(0, "sources"),
                _ => return None,
            };
            Some((arguments, paths))
        })
        .flat_map(move |(arguments, paths)| {
            // A spread obscures later positional arguments, but explicit names still resolve.
            let mut positional = true;
            hir.children(arguments)
                .enumerate()
                .filter_map(move |(index, argument)| {
                    let Form::Argument { name, value } = hir.node(argument).form else {
                        positional = false;
                        return None;
                    };
                    let label = match name {
                        Some(token) => Some(hir.name(token.name?)),
                        None if positional && hir.node(value).kind != HirKind::Spread => None,
                        None => {
                            positional = false;
                            return None;
                        }
                    };
                    if !paths.accepts(index, label) {
                        return None;
                    }
                    match (paths, hir.node(value).kind) {
                        (ResourceArgs::Skin, HirKind::Object) => {
                            Some((skin_source(hir, value)?, false))
                        }
                        (ResourceArgs::List(..), HirKind::Array | HirKind::Tuple) => {
                            Some((value, true))
                        }
                        _ => Some((value, false)),
                    }
                })
        })
        .flat_map(move |(value, list)| {
            std::iter::once(value)
                .filter(move |_| !list)
                .chain(hir.children(value).filter(move |_| list))
                .filter_map(move |node| {
                    let path = static_text(hir, node)?;
                    Some(ResourceLiteral {
                        path,
                        range: hir.node(node).span,
                    })
                })
        })
}

// Skin variants can override the file and the crop together. A spread or
// computed key can replace an earlier source, just like a duplicate field.
fn skin_source(hir: &Hir, object: NodeId) -> Option<NodeId> {
    for element in hir.elements(object).iter().rev() {
        let HirElement::Node(field) = *element else {
            continue;
        };
        let Form::Field { key, value } = hir.node(field).form else {
            return None;
        };
        let is_source = match key {
            FieldKey::Name(token) => hir.name(token.name?) == "source",
            FieldKey::Expression(key) => static_text(hir, key)? == "source",
        };
        if is_source {
            return Some(value);
        }
    }
    None
}
