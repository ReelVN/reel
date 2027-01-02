//! Document and workspace symbol queries from lossless syntax trees.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use aside_compiler::{SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange};
use lsp_types::*;

use crate::{
    position::Encoding,
    workspace::{Source, Workspace, file_uri, source_key},
};

const MAX_WORKSPACE_FILES: usize = 256;
const MAX_WORKSPACE_SYMBOLS: usize = 500;

impl Workspace {
    pub(crate) fn document_symbols(
        &self,
        uri: &Uri,
        encoding: Encoding,
        hierarchical: bool,
    ) -> Result<DocumentSymbolResponse, String> {
        let source = self.open_source(uri)?;
        let symbols = Outline { source, encoding }.children(&source.parsed.syntax(), false);
        if hierarchical {
            return Ok(DocumentSymbolResponse::Nested(symbols));
        }
        let mut flat = Vec::new();
        flatten(symbols, uri, None, &mut flat);
        Ok(DocumentSymbolResponse::Flat(flat))
    }

    /// Search declarations across open documents and indexed project `.aside` files.
    pub(crate) fn workspace_symbols(
        &mut self,
        query: &str,
        encoding: Encoding,
    ) -> Result<Vec<SymbolInformation>, String> {
        let mut sources: BTreeMap<String, Source> = BTreeMap::new();
        let mut roots = BTreeSet::new();

        for source in self.open_sources() {
            if source.uri.as_str().starts_with("aside-native:") {
                continue;
            }
            sources.insert(source_key(&source.uri), source.clone());
            let (effective, _) = self.effective_roots(&source.uri);
            for root in effective {
                roots.insert(root.path);
            }
        }

        let mut disk_files = Vec::new();
        for root in roots {
            collect_aside_files(&root, &mut disk_files, MAX_WORKSPACE_FILES);
            if disk_files.len() >= MAX_WORKSPACE_FILES {
                break;
            }
        }

        for path in disk_files {
            let Ok(uri) = file_uri(&path) else {
                continue;
            };
            let key = source_key(&uri);
            if sources.contains_key(&key) {
                continue;
            }
            if let Ok(Some(source)) = self.file_source(&path, uri, &key) {
                sources.insert(key, source);
            }
        }

        let mut matched: Vec<(u8, SymbolInformation)> = Vec::new();
        for source in sources.values() {
            let symbols = Outline { source, encoding }.children(&source.parsed.syntax(), false);
            let mut flat = Vec::new();
            flatten(symbols, &source.uri, None, &mut flat);
            for symbol in flat {
                if let Some(rank) = match_rank(&symbol.name, query) {
                    matched.push((rank, symbol));
                }
            }
        }

        matched.sort_by(|(left_rank, left), (right_rank, right)| {
            (
                left_rank,
                left.name.as_str(),
                left.location.uri.as_str(),
                left.location.range.start,
            )
                .cmp(&(
                    right_rank,
                    right.name.as_str(),
                    right.location.uri.as_str(),
                    right.location.range.start,
                ))
        });
        matched.truncate(MAX_WORKSPACE_SYMBOLS);
        Ok(matched.into_iter().map(|(_, symbol)| symbol).collect())
    }
}

fn collect_aside_files(directory: &Path, out: &mut Vec<PathBuf>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    // Never follow links into another project or back to an ancestor.
    let mut paths: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let kind = entry.file_type().ok()?;
            (kind.is_dir() || kind.is_file()).then(|| (entry.path(), kind.is_dir()))
        })
        .collect();
    paths.sort();
    for (path, is_dir) in paths {
        if out.len() >= limit {
            break;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || matches!(name, "target" | "node_modules") {
            continue;
        }
        if is_dir {
            collect_aside_files(&path, out, limit);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "aside")
        {
            out.push(path);
        }
    }
}

/// Rank how well `name` matches `query` (0 = exact/prefix, 1 = substring, 2 = subsequence).
fn match_rank(name: &str, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    let name_lower = name.to_lowercase();
    let query_lower = query.to_lowercase();
    if name_lower.starts_with(&query_lower) {
        return Some(0);
    }
    if name_lower.contains(&query_lower) {
        return Some(1);
    }
    let mut chars = name_lower.chars();
    for expected in query_lower.chars() {
        if !chars.any(|ch| ch == expected) {
            return None;
        }
    }
    Some(2)
}

struct Outline<'a> {
    source: &'a Source,
    encoding: Encoding,
}

impl Outline<'_> {
    fn children(&self, parent: &SyntaxNode, member: bool) -> Vec<DocumentSymbol> {
        let mut symbols = Vec::new();
        for outer in parent.children() {
            let declaration = if outer.kind() == K::ModifiedDecl {
                outer.children().next()
            } else {
                Some(outer.clone())
            };
            let Some(declaration) = declaration else {
                continue;
            };
            let range = outer.text_range();
            match declaration.kind() {
                K::FnDecl => symbols.extend(ident(&declaration).map(|name| {
                    let kind = if member {
                        SymbolKind::METHOD
                    } else {
                        SymbolKind::FUNCTION
                    };
                    self.symbol(name, kind, range, None)
                })),
                K::ClassDecl => symbols.extend(ident(&declaration).map(|name| {
                    self.symbol(
                        name,
                        SymbolKind::CLASS,
                        range,
                        Some(self.children(&declaration, true)),
                    )
                })),
                K::EnumDecl => symbols.extend(ident(&declaration).map(|name| {
                    let variants = declaration
                        .children()
                        .filter(|child| child.kind() == K::EnumVariant)
                        .filter_map(|variant| {
                            ident(&variant).map(|variant_name| {
                                self.symbol(
                                    variant_name,
                                    SymbolKind::ENUM_MEMBER,
                                    variant.text_range(),
                                    None,
                                )
                            })
                        })
                        .collect();
                    self.symbol(name, SymbolKind::ENUM, range, Some(variants))
                })),
                K::TypeAliasDecl => symbols.extend(
                    declaration
                        .children_with_tokens()
                        .filter_map(|element| element.into_token())
                        .filter(|token| token.kind() == K::Ident)
                        .nth(1)
                        .map(|name| self.symbol(name, SymbolKind::TYPE_PARAMETER, range, None)),
                ),
                K::LetDecl => {
                    let kind = if member {
                        SymbolKind::FIELD
                    } else {
                        SymbolKind::VARIABLE
                    };
                    if let Some(pattern) = declaration.children().next() {
                        let mut bindings = Vec::new();
                        binding_names(&pattern, &mut bindings);
                        symbols.extend(
                            bindings
                                .into_iter()
                                .map(|name| self.symbol(name, kind, range, None)),
                        );
                    }
                }
                _ => {}
            }
        }
        symbols
    }

    #[allow(deprecated)]
    fn symbol(
        &self,
        name: SyntaxToken,
        kind: SymbolKind,
        range: TextRange,
        children: Option<Vec<DocumentSymbol>>,
    ) -> DocumentSymbol {
        let position = |range| {
            self.source
                .lines
                .range(&self.source.text, range, self.encoding)
        };
        DocumentSymbol {
            name: name.text().into(),
            detail: None,
            kind,
            tags: None,
            deprecated: None,
            range: position(range),
            selection_range: position(name.text_range()),
            children,
        }
    }
}

fn ident(node: &SyntaxNode) -> Option<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == K::Ident)
}

fn binding_names(pattern: &SyntaxNode, names: &mut Vec<SyntaxToken>) {
    match pattern.kind() {
        K::NamePattern | K::RestPattern => {
            names.extend(ident(pattern).filter(|name| name.text() != "_"))
        }
        K::PatternField
            if !pattern
                .children_with_tokens()
                .any(|part| part.kind() == K::Colon) =>
        {
            names.extend(ident(pattern))
        }
        K::TuplePattern
        | K::ArrayPattern
        | K::GroupPattern
        | K::ObjectPattern
        | K::PatternField
        | K::TypePattern => {
            for child in pattern.children() {
                binding_names(&child, names);
            }
        }
        // The alternatives of a valid or-pattern declare the same bindings.
        K::OrPattern => {
            if let Some(first) = pattern.children().next() {
                binding_names(&first, names);
            }
        }
        _ => {}
    }
}

#[allow(deprecated)]
fn flatten(
    symbols: Vec<DocumentSymbol>,
    uri: &Uri,
    container: Option<&str>,
    flat: &mut Vec<SymbolInformation>,
) {
    for symbol in symbols {
        let container_index = flat.len();
        flat.push(SymbolInformation {
            name: symbol.name,
            kind: symbol.kind,
            tags: symbol.tags,
            deprecated: None,
            location: Location::new(uri.clone(), symbol.selection_range),
            container_name: container.map(str::to_owned),
        });
        if let Some(children) = symbol.children {
            let name = flat[container_index].name.clone();
            flatten(children, uri, Some(&name), flat);
        }
    }
}
