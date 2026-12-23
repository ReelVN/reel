//! Project import paths from the existing grammar forms. Group prefixes use
//! interned names, so only complete requests need owned path components.
use super::{ImportKind, ImportRequest};
use crate::{
    SyntaxKind, TextRange,
    hir::{Form, Hir, HirElement, HirKind, NameId, NodeId},
};
use smallvec::SmallVec;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Projection {
    Source,
    Completion,
}

pub(super) enum Path {
    Group {
        node: NodeId,
        prefix: SmallVec<[NameId; 4]>,
    },
    Binding {
        request: ImportRequest,
        alias: Option<NameId>,
    },
}

impl Projection {
    /// Read one path node. The binder charges each node before entering it,
    /// including groups, and can stop without projecting the remaining paths.
    pub(super) fn path(
        self,
        hir: &Hir,
        node: NodeId,
        prefix: &[NameId],
        module: &str,
    ) -> Option<Path> {
        let Form::ImportPath {
            alias,
            group,
            wildcard,
        } = hir.node(node).form
        else {
            return None;
        };
        let mut parts = SmallVec::from_slice(prefix);
        parts.extend(
            hir.tokens(node)
                .take_while(|token| token.kind != SyntaxKind::As)
                .filter_map(|token| token.name),
        );
        if let Some(group) = group
            && (self == Self::Source || parts.is_empty() || hir.children(group).next().is_some())
        {
            return Some(Path::Group {
                node: group,
                prefix: parts,
            });
        }

        // An empty editor group or a trailing separator needs the module's
        // exports for completion. It never establishes a source binding.
        let incomplete = match self {
            Self::Source => false,
            Self::Completion => {
                let trailing_separator = matches!(
                    hir.elements(node).last(),
                    Some(HirElement::Token(token)) if token.kind == SyntaxKind::ColonColon
                );
                group.is_some() || trailing_separator
            }
        };
        let grouped = hir
            .node(node)
            .parent
            .is_some_and(|parent| hir.node(parent).kind == HirKind::ImportGroup);
        let kind = if wildcard {
            ImportKind::Wildcard
        } else if grouped && !incomplete {
            ImportKind::Symbol
        } else {
            ImportKind::NamespaceOrSymbol
        };
        Some(Path::Binding {
            request: ImportRequest {
                from: module.to_owned(),
                path: parts.iter().map(|&id| hir.name(id).to_owned()).collect(),
                kind,
            },
            alias: alias.and_then(|token| token.name),
        })
    }

    pub(super) fn visit(
        self,
        hir: &Hir,
        node: NodeId,
        prefix: &[NameId],
        module: &str,
        emit: &mut impl FnMut(ImportRequest, Option<NameId>),
    ) {
        match self.path(hir, node, prefix, module) {
            Some(Path::Group { node, prefix }) => {
                for child in hir.children(node) {
                    self.visit(hir, child, &prefix, module, emit);
                }
            }
            Some(Path::Binding { request, alias }) => emit(request, alias),
            None => {}
        }
    }

    pub(super) fn discover(self, hir: &Hir, module: &str) -> Vec<(ImportRequest, TextRange)> {
        let mut requests = Vec::new();
        for node in &hir.nodes {
            if let Form::Import { path } = node.form {
                self.visit(hir, path, &[], module, &mut |request, _| {
                    requests.push((request, node.span));
                });
            }
        }
        requests
    }
}
