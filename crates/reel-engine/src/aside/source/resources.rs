//! Recognize literal paths passed to registered Reel resource arguments.
use aside_compiler::{
    Diagnostic, DiagnosticCode, Severity, TextRange,
    editor::EditorModule,
    hir::{Form, HirKind, NodeId},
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

/// Inspect only recognized host calls. Resolved identities distinguish imported
/// aliases from similarly named author functions. Dynamic values are skipped.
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
            let (name, position) = match (reference.module.as_str(), reference.export.as_deref()?) {
                ("reel", "image" | "video") | ("reel::audio", "play") => ("source", 0),
                ("reel::game", "configure") => ("fonts", 3),
                _ => return None,
            };
            let mut next = Some(0);
            let value = hir.children(arguments).find_map(|argument| {
                let Form::Argument { name: label, value } = hir.node(argument).form else {
                    next = None;
                    return None;
                };
                if let Some(label) = label {
                    return (hir.name(label.name?) == name).then_some(value);
                }
                if hir.node(value).kind == HirKind::Spread {
                    next = None;
                    return None;
                }
                let index = next?;
                next = Some(index + 1);
                (index == position).then_some(value)
            })?;
            let list =
                name == "fonts" && matches!(hir.node(value).kind, HirKind::Array | HirKind::Tuple);
            Some((value, list))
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
