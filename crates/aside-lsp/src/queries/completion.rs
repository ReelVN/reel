//! Contextual code completion.
use super::*;
use crate::workspace::uri_path;

pub(super) fn type_completion_context(source: &Source, offset: usize) -> bool {
    let Some(mut token) = completion_token(source, offset) else {
        return false;
    };
    if token.parent_ancestors().any(|node| {
        matches!(
            node.kind(),
            K::TypeName
                | K::RecordFieldType
                | K::TupleType
                | K::UnionType
                | K::FunctionType
                | K::GroupType
        )
    }) {
        return true;
    }
    while token.kind().is_trivia() {
        let Some(previous) = token.prev_token() else {
            return false;
        };
        token = previous;
    }
    token.kind() == K::Arrow
        || token.parent().is_some_and(|node| {
            matches!(
                (token.kind(), node.kind()),
                (K::Eq, K::TypeAliasDecl)
                    | (
                        K::Colon,
                        K::LetDecl | K::Param | K::ClassDecl | K::RecordFieldType
                    )
            )
        })
}

fn literal_argument_items(
    choices: &[String],
    replacement: Option<Range>,
) -> impl Iterator<Item = CompletionItem> + '_ {
    choices.iter().map(move |value| CompletionItem {
        label: value.clone(),
        kind: Some(CompletionItemKind::VALUE),
        sort_text: Some(format!("0{value}")),
        text_edit: replacement.map(|range| {
            CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: value.clone(),
            })
        }),
        ..Default::default()
    })
}

fn named_instance_completions(
    snapshot: &Snapshot,
    host: &HostIndex,
    name: &str,
) -> Option<Vec<CompletionItem>> {
    if let Some(ty) = host.environment.named_type(name) {
        return Some(
            ty.members
                .iter()
                .map(|member| {
                    let mut item = completion(&member.symbol, &member.symbol.name, snapshot, host);
                    if member.symbol.signature.is_some() {
                        item.kind = Some(CompletionItemKind::METHOD);
                    }
                    item
                })
                .collect(),
        );
    }
    let (module, source, class) = source_class(snapshot, name)?;
    Some(class_completion(snapshot, module, source, class, true))
}

fn namespace_completions(
    snapshot: &Snapshot,
    host: &HostIndex,
    path: &str,
) -> Option<Vec<CompletionItem>> {
    if let Some(interface) = host.environment.modules().get(path) {
        return Some(
            interface
                .exports
                .iter()
                .map(|symbol| completion(symbol, &symbol.name, snapshot, host))
                .collect(),
        );
    }
    snapshot
        .project
        .module(path)
        .zip(snapshot.sources.get(path))
        .map(|(module, source)| {
            module
                .exports()
                .iter()
                .map(|&id| source_completion(module, source, id, snapshot, host))
                .collect()
        })
}

impl Workspace {
    pub fn complete(
        &mut self,
        uri: &Uri,
        position: Position,
        encoding: Encoding,
    ) -> Result<Vec<CompletionItem>, String> {
        let snapshot = self.snapshot(uri)?;
        let source = snapshot.source();
        let offset = source
            .lines
            .offset(&source.text, position, encoding)
            .ok_or("invalid completion position")?;
        if completion_in_text(source, offset) {
            if !completion_token(source, offset).is_some_and(|token| {
                matches!(token.kind(), K::StringStart | K::StringText | K::StringEnd)
            }) {
                return Ok(Vec::new());
            }
            if let Some(complete) = &self.source_completion
                && let Some(module) = snapshot.module()
                && let Some(path) = uri_path(&source.uri)
                && let Some((span, values)) = complete(module, &path, offset)
            {
                let range = source.lines.range(&source.text, span, encoding);
                return Ok(values
                    .into_iter()
                    .map(|label| CompletionItem {
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: format!("{label:?}"),
                        })),
                        label,
                        kind: Some(CompletionItemKind::VALUE),
                        ..Default::default()
                    })
                    .collect());
            }
            if let Some(module) = snapshot.module()
                && let Some(call) = call_at(&snapshot, module, source, &self.host, offset)
                && let Some(span) = call.quoted
            {
                let range = source.lines.range(&source.text, span, encoding);
                return Ok(literal_argument_items(call.choices(), Some(range)).collect());
            }
            return Ok(Vec::new());
        }
        if let Some(region) = snapshot
            .source_features(&snapshot.entry)
            .into_iter()
            .flat_map(|features| &features.completions)
            .filter(|region| contains(region.range, offset))
            .min_by_key(|region| u32::from(region.range.len()))
        {
            return Ok(region.items.to_vec());
        }
        if let Some(context) = import_context(source, offset) {
            let prefix = match context {
                ImportCompletion::Path(prefix) => prefix,
                ImportCompletion::Alias => return Ok(Vec::new()),
                ImportCompletion::Complete => {
                    return Ok(vec![CompletionItem {
                        label: "as".into(),
                        kind: Some(CompletionItemKind::KEYWORD),
                        ..Default::default()
                    }]);
                }
            };
            let prefix_refs: Vec<_> = prefix.iter().map(String::as_str).collect();
            let path = prefix.join("::");
            let source_path = self.canonical_source_import(uri, &path);
            let source_path = source_path.as_deref().unwrap_or(&path);
            let mut items = std::collections::BTreeMap::new();
            for name in self.import_modules(uri, &prefix_refs) {
                items.insert(
                    name.clone(),
                    CompletionItem {
                        label: name,
                        kind: Some(CompletionItemKind::MODULE),
                        ..Default::default()
                    },
                );
            }
            for name in self
                .host
                .environment
                .modules()
                .keys()
                .map(String::as_str)
                .chain(
                    snapshot
                        .project
                        .modules()
                        .map(|module| module.canonical_path()),
                )
            {
                let suffix = if path.is_empty() {
                    Some(name)
                } else {
                    name.strip_prefix(&format!("{path}::"))
                };
                if let Some(name) = suffix
                    .and_then(|suffix| suffix.split("::").next())
                    .filter(|name| !name.is_empty())
                {
                    items.entry(name.into()).or_insert_with(|| CompletionItem {
                        label: name.into(),
                        kind: Some(CompletionItemKind::MODULE),
                        ..Default::default()
                    });
                }
            }
            if let Some(interface) = self.host.environment.modules().get(&path) {
                for symbol in &interface.exports {
                    items.insert(
                        symbol.name.clone(),
                        completion(symbol, &symbol.name, &snapshot, &self.host),
                    );
                }
            }
            if let Some(module) = snapshot.project.module(source_path)
                && let Some(source) = snapshot.sources.get(source_path)
            {
                for &id in module.exports() {
                    let item = source_completion(module, source, id, &snapshot, &self.host);
                    items.insert(item.label.clone(), item);
                }
            }
            return Ok(items.into_values().collect());
        }
        let keywords = keyword_completions(source, offset);
        if previous_completion_token(source, offset).is_some_and(|token| {
            matches!(
                token.kind(),
                K::Let
                    | K::Mut
                    | K::Fn
                    | K::Class
                    | K::Enum
                    | K::As
                    | K::Pub
                    | K::Static
                    | K::Async
                    | K::Gen
            )
        }) && !type_completion_context(source, offset)
        {
            return Ok(keywords);
        }
        let Some(module) = snapshot.module() else {
            return Ok(keywords);
        };
        if type_completion_context(source, offset) {
            if let Some(node) = completion_token(source, offset).and_then(|token| {
                token
                    .parent_ancestors()
                    .find(|node| node.kind() == K::TypeName)
            }) {
                let parts: Vec<_> = node
                    .children_with_tokens()
                    .filter_map(|element| element.into_token())
                    .filter(|token| {
                        token.kind() == K::Ident
                            && (u32::from(token.text_range().end()) as usize) < offset
                    })
                    .collect();
                if let Some(first) = parts.first()
                    && let Some(namespace) = visible(module, offset).into_iter().find_map(|id| {
                        let symbol = &module.symbols()[id.0 as usize];
                        (module.hir().name(symbol.name) == first.text())
                            .then(|| {
                                external(module, None, Some(id))
                                    .and_then(|symbol| symbol.namespace.as_ref())
                            })
                            .flatten()
                    })
                {
                    let mut path = namespace.module.clone();
                    for part in parts.iter().skip(1) {
                        path.push_str("::");
                        path.push_str(part.text());
                    }
                    return Ok(namespace_completions(&snapshot, &self.host, &path)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|item| {
                            matches!(
                                item.kind,
                                Some(
                                    CompletionItemKind::CLASS
                                        | CompletionItemKind::ENUM
                                        | CompletionItemKind::TYPE_PARAMETER
                                        | CompletionItemKind::MODULE
                                )
                            )
                        })
                        .collect());
                }
            }
            let mut items: std::collections::BTreeMap<_, _> = BUILTIN_TYPE_NAMES
                .iter()
                .map(|name| {
                    (
                        (*name).to_owned(),
                        CompletionItem {
                            label: (*name).into(),
                            kind: Some(CompletionItemKind::TYPE_PARAMETER),
                            ..Default::default()
                        },
                    )
                })
                .collect();
            for id in visible(module, offset) {
                let item = source_completion(module, source, id, &snapshot, &self.host);
                if matches!(
                    item.kind,
                    Some(
                        CompletionItemKind::CLASS
                            | CompletionItemKind::ENUM
                            | CompletionItemKind::TYPE_PARAMETER
                            | CompletionItemKind::MODULE
                    )
                ) {
                    items.insert(item.label.clone(), item);
                }
            }
            for item in keywords {
                items.entry(item.label.clone()).or_insert(item);
            }
            return Ok(items.into_values().collect());
        }
        if let Some(base) = member_base(&snapshot, module, offset) {
            if let Some(fields) = aside_compiler::hir::record_fields(
                module.types(),
                module.facts()[base.0 as usize].ty,
            ) {
                return Ok(fields
                    .iter()
                    .map(|&(name, ty)| CompletionItem {
                        label: module.hir().name(name).into(),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(match module.types()[ty.0 as usize] {
                            aside_compiler::hir::Type::OptionalField(inner) => {
                                format!("{} | null", type_label(module, inner))
                            }
                            _ => type_label(module, ty),
                        }),
                        ..Default::default()
                    })
                    .collect());
            }
            if let Some(ext) =
                external(module, Some(base), module.facts()[base.0 as usize].symbol)
                && ext.intrinsic == Some(Intrinsic::EnumType)
                && let Some(class) = ext.class.as_ref()
            {
                return Ok(class
                    .static_members
                    .iter()
                    .map(|member| {
                        completion(&member.symbol, &member.symbol.name, &snapshot, &self.host)
                    })
                    .collect());
            }
            if let Some(class) =
                external(module, Some(base), module.facts()[base.0 as usize].symbol)
                    .and_then(|symbol| symbol.class.as_ref())
            {
                if let Some(name) = named_type(module, module.facts()[base.0 as usize].ty)
                    && let Some((module, source, class)) = source_class(&snapshot, name)
                {
                    return Ok(class_completion(&snapshot, module, source, class, false));
                }
                return Ok(class
                    .static_members
                    .iter()
                    .map(|member| {
                        completion(&member.symbol, &member.symbol.name, &snapshot, &self.host)
                    })
                    .collect());
            }
            if let Some(name) = named_type(module, module.facts()[base.0 as usize].ty)
                && let Some(items) = named_instance_completions(&snapshot, &self.host, name)
            {
                return Ok(items);
            }
            let ty = module.facts()[base.0 as usize].ty;
            if matches!(
                module.types()[ty.0 as usize],
                Type::Class(_) | Type::Instance(_)
            ) {
                let (class, instance) = match module.types()[ty.0 as usize] {
                    Type::Class(class) => (class, false),
                    Type::Instance(class) => (class, true),
                    _ => unreachable!(),
                };
                return Ok(class_completion(&snapshot, module, source, class, instance));
            }
            if let Some(namespace) =
                external(module, Some(base), module.facts()[base.0 as usize].symbol)
                    .and_then(|symbol| symbol.namespace.as_ref())
                && let Some(items) = namespace_completions(&snapshot, &self.host, &namespace.module)
            {
                return Ok(items);
            }
            let inferred = module.source_types().value(base);
            if let Some(group) = builtin_members(
                module.hir(),
                module.types(),
                module.facts()[base.0 as usize].ty,
            )
            .or_else(|| inferred.and_then(|info| builtin_catalog().completion_members(&info.ty)))
            {
                let mut items: std::collections::BTreeMap<_, _> = group
                    .members
                    .iter()
                    .map(|member| {
                        let mut item =
                            completion(&member.symbol, &member.symbol.name, &snapshot, &self.host);
                        item.kind = Some(CompletionItemKind::METHOD);
                        (item.label.clone(), item)
                    })
                    .collect();
                if group.receiver == TypeHint::Dict
                    && let Some(SourceShape::Record(fields)) =
                        inferred.and_then(|info| info.shape.as_ref())
                {
                    for field in fields {
                        items.insert(
                            field.name.clone(),
                            CompletionItem {
                                label: field.name.clone(),
                                kind: Some(CompletionItemKind::FIELD),
                                detail: Some(field.value.ty.to_string()),
                                ..Default::default()
                            },
                        );
                    }
                }
                return Ok(items.into_values().collect());
            }
            if let Some(info) = inferred
                && let TypeHint::Named(name) = &info.ty
                && let Some(items) = named_instance_completions(&snapshot, &self.host, name)
            {
                return Ok(items);
            }
        }
        let mut items: Vec<_> = visible(module, offset)
            .into_iter()
            .filter(|&id| {
                external(module, None, Some(id))
                    .is_none_or(|symbol| symbol.intrinsic != Some(Intrinsic::TypeAlias))
            })
            .map(|id| source_completion(module, source, id, &snapshot, &self.host))
            .collect();
        items.extend(keywords);
        if let Some(call) = call_at(&snapshot, module, source, &self.host, offset) {
            items.extend(literal_argument_items(call.choices(), None));
            items.extend(
                call.remaining_named()
                    .map(|(name, parameter)| CompletionItem {
                        label: format!("{name}:"),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(parameter.label()),
                        insert_text: Some(format!("{name}: ")),
                        sort_text: Some(format!("0{name}")),
                        documentation: parameter.documentation.as_deref().map(|doc| {
                            Documentation::MarkupContent(MarkupContent {
                                kind: MarkupKind::Markdown,
                                value: doc.to_owned(),
                            })
                        }),
                        ..Default::default()
                    }),
            );
        }
        Ok(items)
    }
}
