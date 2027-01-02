//! Editor queries consume compiler scopes, facts and canonical symbol references.
use crate::{
    position::Encoding,
    workspace::{HostIndex, Snapshot, Source, Workspace, import_path_at},
};
use aside_compiler::hir::SymbolKind;
use aside_compiler::{
    SyntaxKind as K, TextRange, TextSize, editor::EditorModule, hir::*, semantic::*,
};
use lsp_types::*;
use std::{cmp::Reverse, collections::BTreeSet};

fn contains(span: TextRange, offset: usize) -> bool {
    u32::from(span.start()) as usize <= offset && offset <= u32::from(span.end()) as usize
}
fn scope_at(module: EditorModule<'_>, offset: usize) -> Option<ScopeId> {
    module
        .scopes()
        .iter()
        .enumerate()
        .filter(|(_, scope)| contains(scope.span, offset))
        .min_by_key(|(index, scope)| (u32::from(scope.span.len()), Reverse(*index)))
        .map(|(index, _)| ScopeId(index as u32))
}
fn visible(module: EditorModule<'_>, offset: usize) -> Vec<SymbolId> {
    let mut scope = scope_at(module, offset);
    let mut names = BTreeSet::new();
    let mut result = Vec::new();
    while let Some(id) = scope {
        let current = &module.scopes()[id.0 as usize];
        for &id in current.symbols.iter().rev() {
            let symbol = &module.symbols()[id.0 as usize];
            if symbol.initialization == Initialization::Declaration
                && u32::from(symbol.declaration.start()) as usize > offset
            {
                continue;
            }
            if names.insert(symbol.name) {
                result.push(id);
            }
        }
        scope = current.parent;
    }
    result
}
fn external(
    module: EditorModule<'_>,
    node: Option<NodeId>,
    symbol: Option<SymbolId>,
) -> Option<&ExternalSymbol> {
    if let Some(value) = node.and_then(|node| module.source_types().external(node)) {
        return Some(value);
    }
    node.and_then(|node| module.external_binding(ExternalTarget::Node(node)))
        .or_else(|| {
            symbol.and_then(|symbol| module.external_binding(ExternalTarget::Symbol(symbol)))
        })
        .map(|binding| binding.descriptor.as_ref())
}
fn named_type(module: EditorModule<'_>, ty: TypeId) -> Option<&str> {
    match &module.types()[ty.0 as usize] {
        Type::Named(name) => Some(module.hir().name(*name)),
        Type::Union(types) => {
            let mut name = None;
            for &ty in types {
                if matches!(module.types()[ty.0 as usize], Type::Null) {
                    continue;
                }
                let candidate = named_type(module, ty)?;
                if name.is_some_and(|name| name != candidate) {
                    return None;
                }
                name = Some(candidate);
            }
            name
        }
        _ => None,
    }
}
pub(crate) fn hint_label(ty: &TypeHint) -> String {
    ty.to_string()
}
fn type_label(module: EditorModule<'_>, ty: TypeId) -> String {
    module.display_type(ty).to_string()
}
fn inferred_label(module: EditorModule<'_>, ty: &TypeHint) -> String {
    if let TypeHint::Named(name) = ty
        && let Some(local) = name
            .strip_prefix(module.canonical_path())
            .and_then(|name| name.strip_prefix("::"))
    {
        return local.into();
    }
    ty.to_string()
}

mod signature;
use signature::{
    Signature, call_at, external_signature, function_signature, host_signature, local_signature,
    value_signature,
};
fn declaration_node(source: &Source, span: TextRange) -> Option<aside_compiler::SyntaxNode> {
    source
        .parsed
        .syntax()
        .descendants()
        .filter(|node| {
            matches!(
                node.kind(),
                K::FnDecl
                    | K::LetDecl
                    | K::ClassDecl
                    | K::EnumDecl
                    | K::EnumVariant
                    | K::TypeAliasDecl
                    | K::Param
            ) && node.text_range().contains_range(span)
        })
        .min_by_key(|node| u32::from(node.text_range().len()))
}
fn source_docs(source: &Source, span: TextRange) -> Option<String> {
    aside_compiler::documentation::declaration(&declaration_node(source, span)?)
        .map(|documentation| documentation.markdown)
}
fn source_symbol<'a>(
    snapshot: &'a Snapshot,
    reference: &SymbolReference,
) -> Option<(EditorModule<'a>, &'a Source, SymbolId)> {
    let module = snapshot.project.module(&reference.module)?;
    let source = snapshot.sources.get(&reference.module)?;
    let id = *module.exports().iter().find(|&&id| {
        Some(module.hir().name(module.symbols()[id.0 as usize].name)) == reference.export.as_deref()
    })?;
    Some((module, source, id))
}
fn source_class<'a>(
    snapshot: &'a Snapshot,
    name: &str,
) -> Option<(EditorModule<'a>, &'a Source, NodeId)> {
    let (path, name) = name.rsplit_once("::")?;
    let module = snapshot.project.module(path)?;
    let source = snapshot.sources.get(path)?;
    let class =
        module
            .symbols()
            .iter()
            .find_map(|symbol| match module.types()[symbol.ty.0 as usize] {
                Type::Class(class) if module.hir().name(symbol.name) == name => Some(class),
                _ => None,
            })?;
    Some((module, source, class))
}
#[derive(Clone, Copy)]
struct ClassSource<'a> {
    module: EditorModule<'a>,
    source: &'a Source,
    class: NodeId,
}
// Source classes can inherit a local class or a canonical imported class. Keep
// each declaration's module so defaults, documentation and types use its source.
fn class_ancestors<'a>(
    snapshot: &'a Snapshot,
    start: ClassSource<'a>,
) -> impl Iterator<Item = ClassSource<'a>> + 'a {
    let mut next = Some(start);
    let mut seen = BTreeSet::new();
    std::iter::from_fn(move || {
        let current = next.take()?;
        if !seen.insert((current.module.canonical_path(), current.class.0)) {
            return None;
        }
        next = match current.module.hir().node(current.class).form {
            Form::Class {
                base: Some(base), ..
            } => {
                match current.module.types()[current.module.facts()[base.0 as usize].ty.0 as usize]
                {
                    Type::Class(class) => Some(ClassSource { class, ..current }),
                    Type::Named(name) => source_class(snapshot, current.module.hir().name(name))
                        .map(|(module, source, class)| ClassSource {
                            module,
                            source,
                            class,
                        }),
                    _ => None,
                }
            }
            _ => None,
        };
        Some(current)
    })
}
fn declared_class_members(
    module: EditorModule<'_>,
    class: NodeId,
    instance: bool,
) -> impl Iterator<Item = (HirToken, NodeId)> + '_ {
    module.hir().children(class).filter_map(move |member| {
        let (node, is_static) = match module.hir().node(member).form {
            Form::Modified {
                declaration,
                static_member,
                ..
            } => (declaration, static_member),
            _ => (member, false),
        };
        if is_static == instance {
            return None;
        }
        let name = match module.hir().node(node).form {
            Form::Function { name, .. } => name,
            Form::Binding { pattern, .. } => match module.hir().node(pattern).form {
                Form::Name { name } => Some(name),
                _ => None,
            },
            _ => None,
        }?;
        Some((name, node))
    })
}
fn source_member_reference<'a>(
    snapshot: &'a Snapshot,
    reference: &SymbolReference,
) -> Option<(EditorModule<'a>, &'a Source, NodeId, bool)> {
    let mut parts = reference.export.as_deref()?.split("::");
    let class = parts.next()?;
    let mode = parts.next()?;
    let name = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if mode == "variant" {
        return enumerations::definition(snapshot, &reference.module, class, name);
    }
    if !matches!(mode, "instance" | "static") {
        return None;
    }
    let (module, source, class) =
        source_class(snapshot, &format!("{}::{class}", reference.module))?;
    let instance = mode == "instance";
    let node = class_members_from(module, class, instance)
        .into_iter()
        .find_map(|(token, node)| (module.hir().text(token.span) == name).then_some(node))?;
    Some((module, source, node, instance))
}
fn external_docs(symbol: &ExternalSymbol, snapshot: &Snapshot, host: &HostIndex) -> Option<String> {
    let reference = symbol.reference.as_deref()?;
    if let Some((module, source, node, _)) = source_member_reference(snapshot, reference) {
        return source_docs(source, module.hir().node(node).span);
    }
    if let Some((module, source, id)) = source_symbol(snapshot, reference) {
        return source_docs(source, module.symbols()[id.0 as usize].declaration);
    }
    host.declaration(symbol)
        .map(|declaration| declaration.markdown.clone())
}
// Derived declarations replace inherited names; static and instance sets differ.
fn class_members(module: EditorModule<'_>, ty: TypeId) -> Vec<(HirToken, NodeId)> {
    let (class, instance) = match module.types()[ty.0 as usize] {
        Type::Class(class) => (class, false),
        Type::Instance(class) => (class, true),
        _ => return Vec::new(),
    };
    class_members_from(module, class, instance)
}
fn class_members_from(
    module: EditorModule<'_>,
    class: NodeId,
    instance: bool,
) -> Vec<(HirToken, NodeId)> {
    let mut class = Some(class);
    let mut result = Vec::new();
    let mut names = BTreeSet::new();
    let mut seen = Vec::new();
    while let Some(current) = class {
        if seen.contains(&current) {
            break;
        }
        seen.push(current);
        for (name, node) in declared_class_members(module, current, instance) {
            if names.insert(module.hir().text(name.span)) {
                result.push((name, node));
            }
        }
        class = match module.hir().node(current).form {
            Form::Class {
                base: Some(base), ..
            } => match module.types()[module.facts()[base.0 as usize].ty.0 as usize] {
                Type::Class(base) => Some(base),
                _ => None,
            },
            _ => None,
        };
    }
    result
}
fn source_member(module: EditorModule<'_>, object: NodeId, key: HirToken) -> Option<NodeId> {
    class_members(module, module.facts()[object.0 as usize].ty)
        .into_iter()
        .find_map(|(name, node)| {
            (module.hir().text(name.span) == module.hir().text(key.span)).then_some(node)
        })
}
fn class_completion<'a>(
    snapshot: &'a Snapshot,
    module: EditorModule<'a>,
    source: &'a Source,
    class: NodeId,
    instance: bool,
) -> Vec<CompletionItem> {
    let mut result = Vec::new();
    let mut names = BTreeSet::new();
    for parent in class_ancestors(
        snapshot,
        ClassSource {
            module,
            source,
            class,
        },
    ) {
        let module = parent.module;
        for (name, node) in declared_class_members(module, parent.class, instance) {
            let text = module.hir().text(name.span);
            if !names.insert(text) {
                continue;
            }
            let facts = &module.facts()[node.0 as usize];
            let signature = (module.hir().node(node).kind == HirKind::Function)
                .then_some(facts.function)
                .flatten()
                .map(|function| {
                    function_signature(
                        module,
                        parent.source,
                        function,
                        text,
                        module.hir().node(node).span,
                        instance,
                    )
                });
            let (detail, docs) = match signature {
                Some(signature) => (signature.label(), signature.markdown),
                None => (
                    type_label(module, facts.ty),
                    source_docs(parent.source, module.hir().node(node).span),
                ),
            };
            result.push(CompletionItem {
                label: text.into(),
                kind: Some(if module.hir().node(node).kind == HirKind::Function {
                    CompletionItemKind::METHOD
                } else {
                    CompletionItemKind::FIELD
                }),
                detail: Some(detail),
                documentation: docs.map(Documentation::String),
                ..Default::default()
            });
        }
    }
    result
}

enum Target<'a> {
    Symbol {
        id: SymbolId,
        ty: Option<TypeId>,
        node: NodeId,
    },
    External(&'a ExternalSymbol),
    Member {
        node: NodeId,
        key: HirToken,
        ty: TypeId,
    },
}
fn target_at(module: EditorModule<'_>, offset: usize) -> Option<(Target<'_>, TextRange)> {
    let hir = module.hir();
    let range = hir.elements.iter().find_map(|element| match element {
        HirElement::Token(token) if token.kind == K::Ident && contains(token.span, offset) => {
            Some(token.span)
        }
        _ => None,
    })?;
    let node = hir
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.span.contains_range(range))
        .min_by_key(|(_, node)| u32::from(node.span.len()))
        .map(|(index, _)| NodeId(index as u32))?;
    let mut next = Some(node);
    while let Some(node) = next {
        next = hir.node(node).parent;
        let selected = match hir.node(node).form {
            Form::Name { name } | Form::Parameter { name, .. } | Form::Catch { name, .. } => {
                name.span == range
            }
            Form::TypeAlias { name, .. } => name.span == range,
            Form::EnumCase { variant, .. } => variant.span == range,
            Form::Function { name, .. } | Form::Class { name, .. } => {
                name.is_some_and(|name| name.span == range)
            }
            _ if matches!(hir.node(node).kind, HirKind::Enum | HirKind::EnumVariant) => hir
                .tokens(node)
                .any(|token| token.kind == K::Ident && token.span == range),
            Form::Member { key, .. } => key.span == range,
            Form::Field {
                key: FieldKey::Name(key),
                ..
            } => key.span == range,
            Form::ImportPath {
                alias,
                group: None,
                wildcard: false,
            } => {
                let imported = hir
                    .tokens(node)
                    .take_while(|token| token.kind != K::As)
                    .filter(|token| token.kind == K::Ident)
                    .last();
                imported.is_some_and(|token| token.span == range)
                    || alias.is_some_and(|token| token.span == range)
            }
            Form::TypeName => {
                let mut tokens = hir.tokens(node).filter(|token| token.kind == K::Ident);
                let first = tokens.next();
                let last = tokens.last().or(first);
                if first.is_some_and(|token| token.span == range)
                    && first.map(|token| token.span) != last.map(|token| token.span)
                    && let Some(symbol) = module.facts()[node.0 as usize].symbol
                {
                    return Some((
                        external(module, None, Some(symbol)).map_or(
                            Target::Symbol {
                                id: symbol,
                                ty: None,
                                node,
                            },
                            Target::External,
                        ),
                        range,
                    ));
                }
                last.is_some_and(|token| token.span == range)
            }
            _ => false,
        };
        if !selected {
            continue;
        }
        let facts = &module.facts()[node.0 as usize];
        let symbol = facts.symbol.or_else(|| {
            module
                .symbols()
                .iter()
                .enumerate()
                .find(|(_, symbol)| {
                    symbol.declaration == range
                        || (hir.node(node).kind == HirKind::ImportPath
                            && symbol.declaration == hir.node(node).span)
                })
                .map(|(index, _)| SymbolId(index as u32))
        });
        if let Some(external) = external(module, Some(node), symbol)
            && !(matches!(
                external.intrinsic,
                Some(Intrinsic::TypeAlias | Intrinsic::EnumType)
            ) && symbol.is_some_and(|id| {
                !matches!(
                    module.symbols()[id.0 as usize].kind,
                    SymbolKind::Import | SymbolKind::Host
                )
            }))
        {
            return Some((Target::External(external), range));
        }
        if module.source_types().definition(node).is_some() {
            let key = match hir.node(node).form {
                Form::Member { key, .. }
                | Form::Field {
                    key: FieldKey::Name(key),
                    ..
                } => key,
                _ => continue,
            };
            return Some((
                Target::Member {
                    node,
                    key,
                    ty: facts.ty,
                },
                range,
            ));
        }
        if hir.node(node).kind == HirKind::EnumVariant
            && let Some(key) = hir
                .tokens(node)
                .find(|token| token.kind == K::Ident && token.span == range)
        {
            return Some((
                Target::Member {
                    node,
                    key,
                    ty: facts.ty,
                },
                range,
            ));
        }
        if let Form::Member { object, key, .. } = hir.node(node).form
            && key.span == range
            && let Some(declaration) = source_member(module, object, key)
        {
            return Some((
                Target::Member {
                    node: declaration,
                    key,
                    ty: facts.ty,
                },
                key.span,
            ));
        }
        if let Some(symbol) = symbol {
            return Some((
                Target::Symbol {
                    id: symbol,
                    ty: matches!(hir.node(node).form, Form::Name { .. }).then_some(facts.ty),
                    node,
                },
                range,
            ));
        }
    }
    None
}
fn member_base(snapshot: &Snapshot, module: EditorModule<'_>, offset: usize) -> Option<NodeId> {
    let mut token = snapshot
        .source()
        .parsed
        .syntax()
        .token_at_offset(TextSize::from(offset as u32))
        .left_biased()?;
    while token.kind().is_trivia() {
        token = token.prev_token()?;
    }
    let member = token.parent_ancestors().find(|node| {
        node.kind() == K::MemberExpr
            || (node.kind() == K::EnumPattern
                && node
                    .children()
                    .find(|child| child.kind() == K::ObjectPattern)
                    .is_none_or(|payload| {
                        u32::from(payload.text_range().start()) as usize > offset
                    }))
    })?;
    let base = member.children().next()?;
    module
        .hir()
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| {
            node.span == base.text_range() || base.text_range().contains_range(node.span)
        })
        .max_by_key(|(_, node)| u32::from(node.span.len()))
        .map(|(id, _)| NodeId(id as u32))
}
fn completion(
    symbol: &ExternalSymbol,
    name: &str,
    snapshot: &Snapshot,
    host: &HostIndex,
) -> CompletionItem {
    let signature = external_signature(symbol, snapshot, host, hint_label);
    let detail = external_label(symbol, name, snapshot, host, signature.as_ref());
    let docs = match signature {
        Some(signature) => signature.markdown,
        None => external_docs(symbol, snapshot, host),
    };
    CompletionItem {
        label: name.into(),
        kind: Some(external_kind(symbol, snapshot)),
        detail: Some(detail),
        documentation: docs.filter(|docs| !docs.is_empty()).map(|value| {
            Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            })
        }),
        ..Default::default()
    }
}
fn local_label(module: EditorModule<'_>, source: &Source, id: SymbolId) -> String {
    let symbol = &module.symbols()[id.0 as usize];
    let name = module.hir().name(symbol.name);
    if external(module, None, Some(id))
        .is_some_and(|binding| binding.intrinsic == Some(Intrinsic::TypeAlias))
    {
        return format!("type {name} = {}", type_label(module, symbol.ty));
    }
    if symbol.kind == SymbolKind::Class {
        let declaration = if matches!(module.types()[symbol.ty.0 as usize], Type::Enum(..)) {
            "enum"
        } else {
            "class"
        };
        return format!("{declaration} {name}");
    }
    local_signature(module, source, id).map_or_else(
        || {
            format!(
                "{} {name}: {}",
                if symbol.mutable { "let mut" } else { "let" },
                type_label(module, symbol.ty)
            )
        },
        |signature| signature.label(),
    )
}
fn symbol_kind(kind: SymbolKind) -> CompletionItemKind {
    match kind {
        SymbolKind::Function => CompletionItemKind::FUNCTION,
        SymbolKind::Class => CompletionItemKind::CLASS,
        _ => CompletionItemKind::VARIABLE,
    }
}
fn external_kind(symbol: &ExternalSymbol, snapshot: &Snapshot) -> CompletionItemKind {
    match symbol.intrinsic {
        Some(Intrinsic::EnumType) => return CompletionItemKind::ENUM,
        Some(Intrinsic::EnumCase) => return CompletionItemKind::ENUM_MEMBER,
        Some(Intrinsic::TypeAlias) => return CompletionItemKind::TYPE_PARAMETER,
        _ => (),
    }
    if symbol.namespace.is_some()
        && symbol.signature.is_none()
        && symbol.class.is_none()
        && !symbol.type_only
    {
        return CompletionItemKind::MODULE;
    }
    if let Some((module, _, id)) = symbol
        .reference
        .as_deref()
        .and_then(|reference| source_symbol(snapshot, reference))
    {
        return symbol_kind(module.symbols()[id.0 as usize].kind);
    }
    if symbol.class.is_some() || symbol.type_only {
        return CompletionItemKind::CLASS;
    }
    if symbol.signature.is_some() {
        CompletionItemKind::FUNCTION
    } else {
        CompletionItemKind::PROPERTY
    }
}
fn external_label(
    symbol: &ExternalSymbol,
    name: &str,
    snapshot: &Snapshot,
    host: &HostIndex,
    signature: Option<&Signature>,
) -> String {
    if symbol.intrinsic == Some(Intrinsic::EnumType) {
        return format!("enum {name}");
    }
    if let Some(namespace) = &symbol.namespace
        && symbol.signature.is_none()
        && symbol.class.is_none()
        && !symbol.type_only
    {
        let alias = if namespace.module.rsplit("::").next() == Some(name) {
            String::new()
        } else {
            format!(" as {name}")
        };
        return format!("use {}{alias}", namespace.module);
    }
    if let Some((module, source, id)) = symbol
        .reference
        .as_deref()
        .and_then(|reference| source_symbol(snapshot, reference))
    {
        if module.symbols()[id.0 as usize].kind != SymbolKind::Class
            && let Some(signature) = signature
        {
            return signature.label();
        }
        return local_label(module, source, id);
    }
    if symbol.intrinsic == Some(Intrinsic::TypeAlias) {
        return format!("type {name}");
    }
    if symbol.class.is_some() || symbol.type_only {
        return format!("class {}", symbol.name);
    }
    signature.map_or_else(|| property_label(symbol, host), Signature::label)
}
fn source_completion(
    module: EditorModule<'_>,
    source: &Source,
    id: SymbolId,
    snapshot: &Snapshot,
    host: &HostIndex,
) -> CompletionItem {
    let symbol = &module.symbols()[id.0 as usize];
    let name = module.hir().name(symbol.name);
    if let Some(external) = external(module, None, Some(id)) {
        let mut item = completion(external, name, snapshot, host);
        if !matches!(symbol.kind, SymbolKind::Import | SymbolKind::Host)
            && !matches!(
                external.intrinsic,
                Some(Intrinsic::EnumType | Intrinsic::TypeAlias)
            )
        {
            item.kind = Some(symbol_kind(symbol.kind));
        }
        if external.intrinsic == Some(Intrinsic::TypeAlias)
            && !matches!(symbol.kind, SymbolKind::Import | SymbolKind::Host)
        {
            item.detail = Some(local_label(module, source, id));
            if item.documentation.is_none() {
                item.documentation = source_docs(source, symbol.declaration)
                    .map(Documentation::String);
            }
        }
        return item;
    }
    let (detail, docs) = match local_signature(module, source, id) {
        Some(signature) => (signature.label(), signature.markdown),
        None => {
            let detail = if symbol.kind == SymbolKind::Class {
                local_label(module, source, id)
            } else {
                type_label(module, symbol.ty)
            };
            (detail, source_docs(source, symbol.declaration))
        }
    };
    CompletionItem {
        label: name.into(),
        kind: Some(
            if matches!(module.types()[symbol.ty.0 as usize], Type::Callable(..)) {
                CompletionItemKind::FUNCTION
            } else {
                symbol_kind(symbol.kind)
            },
        ),
        detail: Some(detail),
        documentation: docs.map(Documentation::String),
        ..Default::default()
    }
}
mod hover;
use hover::{
    external_hover, hover_type, hover_type_aliases, property_group_summary, property_label,
    summarized_properties,
};

fn completion_token(source: &Source, offset: usize) -> Option<aside_compiler::SyntaxToken> {
    source
        .parsed
        .syntax()
        .token_at_offset(TextSize::from(offset as u32))
        .left_biased()
}
fn previous_completion_token(
    source: &Source,
    offset: usize,
) -> Option<aside_compiler::SyntaxToken> {
    let mut token = completion_token(source, offset)?;
    if (token.kind() == K::Ident || K::KEYWORDS.iter().any(|(kind, _)| *kind == token.kind()))
        && offset > u32::from(token.text_range().start()) as usize
    {
        token = token.prev_token()?;
    }
    while token.kind().is_trivia() {
        token = token.prev_token()?;
    }
    Some(token)
}
fn completion_in_text(source: &Source, offset: usize) -> bool {
    completion_token(source, offset).is_some_and(|token| match token.kind() {
        K::LineComment | K::StringText => offset > u32::from(token.text_range().start()) as usize,
        K::BlockComment => {
            offset > u32::from(token.text_range().start()) as usize
                && ((offset < u32::from(token.text_range().end()) as usize)
                    || !token.text().ends_with("*/"))
        }
        K::StringStart => true,
        K::StringEnd => offset < u32::from(token.text_range().end()) as usize,
        _ => false,
    })
}
enum ImportCompletion {
    Path(Vec<String>),
    Alias,
    Complete,
}
fn import_context(source: &Source, offset: usize) -> Option<ImportCompletion> {
    let mut token = completion_token(source, offset)?;
    while token.kind().is_trivia() {
        token = token.prev_token()?;
    }
    if token.kind() == K::Semi {
        return None;
    }
    let ancestors: Vec<_> = token.parent_ancestors().collect();
    if !ancestors.iter().any(|node| node.kind() == K::UseDecl) {
        return None;
    }
    if token.kind() == K::Ident && (u32::from(token.text_range().end()) as usize) < offset {
        return Some(
            if ancestors
                .iter()
                .filter(|node| node.kind() == K::UsePath)
                .any(|node| {
                    node.children_with_tokens()
                        .any(|element| element.kind() == K::As)
                })
            {
                ImportCompletion::Alias
            } else {
                ImportCompletion::Complete
            },
        );
    }
    if matches!(token.kind(), K::Star | K::RBrace) {
        return Some(ImportCompletion::Alias);
    }
    let mut prefix = Vec::new();
    for path in ancestors
        .iter()
        .rev()
        .filter(|node| node.kind() == K::UsePath)
    {
        for element in path.children_with_tokens() {
            let Some(part) = element.into_token() else {
                continue;
            };
            if u32::from(part.text_range().start()) as usize >= offset {
                break;
            }
            if part.kind() == K::As {
                return Some(ImportCompletion::Alias);
            }
            if part.kind() == K::Ident && (u32::from(part.text_range().end()) as usize) < offset {
                prefix.push(part.text().to_owned());
            }
        }
    }
    Some(ImportCompletion::Path(prefix))
}
mod keywords;
use keywords::keyword_completions;

mod completion;
use completion::type_completion_context;
mod enumerations;
mod navigation;
