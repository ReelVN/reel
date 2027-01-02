//! Syntax-driven folding ranges over the lossless parse tree.
use std::collections::BTreeSet;

use aside_compiler::{SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange};
use lsp_types::{FoldingRange, FoldingRangeKind, Uri};

use crate::{
    position::Encoding,
    workspace::{Source, Workspace},
};

impl Workspace {
    /// Compute folding ranges for blocks, declarations, match arms, collections,
    /// import groups, and comment blocks from the lossless syntax tree.
    pub(crate) fn folding_ranges(&self, uri: &Uri) -> Result<Vec<FoldingRange>, String> {
        let source = self.open_source(uri)?;
        Ok(collect_folding_ranges(source))
    }
}

fn collect_folding_ranges(source: &Source) -> Vec<FoldingRange> {
    let root = source.parsed.syntax();
    let mut ranges = Vec::new();
    let mut seen = BTreeSet::new();

    let mut push_range = |start_line: u32, end_line: u32, kind: Option<FoldingRangeKind>| {
        if start_line < end_line && seen.insert((start_line, end_line)) {
            ranges.push(FoldingRange {
                start_line,
                start_character: None,
                end_line,
                end_character: None,
                kind,
                collapsed_text: None,
            });
        }
    };

    // 1. Consecutive top-level `use` declarations.
    collect_import_folds(source, &root, &mut push_range);

    // 2. Multi-line syntax constructs.
    for node in root.descendants() {
        match node.kind() {
            K::Block
            | K::ClassDecl
            | K::EnumDecl
            | K::MatchExpr
            | K::Children
            | K::ArrayExpr
            | K::ObjectExpr
            | K::TupleExpr
            | K::ArgList
            | K::ParamList
            | K::UseGroup
            | K::RecordType
            | K::TupleType
            | K::ArrayPattern
            | K::ObjectPattern
            | K::TuplePattern => {
                if let Some((start, end)) = delimited_fold_lines(source, &node) {
                    push_range(start, end, None);
                }
            }
            K::MatchArm => {
                // Skip if the arm body is a Block (Block already folds from `{` to `}`).
                let has_block = node.children().any(|child| child.kind() == K::Block);
                if !has_block
                    && let Some((start, end)) = span_lines(source, trimmed_range(&node))
                    && start < end
                {
                    push_range(start, end, None);
                }
            }
            _ => {}
        }
    }

    // 3. Multi-line block comments and consecutive line comments.
    collect_comment_folds(source, &root, &mut push_range);

    ranges.sort_by_key(|range| (range.start_line, range.end_line));
    ranges
}

fn collect_import_folds(
    source: &Source,
    root: &SyntaxNode,
    push: &mut impl FnMut(u32, u32, Option<FoldingRangeKind>),
) {
    let mut group_start: Option<u32> = None;
    let mut group_end: Option<u32> = None;
    let mut count = 0usize;

    let flush = |start: &mut Option<u32>,
                 end: &mut Option<u32>,
                 count: &mut usize,
                 push: &mut dyn FnMut(u32, u32, Option<FoldingRangeKind>)| {
        if *count >= 2
            && let (Some(s), Some(e)) = (*start, *end)
            && s < e
        {
            push(s, e, Some(FoldingRangeKind::Imports));
        }
        *start = None;
        *end = None;
        *count = 0;
    };

    for child in root.children() {
        if child.kind() == K::UseDecl {
            if let Some((start, end)) = span_lines(source, trimmed_range(&child)) {
                if group_start.is_none() {
                    group_start = Some(start);
                }
                group_end = Some(end);
                count += 1;
            }
        } else {
            flush(&mut group_start, &mut group_end, &mut count, push);
        }
    }
    flush(&mut group_start, &mut group_end, &mut count, push);
}

fn collect_comment_folds(
    source: &Source,
    root: &SyntaxNode,
    push: &mut impl FnMut(u32, u32, Option<FoldingRangeKind>),
) {
    let mut line_run: Option<(u32, u32)> = None;

    let flush_run = |run: &mut Option<(u32, u32)>,
                     push: &mut dyn FnMut(u32, u32, Option<FoldingRangeKind>)| {
        if let Some((start, end)) = run.take()
            && start < end
        {
            push(start, end, Some(FoldingRangeKind::Comment));
        }
    };

    let mut token = root.first_token();
    while let Some(current) = token {
        match current.kind() {
            K::BlockComment => {
                flush_run(&mut line_run, push);
                if let Some((start, end)) = span_lines(source, current.text_range())
                    && start < end
                {
                    push(start, end, Some(FoldingRangeKind::Comment));
                }
            }
            K::LineComment => {
                if let Some((line, _)) = span_lines(source, current.text_range()) {
                    match line_run {
                        Some((start, end)) if line == end + 1 => {
                            line_run = Some((start, line));
                        }
                        _ => {
                            flush_run(&mut line_run, push);
                            line_run = Some((line, line));
                        }
                    }
                }
            }
            K::Whitespace => {
                // Blank lines break consecutive line comment groups.
                if current.text().matches('\n').count() > 1 {
                    flush_run(&mut line_run, push);
                }
            }
            _ => {
                flush_run(&mut line_run, push);
            }
        }
        token = current.next_token();
    }
    flush_run(&mut line_run, push);
}

/// For delimited constructs (`{ ... }`, `[ ... ]`, `( ... )`), fold from the
/// opening delimiter's line through the line before the closing delimiter so
/// the closing delimiter stays visible when folded.
fn delimited_fold_lines(source: &Source, node: &SyntaxNode) -> Option<(u32, u32)> {
    let mut open: Option<SyntaxToken> = None;
    let mut close: Option<SyntaxToken> = None;
    for element in node.children_with_tokens() {
        let Some(token) = element.into_token() else {
            continue;
        };
        match token.kind() {
            K::LBrace | K::LBracket | K::LParen if open.is_none() => {
                open = Some(token);
            }
            K::RBrace | K::RBracket | K::RParen => {
                close = Some(token);
            }
            _ => {}
        }
    }
    let open = open?;
    let close = close?;
    let start_line = line_of(source, open.text_range().start())?;
    let close_line = line_of(source, close.text_range().start())?;
    if close_line > start_line + 1 {
        Some((start_line, close_line - 1))
    } else {
        None
    }
}

fn trimmed_range(node: &SyntaxNode) -> TextRange {
    let mut start = node.text_range().start();
    let mut end = node.text_range().end();
    if let Some(first) = first_non_trivia(node) {
        start = first.text_range().start();
    }
    if let Some(last) = last_non_trivia(node) {
        end = last.text_range().end();
    }
    if start <= end {
        TextRange::new(start, end)
    } else {
        node.text_range()
    }
}

fn first_non_trivia(node: &SyntaxNode) -> Option<SyntaxToken> {
    let mut token = node.first_token()?;
    let end = node.text_range().end();
    while token.text_range().start() < end {
        if !token.kind().is_trivia() {
            return Some(token);
        }
        token = token.next_token()?;
    }
    None
}

fn last_non_trivia(node: &SyntaxNode) -> Option<SyntaxToken> {
    let mut token = node.last_token()?;
    let start = node.text_range().start();
    while token.text_range().end() > start {
        if !token.kind().is_trivia() {
            return Some(token);
        }
        token = token.prev_token()?;
    }
    None
}

fn line_of(source: &Source, offset: aside_compiler::TextSize) -> Option<u32> {
    source
        .lines
        .position(&source.text, u32::from(offset) as usize, Encoding::Utf8)
        .map(|pos| pos.line)
}

fn span_lines(source: &Source, range: TextRange) -> Option<(u32, u32)> {
    let start = line_of(source, range.start())?;
    let start_byte = u32::from(range.start()) as usize;
    let end_byte = u32::from(range.end()) as usize;
    let end_offset = if end_byte > start_byte && end_byte <= source.text.len() {
        let prev = source.text[start_byte..end_byte]
            .char_indices()
            .next_back()
            .map_or(start_byte, |(rel, _)| start_byte + rel);
        aside_compiler::TextSize::from(prev as u32)
    } else {
        range.end()
    };
    let end = line_of(source, end_offset)?;
    Some((start, end))
}
