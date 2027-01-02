//! References and symbol rename over bound names and canonical exports.
use std::collections::{BTreeMap, HashMap};

use aside_compiler::{
    SyntaxKind, TextRange, TextSize,
    editor::EditorModule,
    hir::{ExternalTarget, Form, HirKind, NodeId, SymbolId, SymbolKind, Type},
    semantic::{ExternalSymbol, SymbolReference},
};
use lsp_types::{
    DocumentChanges, Location, OneOf, OptionalVersionedTextDocumentIdentifier, Position,
    PrepareRenameResponse, TextDocumentEdit, TextEdit, Uri, WorkspaceEdit,
};

use crate::{
    position::Encoding,
    workspace::{Snapshot, Workspace, source_key},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberKind {
    Instance,
    Static,
    Variant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Identity<'a> {
    Binding(SymbolId),
    Export {
        module: &'a str,
        name: &'a str,
    },
    Member {
        module: &'a str,
        owner: &'a str,
        kind: MemberKind,
        name: &'a str,
    },
}

fn export(reference: &SymbolReference) -> Option<Identity<'_>> {
    let raw = reference.export.as_deref()?;
    let mut parts = raw.split("::");
    if let (Some(owner), Some(mode), Some(name), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    {
        let kind = match mode {
            "instance" => MemberKind::Instance,
            "static" => MemberKind::Static,
            "variant" => MemberKind::Variant,
            _ => return None,
        };
        return Some(Identity::Member {
            module: &reference.module,
            owner,
            kind,
            name,
        });
    }
    Some(Identity::Export {
        module: &reference.module,
        name: raw,
    })
}

fn occurrences_with_mode<'a>(
    module: EditorModule<'a>,
    split_aliases: bool,
    mut visit: impl FnMut(Identity<'a>, TextRange, bool),
) {
    let hir = module.hir();
    let mut aliased_imports = HashMap::new();
    if split_aliases {
        for node in &hir.nodes {
            if let Form::ImportPath {
                alias: Some(_),
                group: None,
                wildcard: false,
            } = node.form
            {
                aliased_imports.insert(node.span, ());
            }
        }
    }
    let mut symbols: Vec<_> = module
        .symbols()
        .iter()
        .enumerate()
        .map(|(index, symbol)| {
            (!matches!(symbol.kind, SymbolKind::Import | SymbolKind::Host)
                || (split_aliases
                    && symbol.kind == SymbolKind::Import
                    && aliased_imports.contains_key(&symbol.declaration)))
            .then_some(Identity::Binding(SymbolId(index as u32)))
        })
        .collect();
    for &id in module.exports() {
        let symbol = &module.symbols()[id.0 as usize];
        if symbol.kind != SymbolKind::Import {
            symbols[id.0 as usize] = Some(Identity::Export {
                module: module.canonical_path(),
                name: hir.name(symbol.name),
            });
        }
    }
    let mut import_exports = HashMap::new();
    for binding in module.external_bindings() {
        let Some(identity) = binding.descriptor.reference.as_deref().and_then(export) else {
            continue;
        };
        if let ExternalTarget::Symbol(id) = binding.target
            && matches!(
                module.symbols()[id.0 as usize].kind,
                SymbolKind::Import | SymbolKind::Host
            )
        {
            let symbol = &module.symbols()[id.0 as usize];
            if split_aliases && aliased_imports.contains_key(&symbol.declaration) {
                import_exports.insert(symbol.declaration, identity);
            } else {
                symbols[id.0 as usize] = Some(identity);
            }
        }
    }
    let mut imports = HashMap::new();
    let mut import_bindings = HashMap::new();
    for (index, (symbol, &identity)) in module.symbols().iter().zip(&symbols).enumerate() {
        let Some(identity) = identity else {
            continue;
        };
        match symbol.kind {
            SymbolKind::Import => {
                imports.insert(symbol.declaration, identity);
                import_bindings.insert(symbol.declaration, SymbolId(index as u32));
            }
            SymbolKind::Host | SymbolKind::Receiver | SymbolKind::Super => {}
            _ => visit(identity, symbol.declaration, true),
        }
    }
    let external = |id| {
        module
            .source_types()
            .external(id)
            .and_then(|symbol: &ExternalSymbol| symbol.reference.as_deref())
            .and_then(export)
            .or_else(|| {
                let binding = module.external_binding(ExternalTarget::Node(id))?;
                export(binding.descriptor.reference.as_deref()?)
            })
    };
    let mut class_owners: HashMap<NodeId, &str> = HashMap::new();
    for symbol in module.symbols() {
        if let Type::Class(class_id) = module.types()[symbol.ty.0 as usize] {
            class_owners.insert(class_id, hir.name(symbol.name));
        }
    }
    let enum_identity = |raw_name: &'a str, variant: &'a str| -> Identity<'a> {
        if let Some((mod_path, owner)) = raw_name.rsplit_once("::") {
            Identity::Member {
                module: mod_path,
                owner,
                kind: MemberKind::Variant,
                name: variant,
            }
        } else {
            Identity::Member {
                module: module.canonical_path(),
                owner: raw_name,
                kind: MemberKind::Variant,
                name: variant,
            }
        }
    };
    for (index, (node, facts)) in hir.nodes.iter().zip(module.facts()).enumerate() {
        let id = NodeId(index as u32);
        let binding = facts.symbol.and_then(|symbol| symbols[symbol.0 as usize]);
        match node.form {
            Form::Name { name } => {
                if let Some(identity) = binding
                    && facts
                        .symbol
                        .is_some_and(|id| module.symbols()[id.0 as usize].declaration != name.span)
                {
                    visit(identity, name.span, false);
                }
            }
            Form::TypeName => {
                let mut names = hir
                    .tokens(id)
                    .filter(|token| token.kind == SyntaxKind::Ident);
                let Some(first) = names.next() else {
                    continue;
                };
                let (name, identity) = match names.last() {
                    Some(last) => (last, external(id)),
                    None => (first, binding.or_else(|| external(id))),
                };
                if let Some(identity) = identity {
                    visit(identity, name.span, false);
                }
            }
            Form::Class { .. } => {
                if let Some(&owner) = class_owners.get(&id) {
                    for member in hir.children(id) {
                        let (decl, is_static) = match hir.node(member).form {
                            Form::Modified {
                                declaration,
                                static_member,
                                ..
                            } => (declaration, static_member),
                            _ => (member, false),
                        };
                        let token = match hir.node(decl).form {
                            Form::Function { name, .. } => name,
                            Form::Binding { pattern, .. } => match hir.node(pattern).form {
                                Form::Name { name } => Some(name),
                                _ => None,
                            },
                            _ => None,
                        };
                        if let Some(tok) = token {
                            let kind = if is_static {
                                MemberKind::Static
                            } else {
                                MemberKind::Instance
                            };
                            visit(
                                Identity::Member {
                                    module: module.canonical_path(),
                                    owner,
                                    kind,
                                    name: hir.text(tok.span),
                                },
                                tok.span,
                                true,
                            );
                        }
                    }
                }
            }
            Form::Member { object, key, .. } => {
                if let Some(identity) = external(id) {
                    visit(identity, key.span, false);
                } else {
                    let member_name = hir.text(key.span);
                    match &module.types()[module.facts()[object.0 as usize].ty.0 as usize] {
                        Type::Class(class_id) => {
                            if let Some(&owner) = class_owners.get(class_id) {
                                visit(
                                    Identity::Member {
                                        module: module.canonical_path(),
                                        owner,
                                        kind: MemberKind::Static,
                                        name: member_name,
                                    },
                                    key.span,
                                    false,
                                );
                            }
                        }
                        Type::Instance(class_id) => {
                            if let Some(&owner) = class_owners.get(class_id) {
                                visit(
                                    Identity::Member {
                                        module: module.canonical_path(),
                                        owner,
                                        kind: MemberKind::Instance,
                                        name: member_name,
                                    },
                                    key.span,
                                    false,
                                );
                            }
                        }
                        Type::Enum(name_id, _) => {
                            visit(enum_identity(hir.name(*name_id), member_name), key.span, false);
                        }
                        _ => {}
                    }
                }
            }
            Form::EnumCase { variant, .. } => {
                if let Some(identity) = external(id) {
                    visit(identity, variant.span, false);
                } else if let Type::Enum(name_id, _) | Type::Named(name_id) =
                    &module.types()[facts.ty.0 as usize]
                {
                    visit(
                        enum_identity(hir.name(*name_id), hir.text(variant.span)),
                        variant.span,
                        false,
                    );
                }
            }
            Form::ImportPath {
                alias,
                group: None,
                wildcard: false,
            } => {
                if split_aliases && let Some(alias_token) = alias {
                    if let Some(&export_identity) = import_exports.get(&node.span)
                        && let Some(name) = hir
                            .tokens(id)
                            .take_while(|token| token.kind != SyntaxKind::As)
                            .filter(|token| token.kind == SyntaxKind::Ident)
                            .last()
                    {
                        visit(export_identity, name.span, false);
                    }
                    if let Some(&local_id) = import_bindings.get(&node.span) {
                        visit(Identity::Binding(local_id), alias_token.span, true);
                    }
                } else if let Some(&identity) = imports.get(&node.span) {
                    if let Some(name) = hir
                        .tokens(id)
                        .take_while(|token| token.kind != SyntaxKind::As)
                        .filter(|token| token.kind == SyntaxKind::Ident)
                        .last()
                    {
                        visit(identity, name.span, false);
                    }
                    if let Some(alias) = alias {
                        visit(identity, alias.span, false);
                    }
                }
            }
            _ if node.kind == HirKind::Enum => {
                if let Some(enum_tok) = hir
                    .tokens(id)
                    .find(|token| token.kind == SyntaxKind::Ident)
                {
                    let owner = hir.text(enum_tok.span);
                    for variant in hir.children(id) {
                        if hir.node(variant).kind == HirKind::EnumVariant
                            && let Some(variant_tok) = hir
                                .tokens(variant)
                                .find(|token| token.kind == SyntaxKind::Ident)
                        {
                            visit(
                                Identity::Member {
                                    module: module.canonical_path(),
                                    owner,
                                    kind: MemberKind::Variant,
                                    name: hir.text(variant_tok.span),
                                },
                                variant_tok.span,
                                true,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn selected(
    module: EditorModule<'_>,
    offset: TextSize,
    split_aliases: bool,
) -> Option<(Identity<'_>, TextRange)> {
    let mut best = None;
    occurrences_with_mode(module, split_aliases, |identity, span, _| {
        if span.start() <= offset && offset <= span.end() && !span.is_empty() {
            let rank = (span.end() == offset, span.len());
            if best.is_none_or(|(old, _, _)| rank < old) {
                best = Some((rank, identity, span));
            }
        }
    });
    best.map(|(_, identity, span)| (identity, span))
}

fn collect(
    snapshot: &Snapshot,
    identity: Identity<'_>,
    encoding: Encoding,
    current_only: bool,
    declarations: bool,
    split_aliases: bool,
    locations: &mut Vec<Location>,
) {
    let mut collect_module = |module: EditorModule<'_>| {
        let path = module.canonical_path();
        let source = &snapshot.sources[path];
        if source.uri.as_str().starts_with("aside-native:") {
            return;
        }
        occurrences_with_mode(module, split_aliases, |found, span, declaration| {
            if identity == found && (!declaration || declarations) {
                locations.push(Location::new(
                    source.uri.clone(),
                    source.lines.range(&source.text, span, encoding),
                ));
            }
        });
    };
    if current_only {
        if let Some(module) = snapshot.module() {
            collect_module(module);
        }
    } else {
        snapshot.project.modules().for_each(collect_module);
    }
}

// Canonical module names are project-relative. Two independent game
// workspaces can both resolve game::helper without sharing a declaration.
fn same_export_source(current: &Snapshot, other: &Snapshot, module: &str) -> bool {
    current
        .sources
        .get(module)
        .zip(other.sources.get(module))
        .is_some_and(|(a, b)| source_key(&a.uri) == source_key(&b.uri))
}

fn check_rename_scope(
    snapshot: &Snapshot,
    identity: Identity<'_>,
    new_name: &str,
) -> Result<(), String> {
    if let Identity::Member {
        module: path,
        owner,
        kind,
        name: old_name,
        ..
    } = identity
    {
        let module = snapshot
            .project
            .modules()
            .find(|m| m.canonical_path() == path)
            .ok_or("missing member module")?;
        let mut conflict = false;
        occurrences_with_mode(module, true, |found, _, declaration| {
            if declaration
                && let Identity::Member {
                    module: m,
                    owner: o,
                    kind: k,
                    name,
                    ..
                } = found
                && m == path
                && o == owner
                && k == kind
                && name == new_name
                && name != old_name
            {
                conflict = true;
            }
        });
        if conflict {
            return Err(format!(
                "cannot rename to `{new_name}`: member already declared on `{owner}`"
            ));
        }
        return Ok(());
    }
    let (module, id) = match identity {
        Identity::Binding(id) => (snapshot.module().ok_or("missing declaration module")?, id),
        Identity::Export { module: path, name } => {
            let module = snapshot
                .project
                .modules()
                .find(|m| m.canonical_path() == path)
                .ok_or("missing export module")?;
            let id = module
                .exports()
                .iter()
                .copied()
                .find(|id| module.hir().name(module.symbols()[id.0 as usize].name) == name)
                .ok_or("missing export declaration")?;
            (module, id)
        }
        Identity::Member { .. } => unreachable!(),
    };
    let symbol = &module.symbols()[id.0 as usize];
    let scope = &module.scopes()[symbol.scope.0 as usize];
    if scope.symbols.iter().any(|other| {
        *other != id && module.hir().name(module.symbols()[other.0 as usize].name) == new_name
    }) {
        return Err(format!(
            "cannot rename to `{new_name}`: name already declared in this scope"
        ));
    }
    Ok(())
}

fn sorted(mut locations: Vec<Location>) -> Vec<Location> {
    locations.sort_unstable_by(|left, right| {
        (left.uri.as_str(), left.range.start, left.range.end).cmp(&(
            right.uri.as_str(),
            right.range.start,
            right.range.end,
        ))
    });
    locations.dedup();
    locations
}

fn validate_identifier(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "_" {
        return Err(format!("invalid identifier `{name}`"));
    }
    let lexed = aside_compiler::lex(name).map_err(|error| error.to_string())?;
    if !lexed.diagnostics.is_empty() {
        return Err(format!("invalid identifier `{name}`"));
    }
    let mut tokens = lexed
        .tokens
        .iter()
        .filter(|token| token.kind != SyntaxKind::Eof);
    let Some(first) = tokens.next() else {
        return Err(format!("invalid identifier `{name}`"));
    };
    if tokens.next().is_some() || first.kind != SyntaxKind::Ident || first.text(name) != name {
        return Err(format!("invalid identifier `{name}`"));
    }
    Ok(())
}

impl Workspace {
    pub(crate) fn references(
        &mut self,
        uri: &Uri,
        position: Position,
        encoding: Encoding,
        declarations: bool,
    ) -> Result<Vec<Location>, String> {
        let current = self.snapshot(uri)?;
        let Some((identity, _)) = reference_at(&current, position, encoding, false)? else {
            return Ok(Vec::new());
        };
        let lexical = matches!(identity, Identity::Binding(_));
        let mut locations = Vec::new();
        collect(
            &current,
            identity,
            encoding,
            lexical,
            declarations,
            false,
            &mut locations,
        );
        if let Identity::Export { module, .. } | Identity::Member { module, .. } = identity
            && let Some(project) = self.reference_project(uri, &current)?
            && same_export_source(&current, &project, module)
        {
            collect(
                &project,
                identity,
                encoding,
                false,
                declarations,
                false,
                &mut locations,
            );
        }
        Ok(sorted(locations))
    }

    pub(crate) fn prepare_rename(
        &mut self,
        uri: &Uri,
        position: Position,
        encoding: Encoding,
    ) -> Result<Option<PrepareRenameResponse>, String> {
        if uri.as_str().starts_with("aside-native:") {
            return Ok(None);
        }
        let current = self.snapshot(uri)?;
        let Some((identity, span)) = reference_at(&current, position, encoding, true)? else {
            return Ok(None);
        };
        if !self.is_renameable(&current, identity) {
            return Ok(None);
        }
        let source = current.source();
        let range = source.lines.range(&source.text, span, encoding);
        let placeholder = source.text
            [u32::from(span.start()) as usize..u32::from(span.end()) as usize]
            .to_owned();
        Ok(Some(PrepareRenameResponse::RangeWithPlaceholder {
            range,
            placeholder,
        }))
    }

    pub(crate) fn rename(
        &mut self,
        uri: &Uri,
        position: Position,
        new_name: &str,
        encoding: Encoding,
        versioned_edits: bool,
    ) -> Result<Option<WorkspaceEdit>, String> {
        if uri.as_str().starts_with("aside-native:") {
            return Err("cannot rename symbols in a read-only native document".into());
        }
        validate_identifier(new_name)?;
        let current = self.snapshot(uri)?;
        let Some((identity, span)) = reference_at(&current, position, encoding, true)? else {
            return Ok(None);
        };
        if !self.is_renameable(&current, identity) {
            return Err("symbol cannot be renamed".into());
        }
        let source = current.source();
        check_rename_scope(&current, identity, new_name)?;
        let old_name =
            &source.text[u32::from(span.start()) as usize..u32::from(span.end()) as usize];
        if old_name == new_name {
            return Ok(Some(WorkspaceEdit::default()));
        }

        let lexical = matches!(identity, Identity::Binding(_));
        let mut locations = Vec::new();
        collect(
            &current,
            identity,
            encoding,
            lexical,
            true,
            true,
            &mut locations,
        );
        if let Identity::Export { module, .. } | Identity::Member { module, .. } = identity {
            if let Some(project) = self.reference_project(uri, &current)?
                && same_export_source(&current, &project, module)
            {
                collect(
                    &project,
                    identity,
                    encoding,
                    false,
                    true,
                    true,
                    &mut locations,
                );
            }
            // Also check any other open buffers that may import the renamed export.
            let open_uris = self.open_uris();
            for other_uri in open_uris {
                if source_key(&other_uri) == source_key(uri)
                    || other_uri.as_str().starts_with("aside-native:")
                {
                    continue;
                }
                if let Ok(other_snapshot) = self.snapshot(&other_uri)
                    && same_export_source(&current, &other_snapshot, module)
                {
                    collect(
                        &other_snapshot,
                        identity,
                        encoding,
                        true,
                        true,
                        true,
                        &mut locations,
                    );
                }
            }
        }

        let locations = sorted(locations);
        if locations.is_empty() {
            return Ok(None);
        }

        let mut grouped: BTreeMap<String, (Uri, Vec<TextEdit>)> = BTreeMap::new();
        for location in locations {
            let entry = grouped
                .entry(location.uri.as_str().to_owned())
                .or_insert_with(|| (location.uri, Vec::new()));
            entry.1.push(TextEdit {
                range: location.range,
                new_text: new_name.to_owned(),
            });
        }

        if versioned_edits {
            let edits = grouped
                .into_values()
                .map(|(doc_uri, text_edits)| {
                    let version = self
                        .open_source_by_key(&source_key(&doc_uri))
                        .and_then(|src| src.version);
                    TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier {
                            uri: doc_uri,
                            version,
                        },
                        edits: text_edits.into_iter().map(OneOf::Left).collect(),
                    }
                })
                .collect();
            Ok(Some(WorkspaceEdit {
                document_changes: Some(DocumentChanges::Edits(edits)),
                ..Default::default()
            }))
        } else {
            #[allow(clippy::mutable_key_type)]
            let changes = grouped.into_values().collect();
            Ok(Some(WorkspaceEdit {
                changes: Some(changes),
                ..Default::default()
            }))
        }
    }

    fn is_renameable(&self, snapshot: &Snapshot, identity: Identity<'_>) -> bool {
        match identity {
            Identity::Binding(_) => true,
            Identity::Export { module, .. } | Identity::Member { module, .. } => {
                !self.host.environment.modules().contains_key(module)
                    && snapshot
                        .sources
                        .get(module)
                        .is_some_and(|src| !src.uri.as_str().starts_with("aside-native:"))
            }
        }
    }
}

fn reference_at<'a>(
    snapshot: &'a Snapshot,
    position: Position,
    encoding: Encoding,
    split_aliases: bool,
) -> Result<Option<(Identity<'a>, TextRange)>, String> {
    let source = snapshot.source();
    let offset = source
        .lines
        .offset(&source.text, position, encoding)
        .ok_or("invalid reference position")?;
    Ok(snapshot
        .module()
        .and_then(|module| selected(module, (offset as u32).into(), split_aliases)))
}
