//! Resolvable document links for module imports and relative asset paths.
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

use aside_compiler::{SyntaxKind as K, SyntaxNode, TextRange};
use lsp_types::{DocumentLink, Uri};

use crate::{
    position::Encoding,
    workspace::{ModuleRoot, Source, Workspace, file_uri, module_file, source_key, uri_path},
};

impl Workspace {
    /// Collect clickable links for resolvable module imports and relative asset
    /// paths in plain string literals.
    pub(crate) fn document_links(
        &self,
        uri: &Uri,
        encoding: Encoding,
    ) -> Result<Vec<DocumentLink>, String> {
        if uri.as_str().starts_with("aside-native:") {
            return Ok(Vec::new());
        }
        let source = self.open_source(uri)?;
        let (roots, _) = self.effective_roots(uri);
        let doc_path = uri_path(uri);
        let doc_dir = doc_path
            .as_deref()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let resource_root = doc_path
            .as_deref()
            .and_then(|path| self.source_watch_root_for(path));
        let asset_roots = AssetRoots {
            doc_dir: doc_dir.as_deref(),
            resource_root: resource_root.as_deref(),
            roots: &roots,
        };
        let mut links = Vec::new();
        let mut seen = BTreeSet::new();

        for node in source.parsed.syntax().descendants() {
            match node.kind() {
                K::UsePath => {
                    self.collect_import_link(
                        source,
                        &node,
                        &roots,
                        encoding,
                        &mut seen,
                        &mut links,
                    );
                }
                K::StringExpr => {
                    collect_asset_link(
                        source,
                        &node,
                        &asset_roots,
                        encoding,
                        &mut seen,
                        &mut links,
                    );
                }
                _ => {}
            }
        }

        links.sort_by_key(|link| (link.range.start, link.range.end));
        Ok(links)
    }

    fn collect_import_link(
        &self,
        source: &Source,
        node: &SyntaxNode,
        roots: &[ModuleRoot],
        encoding: Encoding,
        seen: &mut BTreeSet<(u32, u32)>,
        links: &mut Vec<DocumentLink>,
    ) {
        // Collect prefix segments from enclosing `UsePath` ancestors (for grouped imports).
        let mut prefix_parts = Vec::new();
        let ancestors: Vec<_> = node
            .ancestors()
            .skip(1)
            .filter(|ancestor| ancestor.kind() == K::UsePath)
            .collect();
        for ancestor in ancestors.iter().rev() {
            for token in ancestor
                .children_with_tokens()
                .filter_map(|element| element.into_token())
            {
                if token.kind() == K::As {
                    return;
                }
                if token.kind() == K::Ident {
                    prefix_parts.push(token.text().to_owned());
                }
            }
        }

        // Walk identifier segments in this `UsePath` before `as`.
        let mut local_tokens = Vec::new();
        for token in node
            .children_with_tokens()
            .filter_map(|element| element.into_token())
        {
            if token.kind() == K::As {
                break;
            }
            if token.kind() == K::Ident {
                local_tokens.push(token);
            }
        }
        if local_tokens.is_empty() {
            return;
        }

        // Try longest resolvable module prefix in this `UsePath`.
        let mut parts = prefix_parts;
        let mut best: Option<(String, TextRange, Uri)> = None;
        let first_start = local_tokens[0].text_range().start();
        for token in &local_tokens {
            parts.push(token.text().to_owned());
            let candidate = parts.join("::");
            if let Some(target) = self.resolve_source_module(&candidate, roots) {
                let span = TextRange::new(first_start, token.text_range().end());
                best = Some((candidate, span, target));
            }
        }

        if let Some((module_name, span, target)) = best {
            let key = (u32::from(span.start()), u32::from(span.end()));
            if seen.insert(key) {
                links.push(DocumentLink {
                    range: source.lines.range(&source.text, span, encoding),
                    target: Some(target),
                    tooltip: Some(format!("Open module {module_name}")),
                    data: None,
                });
            }
        }
    }

    fn resolve_source_module(&self, name: &str, roots: &[ModuleRoot]) -> Option<Uri> {
        if self.host.environment.modules().contains_key(name) {
            return None;
        }
        let canonical = roots
            .last()
            .and_then(|root| self.project_import_name(name, &root.prefix));
        let lookup = canonical.as_deref().unwrap_or(name);
        let file = module_file(lookup, roots)?;
        let file_uri = file_uri(&file).ok()?;
        if let Some(open) = self.open_source_by_key(&source_key(&file_uri)) {
            return Some(open.uri.clone());
        }
        file.is_file().then_some(file_uri)
    }
}

struct AssetRoots<'a> {
    doc_dir: Option<&'a Path>,
    resource_root: Option<&'a Path>,
    roots: &'a [ModuleRoot],
}

fn collect_asset_link(
    source: &Source,
    node: &SyntaxNode,
    asset_roots: &AssetRoots<'_>,
    encoding: Encoding,
    seen: &mut BTreeSet<(u32, u32)>,
    links: &mut Vec<DocumentLink>,
) {
    // Only link plain (non-interpolated) string literals.
    if node
        .children()
        .any(|child| child.kind() == K::Interpolation)
    {
        return;
    }
    let mut start = None;
    let mut end = None;
    for element in node.children_with_tokens() {
        let Some(token) = element.into_token() else {
            continue;
        };
        match token.kind() {
            K::StringStart => start = Some(token.text_range().end()),
            K::StringEnd => end = Some(token.text_range().start()),
            _ => {}
        }
    }
    let (Some(start), Some(end)) = (start, end) else {
        return;
    };
    if start >= end {
        return;
    }
    let raw = &source.text[u32::from(start) as usize..u32::from(end) as usize];
    if !looks_like_relative_asset_path(raw) {
        return;
    }

    let Some(resolved) = resolve_asset_file(raw, asset_roots) else {
        return;
    };
    let Ok(target) = file_uri(&resolved) else {
        return;
    };
    let key = (u32::from(start), u32::from(end));
    if seen.insert(key) {
        links.push(DocumentLink {
            range: source
                .lines
                .range(&source.text, TextRange::new(start, end), encoding),
            target: Some(target),
            tooltip: Some(format!("Open {raw}")),
            data: None,
        });
    }
}

fn looks_like_relative_asset_path(raw: &str) -> bool {
    if raw.is_empty()
        || raw.len() > 260
        || raw.contains('\n')
        || raw.contains('\r')
        || raw.contains('\\')
        || raw.contains("://")
        || raw.starts_with('/')
    {
        return false;
    }
    let path = Path::new(raw);
    if !raw.contains('/') && path.extension().is_none() {
        return false;
    }
    path.components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

fn resolve_asset_file(raw: &str, asset_roots: &AssetRoots<'_>) -> Option<PathBuf> {
    if let Some(res_root) = asset_roots.resource_root {
        let direct = res_root.join(raw);
        if direct.is_file() {
            return Some(direct);
        }
        if let Some(stripped) = raw.strip_prefix("resources/") {
            let under_res = res_root.join(stripped);
            if under_res.is_file() {
                return Some(under_res);
            }
        }
        if let Some(parent) = res_root.parent() {
            let from_parent = parent.join(raw);
            if from_parent.is_file() {
                return Some(from_parent);
            }
        }
    }
    let mut bases = Vec::new();
    if let Some(dir) = asset_roots.doc_dir {
        bases.push(dir.to_path_buf());
    }
    for root in asset_roots.roots {
        if !bases.contains(&root.path) {
            bases.push(root.path.clone());
        }
        if let Some(parent) = root.path.parent() {
            let parent = parent.to_path_buf();
            if !bases.contains(&parent) {
                bases.push(parent);
            }
        }
    }
    for base in bases {
        let candidate = base.join(raw);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
