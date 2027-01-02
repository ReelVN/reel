//! Quick-fix code actions for compiler and semantic diagnostics.
use std::collections::BTreeSet;

use aside_compiler::{
    DiagnosticCode, SyntaxKind as K, SyntaxNode, TextRange, TextSize,
    editor::EditorModule,
    hir::{Form, NodeId, SymbolKind},
};
use lsp_types::*;

use crate::{
    position::Encoding,
    workspace::{Snapshot, Source, Workspace},
};

impl Workspace {
    pub(crate) fn quick_fixes(
        &mut self,
        params: CodeActionParams,
        encoding: Encoding,
    ) -> Result<CodeActionResponse, String> {
        let uri = params.text_document.uri;
        if uri.as_str().starts_with("aside-native:")
            || params
                .context
                .only
                .as_ref()
                .is_some_and(|kinds| !kinds.contains(&CodeActionKind::QUICKFIX))
        {
            return Ok(Vec::new());
        }
        let snapshot = self.snapshot(&uri)?;
        let source = snapshot.source();
        let range = |bytes| source.lines.range(&source.text, bytes, encoding);
        let mut actions = Vec::new();

        // Collect diagnostics overlapping the requested range first so we can
        // borrow `self` mutably for completion-assisted typo suggestions below.
        let overlapping: Vec<_> = snapshot
            .source_diagnostics(&snapshot.entry)
            .filter_map(|diagnostic| {
                let diagnostic_range = range(diagnostic.range);
                if params.range.end < diagnostic_range.start
                    || diagnostic_range.end < params.range.start
                {
                    return None;
                }
                let code = NumberOrString::String(diagnostic.code.as_str().into());
                let matched = params
                    .context
                    .diagnostics
                    .iter()
                    .find(|reported| {
                        reported.range == diagnostic_range
                            && reported.code.as_ref() == Some(&code)
                            && reported.source.as_deref() == Some("aside")
                    })
                    .cloned();
                Some((diagnostic.clone(), diagnostic_range, matched))
            })
            .collect();

        for (diagnostic, diagnostic_range, matched) in overlapping {
            if let Some(fix) = &diagnostic.fix {
                let title = match diagnostic.code {
                    DiagnosticCode::MissingSemicolon => "Insert missing semicolon".into(),
                    DiagnosticCode::TypeMismatch => "Remove unnecessary await".into(),
                    DiagnosticCode::InvalidControl if fix.replacement.is_empty() => {
                        "Remove 'async' keyword".into()
                    }
                    DiagnosticCode::InvalidCall if fix.replacement.starts_with('"') => {
                        format!("Change value to {}", fix.replacement)
                    }
                    DiagnosticCode::InvalidCall => {
                        format!("Rename argument to `{}`", fix.replacement)
                    }
                    _ => format!("Fix: {}", diagnostic.message),
                };
                actions.push(make_action(
                    title,
                    &uri,
                    source.version,
                    range(fix.range),
                    fix.replacement.clone(),
                    matched,
                ));
                continue;
            }

            match diagnostic.code {
                DiagnosticCode::ImmutableBinding => {
                    if let Some((edit_range, replacement, name)) =
                        make_mutable_fix(&snapshot, diagnostic.range)
                    {
                        actions.push(make_action(
                            format!("Make `{name}` mutable (`let mut`)"),
                            &uri,
                            source.version,
                            range(edit_range),
                            replacement,
                            matched,
                        ));
                    }
                }
                DiagnosticCode::UnusedResult => {
                    if let Some(insert_pos) = discard_result_fix(source, diagnostic.range) {
                        actions.push(make_action(
                            "Discard result with `let _ = ...`".into(),
                            &uri,
                            source.version,
                            range(TextRange::empty(insert_pos)),
                            "let _ = ".into(),
                            matched,
                        ));
                    }
                }
                DiagnosticCode::UnknownMember => {
                    let unknown = text_slice(source, diagnostic.range);
                    if let Ok(candidates) = self.complete(&uri, diagnostic_range.start, encoding) {
                        let names: Vec<&str> = candidates
                            .iter()
                            .filter(|item| {
                                matches!(
                                    item.kind,
                                    Some(
                                        CompletionItemKind::FIELD
                                            | CompletionItemKind::METHOD
                                            | CompletionItemKind::PROPERTY
                                            | CompletionItemKind::FUNCTION
                                            | CompletionItemKind::ENUM_MEMBER
                                            | CompletionItemKind::VARIABLE
                                            | CompletionItemKind::CLASS
                                    )
                                )
                            })
                            .map(|item| item.label.as_str())
                            .collect();
                        if let Some(suggestion) = best_typo_match(unknown, &names) {
                            actions.push(make_action(
                                format!("Change member to `{suggestion}`"),
                                &uri,
                                source.version,
                                diagnostic_range,
                                suggestion.to_owned(),
                                matched,
                            ));
                        }
                    }
                }
                DiagnosticCode::UnknownName => {
                    let unknown = text_slice(source, diagnostic.range);
                    if let Ok(candidates) = self.complete(&uri, diagnostic_range.start, encoding) {
                        let names: Vec<&str> = candidates
                            .iter()
                            .filter(|item| {
                                matches!(
                                    item.kind,
                                    Some(
                                        CompletionItemKind::VARIABLE
                                            | CompletionItemKind::FUNCTION
                                            | CompletionItemKind::CLASS
                                            | CompletionItemKind::ENUM
                                            | CompletionItemKind::MODULE
                                            | CompletionItemKind::PROPERTY
                                    )
                                )
                            })
                            .map(|item| item.label.as_str())
                            .collect();
                        if let Some(suggestion) = best_typo_match(unknown, &names) {
                            actions.push(make_action(
                                format!("Change to `{suggestion}`"),
                                &uri,
                                source.version,
                                diagnostic_range,
                                suggestion.to_owned(),
                                matched,
                            ));
                        }
                    }
                }
                DiagnosticCode::NonExhaustiveMatch => {
                    if let Some((insert_range, insertion)) =
                        missing_match_arms_fix(&snapshot, diagnostic.range, &diagnostic.message)
                    {
                        actions.push(make_action(
                            "Add missing match arms".into(),
                            &uri,
                            source.version,
                            range(insert_range),
                            insertion,
                            matched,
                        ));
                    }
                }
                _ => {}
            }
        }

        Ok(actions)
    }
}

fn make_action(
    title: String,
    uri: &Uri,
    version: Option<i32>,
    range: Range,
    new_text: String,
    diagnostic: Option<Diagnostic>,
) -> CodeActionOrCommand {
    let edit = TextDocumentEdit {
        text_document: OptionalVersionedTextDocumentIdentifier {
            uri: uri.clone(),
            version,
        },
        edits: vec![OneOf::Left(TextEdit { range, new_text })],
    };
    CodeActionOrCommand::CodeAction(CodeAction {
        title,
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: diagnostic.map(|reported| vec![reported]),
        edit: Some(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Edits(vec![edit])),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn text_slice(source: &Source, range: TextRange) -> &str {
    &source.text[u32::from(range.start()) as usize..u32::from(range.end()) as usize]
}

fn make_mutable_fix(snapshot: &Snapshot, span: TextRange) -> Option<(TextRange, String, String)> {
    let module = snapshot.module()?;
    let source = snapshot.source();
    let hir = module.hir();
    let symbol_id = hir
        .nodes
        .iter()
        .zip(module.facts())
        .find_map(|(node, facts)| match node.form {
            Form::Name { name } if name.span == span => facts.symbol,
            _ => None,
        })?;
    let symbol = &module.symbols()[symbol_id.0 as usize];
    if symbol.mutable || symbol.kind != SymbolKind::Local {
        return None;
    }
    let let_decl = source
        .parsed
        .syntax()
        .descendants()
        .filter(|node| node.kind() == K::LetDecl && node.text_range().contains_range(symbol.declaration))
        .min_by_key(|node| u32::from(node.text_range().len()))?;

    // Only offer `let mut` for simple single-name bindings without an existing `mut`.
    if let_decl
        .children_with_tokens()
        .any(|element| element.kind() == K::Mut)
    {
        return None;
    }
    let pattern = let_decl.children().next()?;
    if pattern.kind() != K::NamePattern {
        return None;
    }
    let let_token = let_decl
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .find(|token| token.kind() == K::Let)?;
    let name = hir.name(symbol.name).to_owned();
    Some((let_token.text_range(), "let mut".into(), name))
}

fn discard_result_fix(source: &Source, span: TextRange) -> Option<TextSize> {
    let expr_stmt = source
        .parsed
        .syntax()
        .descendants()
        .filter(|node| node.kind() == K::ExprStmt && node.text_range().contains_range(span))
        .min_by_key(|node| u32::from(node.text_range().len()))?;
    let first_child = expr_stmt.children().next()?;
    (first_child.text_range().start() == span.start()).then_some(span.start())
}

fn missing_match_arms_fix(
    snapshot: &Snapshot,
    span: TextRange,
    message: &str,
) -> Option<(TextRange, String)> {
    let missing_list = message.strip_prefix("match is missing enum cases: ")?;
    let missing: Vec<&str> = missing_list
        .split(", ")
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if missing.is_empty() {
        return None;
    }
    let source = snapshot.source();
    let module = snapshot.module()?;
    let match_node = source
        .parsed
        .syntax()
        .descendants()
        .filter(|node| node.kind() == K::MatchExpr && node.text_range().contains_range(span))
        .min_by_key(|node| u32::from(node.text_range().len()))?;
    let rbrace = match_node
        .children_with_tokens()
        .filter_map(|element| element.into_token())
        .filter(|token| token.kind() == K::RBrace)
        .last()?;

    let enum_prefix = match_enum_prefix(module, &match_node)?;
    let scrutinee_enum = match_scrutinee_enum(module, &match_node);
    let payload_variants =
        enum_payload_variants(snapshot, scrutinee_enum.as_ref(), &enum_prefix);

    // Check if there is an existing arm without a trailing comma before `}`.
    let last_arm = match_node
        .children()
        .filter(|child| child.kind() == K::MatchArm)
        .last();
    let needs_comma = last_arm.as_ref().is_some_and(|arm| {
        !arm.children_with_tokens()
            .any(|element| element.kind() == K::Comma)
            && !arm
                .next_sibling_or_token()
                .is_some_and(|next| next.kind() == K::Comma)
    });

    let multiline = source.text
        [u32::from(match_node.text_range().start()) as usize..u32::from(rbrace.text_range().start()) as usize]
        .contains('\n');

    let rbrace_start = u32::from(rbrace.text_range().start()) as usize;
    let indent = if multiline {
        line_indent(&source.text, rbrace_start)
    } else {
        ""
    };
    let arm_indent = if multiline {
        format!("{indent}    ")
    } else {
        " ".into()
    };

    let mut insertion = String::new();
    if needs_comma {
        insertion.push(',');
    }
    for (index, variant) in missing.iter().enumerate() {
        if multiline && (needs_comma || index > 0) {
            insertion.push('\n');
        }
        insertion.push_str(&arm_indent);
        if payload_variants.contains(*variant) {
            insertion.push_str(&format!("{enum_prefix}.{variant} {{ .. }} => null,"));
        } else {
            insertion.push_str(&format!("{enum_prefix}.{variant} => null,"));
        }
    }
    if multiline {
        insertion.push('\n');
        insertion.push_str(indent);
    } else {
        insertion.push(' ');
    }

    let (insert_start, insert_end) = if needs_comma {
        let start = last_arm
            .as_ref()
            .map_or(rbrace.text_range().start(), |arm| arm.text_range().end());
        (start, rbrace.text_range().start())
    } else if multiline {
        let line_start = source.text[..rbrace_start]
            .rfind('\n')
            .map_or(0, |idx| idx + 1);
        (TextSize::from(line_start as u32), rbrace.text_range().start())
    } else {
        (rbrace.text_range().start(), rbrace.text_range().start())
    };
    Some((TextRange::new(insert_start, insert_end), insertion))
}

fn match_enum_prefix(module: EditorModule<'_>, match_node: &SyntaxNode) -> Option<String> {
    // Prefer the exact prefix already used in existing enum arms, if any.
    for arm in match_node
        .children()
        .filter(|child| child.kind() == K::MatchArm)
    {
        if let Some(enum_pat) = arm
            .descendants()
            .find(|node| node.kind() == K::EnumPattern)
            && let Some(base) = enum_pat.children().next()
        {
            let text = base.text().to_string();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    // Otherwise inspect the scrutinee type from compiler facts.
    let hir = module.hir();
    let hir_match = hir
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.span == match_node.text_range())
        .map(|(index, _)| NodeId(index as u32))?;
    let scrutinee = hir.children(hir_match).next()?;
    let ty = module.facts()[scrutinee.0 as usize].ty;
    let display = module.display_type(ty).to_string();
    let name = display.rsplit("::").next().unwrap_or(&display);
    (!name.is_empty() && name != "any").then(|| name.to_owned())
}

fn match_scrutinee_enum(
    module: EditorModule<'_>,
    match_node: &SyntaxNode,
) -> Option<(String, String)> {
    let hir = module.hir();
    let hir_match = hir
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.span == match_node.text_range())
        .map(|(index, _)| NodeId(index as u32))?;
    let scrutinee = hir.children(hir_match).next()?;
    let ty = module.facts()[scrutinee.0 as usize].ty;
    let raw = match &module.types()[ty.0 as usize] {
        aside_compiler::hir::Type::Enum(name, _) | aside_compiler::hir::Type::Named(name) => {
            hir.name(*name)
        }
        _ => return None,
    };
    if let Some((mod_path, name)) = raw.rsplit_once("::") {
        Some((mod_path.to_owned(), name.to_owned()))
    } else if !raw.is_empty() {
        Some((module.canonical_path().to_owned(), raw.to_owned()))
    } else {
        None
    }
}

fn enum_payload_variants(
    snapshot: &Snapshot,
    target_enum: Option<&(String, String)>,
    enum_prefix: &str,
) -> BTreeSet<String> {
    let mut payload = BTreeSet::new();
    let simple_name = target_enum
        .map(|(_, name)| name.as_str())
        .unwrap_or_else(|| enum_prefix.rsplit('.').next().unwrap_or(enum_prefix));
    let sources: Vec<&Source> = if let Some((mod_path, _)) = target_enum
        && let Some(source) = snapshot.sources.get(mod_path)
    {
        vec![source]
    } else {
        snapshot.sources.values().collect()
    };
    for source in sources {
        for node in source
            .parsed
            .syntax()
            .descendants()
            .filter(|node| node.kind() == K::EnumDecl)
        {
            let name = node
                .children_with_tokens()
                .filter_map(|element| element.into_token())
                .find(|token| token.kind() == K::Ident);
            if name.as_ref().is_some_and(|token| token.text() == simple_name) {
                for variant in node
                    .children()
                    .filter(|child| child.kind() == K::EnumVariant)
                {
                    let has_payload = variant.children().any(|child| child.kind() == K::RecordType);
                    if has_payload
                        && let Some(variant_name) = variant
                            .children_with_tokens()
                            .filter_map(|element| element.into_token())
                            .find(|token| token.kind() == K::Ident)
                    {
                        payload.insert(variant_name.text().to_owned());
                    }
                }
            }
        }
    }
    payload
}

fn line_indent(text: &str, offset: usize) -> &str {
    let line_start = text[..offset].rfind('\n').map_or(0, |idx| idx + 1);
    let prefix = &text[line_start..offset];
    let spaces = prefix
        .bytes()
        .take_while(|byte| *byte == b' ' || *byte == b'\t')
        .count();
    &prefix[..spaces]
}

fn best_typo_match<'a>(needle: &str, candidates: &[&'a str]) -> Option<&'a str> {
    if needle.is_empty() {
        return None;
    }
    let max_distance = if needle.chars().count() <= 3 { 1 } else { 2 };
    let mut best: Option<(&'a str, usize)> = None;
    let mut tied = false;
    let mut seen = BTreeSet::new();

    for &candidate in candidates {
        if candidate == needle || !seen.insert(candidate) {
            continue;
        }
        let distance = edit_distance(needle, candidate);
        if distance == 0 || distance > max_distance {
            continue;
        }
        match best {
            None => {
                best = Some((candidate, distance));
                tied = false;
            }
            Some((_, best_dist)) if distance < best_dist => {
                best = Some((candidate, distance));
                tied = false;
            }
            Some((_, best_dist)) if distance == best_dist => {
                tied = true;
            }
            _ => {}
        }
    }
    (!tied).then(|| best.map(|(name, _)| name)).flatten()
}

fn edit_distance(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut prev: Vec<usize> = (0..=right.len()).collect();
    let mut curr = vec![0; right.len() + 1];
    for (i, &lch) in left.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &rch) in right.iter().enumerate() {
            let cost = usize::from(lch != rch);
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[right.len()]
}
