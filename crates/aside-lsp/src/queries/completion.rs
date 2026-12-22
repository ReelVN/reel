//! Contextual code completion.
use super::*;
use crate::workspace::uri_path;

pub(super) fn argument_offset(source: &Source, offset: usize) -> usize {
    let Some(colon) = previous_completion_token(source, offset).filter(|token| {
        token.kind() == K::Colon
            && token
                .parent()
                .is_some_and(|node| node.kind() == K::NamedArg)
    }) else {
        return offset;
    };
    let end = u32::from(colon.text_range().end()) as usize;
    if end <= offset
        && source.text.as_bytes()[end..offset]
            .iter()
            .all(u8::is_ascii_whitespace)
    {
        // Recovery can leave trivia outside an incomplete inner call's span.
        return u32::from(colon.text_range().start()) as usize;
    }
    offset
}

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
    signature: &Signature,
    active: usize,
    replacement: Option<Range>,
) -> impl Iterator<Item = CompletionItem> + '_ {
    signature
        .literal_parameters
        .iter()
        .find(|(index, _)| *index == active)
        .into_iter()
        .flat_map(|(_, values)| values)
        .map(move |value| CompletionItem {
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

fn quoted_argument_range(
    module: EditorModule<'_>,
    arguments: NodeId,
    offset: usize,
) -> Option<TextRange> {
    module.hir().children(arguments).find_map(|arg| {
        let Form::Argument { value, .. } = module.hir().node(arg).form else {
            return None;
        };
        let literal = module.hir().node(value);
        (literal.kind == HirKind::String
            && contains(literal.span, offset)
            && module.hir().children(value).next().is_none())
        .then_some(literal.span)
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
                && let Some((callee, Some(arguments))) = call_at(module, offset)
                && let Some(span) = quoted_argument_range(module, arguments, offset)
                && let Some(signature) =
                    signature_for(&snapshot, module, source, &self.host, callee)
            {
                let active = active_parameter(module, Some(arguments), offset, &signature);
                let range = source.lines.range(&source.text, span, encoding);
                return Ok(literal_argument_items(&signature, active, Some(range)).collect());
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
            for name in self.host.modules.modules.keys().map(String::as_str).chain(
                snapshot
                    .project
                    .modules()
                    .map(|module| module.canonical_path()),
            ) {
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
            if let Some(interface) = self.host.modules.modules.get(&path) {
                for symbol in &interface.exports {
                    items.insert(
                        symbol.name.clone(),
                        completion(symbol, &snapshot, &self.host),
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
                        .into_iter()
                        .filter(|item| {
                            matches!(
                                item.kind,
                                Some(CompletionItemKind::CLASS | CompletionItemKind::MODULE)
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
                    .map(|member| completion(&member.symbol, &snapshot, &self.host))
                    .collect());
            }
            if let Some(name) = named_type(module, module.facts()[base.0 as usize].ty)
                && let Some(members) = self.host.types.get(name)
            {
                return Ok(members
                    .values()
                    .map(|member| {
                        let mut item = completion(&member.symbol, &snapshot, &self.host);
                        if member.symbol.signature.is_some() {
                            item.kind = Some(CompletionItemKind::METHOD);
                        }
                        item
                    })
                    .collect());
            }
            if let Some(name) = named_type(module, module.facts()[base.0 as usize].ty)
                && let Some((module, source, class)) = source_class(&snapshot, name)
            {
                return Ok(class_completion(&snapshot, module, source, class, true));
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
            {
                if let Some(interface) = self.host.modules.modules.get(&namespace.module) {
                    return Ok(interface
                        .exports
                        .iter()
                        .map(|symbol| completion(symbol, &snapshot, &self.host))
                        .collect());
                }
                if let Some(module) = snapshot.project.module(&namespace.module) {
                    return Ok(module
                        .exports()
                        .iter()
                        .map(|&id| {
                            source_completion(
                                module,
                                &snapshot.sources[module.canonical_path()],
                                id,
                                &snapshot,
                                &self.host,
                            )
                        })
                        .collect());
                }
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
                        let mut item = completion(&member.symbol, &snapshot, &self.host);
                        item.kind = Some(CompletionItemKind::METHOD);
                        (item.label.clone(), item)
                    })
                    .collect();
                if group.receiver == TypeHint::Table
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
            {
                if let Some(members) = self.host.types.get(name) {
                    return Ok(members
                        .values()
                        .map(|member| {
                            let mut item = completion(&member.symbol, &snapshot, &self.host);
                            if member.symbol.signature.is_some() {
                                item.kind = Some(CompletionItemKind::METHOD);
                            }
                            item
                        })
                        .collect());
                }
                if let Some((module, source, class)) = source_class(&snapshot, name) {
                    return Ok(class_completion(&snapshot, module, source, class, true));
                }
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
        let call_offset = argument_offset(source, offset);
        if let Some((callee, arguments)) = call_at(module, call_offset)
            && let Some(signature) = signature_for(&snapshot, module, source, &self.host, callee)
        {
            if !signature.literal_parameters.is_empty() {
                let active = active_parameter(module, arguments, call_offset, &signature);
                items.extend(literal_argument_items(&signature, active, None));
            }
            let mut supplied = BTreeSet::new();
            let mut positional = 0;
            for arg in arguments
                .into_iter()
                .flat_map(|args| module.hir().children(args))
            {
                match module.hir().node(arg).form {
                    Form::Argument {
                        name: Some(name), ..
                    } => {
                        supplied.insert(module.hir().text(name.span).to_owned());
                    }
                    Form::Argument { name: None, value }
                        if module.hir().node(value).kind == HirKind::Name
                            && contains(module.hir().node(value).span, offset) => {}
                    Form::Argument { name: None, .. } => {
                        if let Some((name, _)) = signature.parameters.get(positional) {
                            supplied.insert(name.clone());
                        }
                        positional += 1;
                    }
                    _ => {}
                }
            }
            if positional < signature.positional_prefix {
                return Ok(items);
            }
            items.extend(
                signature
                    .parameters
                    .into_iter()
                    .skip(signature.positional_prefix)
                    .filter(|(name, label)| {
                        !name.is_empty() && !supplied.contains(name) && !label.starts_with("...")
                    })
                    .map(|(name, label)| CompletionItem {
                        label: format!("{name}:"),
                        kind: Some(CompletionItemKind::FIELD),
                        detail: Some(label),
                        insert_text: Some(format!("{name}: ")),
                        sort_text: Some(format!("0{name}")),
                        documentation: signature.parameter_documentation.get(&name).map(|doc| {
                            Documentation::MarkupContent(MarkupContent {
                                kind: MarkupKind::Markdown,
                                value: doc.to_string(),
                            })
                        }),
                        ..Default::default()
                    }),
            );
        }
        Ok(items)
    }
}
