//! Callable declarations used by completion, hover and signature help.
use super::*;
use crate::ParameterDefault;
use std::sync::Arc;

pub(super) struct Signature {
    prefix: &'static str,
    name: String,
    result: String,
    parameters: Vec<SignatureParameter>,
    pub(super) markdown: Option<String>,
}

enum ParameterBinding {
    Named(String),
    Positional(String),
    Rest(String),
    Anonymous,
}

pub(super) struct SignatureParameter {
    binding: ParameterBinding,
    ty: String,
    default: Option<ParameterDefault>,
    choices: Vec<String>,
    pub(super) documentation: Option<Arc<str>>,
}

impl SignatureParameter {
    fn named(&self) -> Option<&str> {
        match &self.binding {
            ParameterBinding::Named(name) => Some(name),
            _ => None,
        }
    }

    fn positional_only(&self) -> bool {
        matches!(
            self.binding,
            ParameterBinding::Positional(_) | ParameterBinding::Anonymous
        )
    }

    pub(super) fn label(&self) -> String {
        let (prefix, name) = match &self.binding {
            ParameterBinding::Named(name) | ParameterBinding::Positional(name) => ("", name),
            ParameterBinding::Rest(name) => ("...", name),
            ParameterBinding::Anonymous => return self.ty.clone(),
        };
        let optional = if matches!(self.default, Some(ParameterDefault::Omitted)) {
            "?"
        } else {
            ""
        };
        let mut label = format!("{prefix}{name}{optional}: {}", self.ty);
        if let Some(ParameterDefault::Value(value)) = &self.default {
            label.push_str(" = ");
            label.push_str(value);
        }
        label
    }
}

const SIGNATURE_LINE_LIMIT: usize = 100;

impl Signature {
    pub(super) fn label(&self) -> String {
        self.render(false, |_, _| {})
    }

    pub(super) fn hover(mut self, summarized: &BTreeSet<&str>) -> (String, Option<String>) {
        self.parameters.retain(|parameter| {
            parameter
                .named()
                .is_none_or(|name| !summarized.contains(name))
        });
        (self.render(true, |_, _| {}), self.markdown)
    }

    fn information(self, active: Option<u32>, markup: &MarkupKind) -> SignatureInformation {
        let documentation = |value| match markup {
            MarkupKind::Markdown => Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            MarkupKind::PlainText => Documentation::String(value),
        };
        let mut parameters = Vec::with_capacity(self.parameters.len());
        let label = self.render(true, |parameter, label| {
            parameters.push(ParameterInformation {
                label,
                documentation: parameter
                    .documentation
                    .as_deref()
                    .map(|text| documentation(text.to_owned())),
            });
        });
        SignatureInformation {
            label,
            documentation: self.markdown.map(documentation),
            parameters: Some(parameters),
            active_parameter: active,
        }
    }

    fn render(
        &self,
        wrap: bool,
        mut visit: impl FnMut(&SignatureParameter, ParameterLabel),
    ) -> String {
        let mut label = format!("{} {}(", self.prefix, self.name);
        let labels: Vec<_> = self
            .parameters
            .iter()
            .map(SignatureParameter::label)
            .collect();
        let multiline = wrap
            && !labels.is_empty()
            && label.chars().count()
                + labels
                    .iter()
                    .map(|parameter| parameter.chars().count())
                    .sum::<usize>()
                + (labels.len() - 1) * ", ".len()
                + ") -> ".len()
                + self.result.chars().count()
                > SIGNATURE_LINE_LIMIT;
        if multiline {
            label.push_str("\n    ");
        }
        let separator = if multiline { ",\n    " } else { ", " };
        // Anonymous parameters can repeat. LSP offsets always count UTF-16 code units.
        let mut offset = label.encode_utf16().count() as u32;
        for (index, (parameter, text)) in self.parameters.iter().zip(labels).enumerate() {
            if index > 0 {
                label.push_str(separator);
                offset += separator.len() as u32;
            }
            label.push_str(&text);
            let end = offset + text.encode_utf16().count() as u32;
            let parameter_label = match parameter.binding {
                ParameterBinding::Anonymous => ParameterLabel::LabelOffsets([offset, end]),
                _ => ParameterLabel::Simple(text),
            };
            visit(parameter, parameter_label);
            offset = end;
        }
        if multiline {
            label.push_str(",\n");
        }
        label.push_str(") -> ");
        label.push_str(&self.result);
        label
    }
}

fn hint_literals(ty: &TypeHint) -> Vec<Option<&str>> {
    match ty {
        TypeHint::StringLiteral(text) => vec![Some(text)],
        TypeHint::Null => vec![None],
        TypeHint::Union(types) => types.iter().flat_map(hint_literals).collect(),
        _ => Vec::new(),
    }
}

fn source_literals(module: EditorModule<'_>, ty: TypeId) -> Vec<Option<&str>> {
    match &module.types()[ty.0 as usize] {
        Type::StringLiteral(text) => vec![Some(text)],
        Type::Null => vec![None],
        Type::Union(types) => types
            .iter()
            .flat_map(|&ty| source_literals(module, ty))
            .collect(),
        _ => Vec::new(),
    }
}

fn literal_choices(values: Vec<Option<&str>>) -> Vec<String> {
    // A nullable type alone is not a list of accepted string spellings.
    if !values.iter().any(Option::is_some) {
        return Vec::new();
    }
    let mut choices: Vec<_> = values
        .into_iter()
        .map(|value| value.map_or_else(|| "null".to_owned(), |word| format!("{word:?}")))
        .collect();
    choices.sort_unstable();
    choices.dedup();
    choices
}

pub(super) fn host_signature(
    symbol: &ExternalSymbol,
    host: &HostIndex,
    display: impl Fn(&TypeHint) -> String,
) -> Option<Signature> {
    let signature = symbol.signature.as_ref()?;
    let result = symbol
        .source_type
        .as_ref()
        .and_then(|info| info.call_result.as_ref())
        .map(|info| &info.ty)
        .filter(|ty| **ty != TypeHint::Any)
        .unwrap_or(&signature.result);
    // A single native may have distinct declarations for different receiver types.
    // Look up the original signature before applying any local display aliases.
    let declaration = host.declaration(symbol);
    let parameters = signature
        .parameters
        .iter()
        .enumerate()
        .map(|(index, parameter)| {
            let name = &parameter.name;
            let binding = if parameter.rest {
                ParameterBinding::Rest(name.clone())
            } else if index == 0 && symbol.intrinsic == Some(Intrinsic::Bind) {
                ParameterBinding::Positional(name.clone())
            } else {
                ParameterBinding::Named(name.clone())
            };
            let default = declaration
                .and_then(|doc| doc.parameter_defaults.get(name))
                .cloned()
                .or_else(|| parameter.default.then_some(ParameterDefault::Omitted));
            let mut values = hint_literals(&parameter.ty);
            if let Some(choices) = declaration.and_then(|doc| doc.argument_choices.get(name)) {
                values.extend(choices.iter().map(|choice| Some(choice.as_str())));
            }
            SignatureParameter {
                binding,
                ty: display(&parameter.ty),
                default,
                choices: literal_choices(values),
                documentation: declaration
                    .and_then(|doc| doc.parameter_documentation.get(name))
                    .cloned(),
            }
        })
        .collect();
    Some(Signature {
        prefix: "fn",
        name: symbol.name.clone(),
        result: display(result),
        parameters,
        markdown: declaration
            .map(|declaration| declaration.markdown.clone())
            .filter(|text| !text.is_empty()),
    })
}

pub(super) fn local_signature(
    module: EditorModule<'_>,
    source: &Source,
    id: SymbolId,
) -> Option<Signature> {
    let symbol = &module.symbols()[id.0 as usize];
    value_signature(
        module,
        source,
        symbol.ty,
        module.hir().name(symbol.name),
        symbol.declaration,
    )
}
pub(super) fn value_signature(
    module: EditorModule<'_>,
    source: &Source,
    ty: TypeId,
    name: &str,
    declaration: TextRange,
) -> Option<Signature> {
    if let Type::Union(types) = &module.types()[ty.0 as usize] {
        let mut candidates = types
            .iter()
            .copied()
            .filter(|id| !matches!(module.types()[id.0 as usize], Type::Null));
        let inner = candidates.next()?;
        if candidates.next().is_none() {
            return value_signature(module, source, inner, name, declaration);
        }
    }
    if let Type::Callable(parameters, result) = &module.types()[ty.0 as usize] {
        let parameters = parameters
            .iter()
            .map(|&ty| SignatureParameter {
                binding: ParameterBinding::Anonymous,
                ty: type_label(module, ty),
                default: None,
                choices: literal_choices(source_literals(module, ty)),
                documentation: None,
            })
            .collect();
        return Some(Signature {
            prefix: "fn",
            name: name.into(),
            result: type_label(module, *result),
            parameters,
            markdown: source_docs(source, declaration),
        });
    }
    let (function, bound) = match module.types()[ty.0 as usize] {
        Type::Function(function) => (function, false),
        Type::BoundMethod(function) => (function, true),
        _ => return None,
    };
    Some(function_signature(
        module,
        source,
        function,
        name,
        declaration,
        bound,
    ))
}
pub(super) fn function_signature(
    module: EditorModule<'_>,
    source: &Source,
    function: FunctionId,
    name: &str,
    declaration: TextRange,
    bound: bool,
) -> Signature {
    let annotated = matches!(
        module
            .hir()
            .node(module.functions()[function.0 as usize].node)
            .form,
        Form::Function {
            result: Some(_),
            ..
        }
    );
    let result = (!annotated)
        .then(|| module.source_types().function_result(function))
        .flatten()
        .map(|info| match &info.shape {
            Some(SourceShape::Generator { result, .. }) => result,
            _ => info,
        })
        .filter(|info| info.ty != TypeHint::Any)
        .map(|info| inferred_label(module, &info.ty));
    let function = &module.functions()[function.0 as usize];
    let prefix = match function.kind {
        FunctionKind::Generator => "gen fn",
        FunctionKind::Async => "async fn",
        FunctionKind::Plain => "fn",
    };
    let result = result.unwrap_or_else(|| type_label(module, function.return_type));
    let parameters = function
        .parameters
        .iter()
        .skip(usize::from(bound))
        .map(|parameter| {
            let symbol = &module.symbols()[parameter.symbol.0 as usize];
            let name = module.hir().name(symbol.name).to_owned();
            let ty = parameter.annotation.unwrap_or(symbol.ty);
            SignatureParameter {
                binding: if parameter.rest {
                    ParameterBinding::Rest(name)
                } else {
                    ParameterBinding::Named(name)
                },
                ty: type_label(module, ty),
                default: parameter.default.map(|node| {
                    ParameterDefault::Value(
                        module.hir().text(module.hir().node(node).span).to_owned(),
                    )
                }),
                choices: literal_choices(source_literals(module, ty)),
                documentation: None,
            }
        })
        .collect();
    Signature {
        prefix,
        name: name.into(),
        result,
        parameters,
        markdown: source_docs(source, declaration),
    }
}

pub(super) fn external_signature(
    symbol: &ExternalSymbol,
    snapshot: &Snapshot,
    host: &HostIndex,
    display: impl Fn(&TypeHint) -> String,
) -> Option<Signature> {
    if let Some((module, source, node, bound)) = symbol
        .reference
        .as_deref()
        .and_then(|reference| source_member_reference(snapshot, reference))
        && module.hir().node(node).kind == HirKind::Function
        && let Some(function) = module.facts()[node.0 as usize].function
    {
        return Some(function_signature(
            module,
            source,
            function,
            &symbol.name,
            module.hir().node(node).span,
            bound,
        ));
    }
    if let Some((module, source, id)) = symbol
        .reference
        .as_deref()
        .and_then(|reference| source_symbol(snapshot, reference))
    {
        if let Some(signature) = local_signature(module, source, id) {
            return Some(signature);
        }
        if let Type::Class(class) = module.types()[module.symbols()[id.0 as usize].ty.0 as usize]
            && let Some(contract) = &symbol.signature
        {
            let (parameters, constructor_docs) = class_ancestors(
                snapshot,
                ClassSource {
                    module,
                    source,
                    class,
                },
            )
            .find_map(|parent| {
                let module = parent.module;
                let (_, node) = declared_class_members(module, parent.class, true)
                    .find(|(name, _)| module.hir().text(name.span) == "init")?;
                module.facts()[node.0 as usize].function.map(|function| {
                    function_signature(
                        module,
                        parent.source,
                        function,
                        &symbol.name,
                        module.hir().node(node).span,
                        true,
                    )
                })
            })
            .map(|signature| (signature.parameters, signature.markdown))
            .unwrap_or_default();
            let markdown = match (
                source_docs(source, module.hir().node(class).span),
                constructor_docs,
            ) {
                (Some(class), Some(init)) if class != init => Some(format!("{class}\n\n{init}")),
                (class, init) => class.or(init),
            };
            return Some(Signature {
                prefix: "fn",
                name: symbol.name.clone(),
                result: display(&contract.result),
                parameters,
                markdown,
            });
        }
    }
    host_signature(symbol, host, display)
}

fn signature_for(
    snapshot: &Snapshot,
    module: EditorModule<'_>,
    source: &Source,
    host: &HostIndex,
    node: NodeId,
) -> Option<Signature> {
    let facts = &module.facts()[node.0 as usize];
    if let Some(symbol) = external(module, Some(node), facts.symbol)
        && let Some(signature) = external_signature(symbol, snapshot, host, hint_label)
    {
        return Some(signature);
    }
    if let Some(name) = named_type(module, facts.ty)
        && let Some(call) = host
            .environment
            .named_type(name)
            .and_then(|ty| ty.call.as_ref())
    {
        return external_signature(call, snapshot, host, hint_label);
    }
    if let Form::Member { object, key, .. } = module.hir().node(node).form
        && let Some(declaration) = source_member(module, object, key)
    {
        return value_signature(
            module,
            source,
            facts.ty,
            module.hir().text(key.span),
            module.hir().node(declaration).span,
        );
    }
    local_signature(module, source, facts.symbol?)
}

fn argument_offset(source: &Source, offset: usize) -> usize {
    let Some(token) = previous_completion_token(source, offset) else {
        return offset;
    };
    let end = u32::from(token.text_range().end()) as usize;
    if end > offset
        || !source.text.as_bytes()[end..offset]
            .iter()
            .all(u8::is_ascii_whitespace)
    {
        return offset;
    }
    // Recovery can leave trivia outside an incomplete inner call's span.
    // Keep the separator on the consumed side of an unfinished argument.
    match (token.kind(), token.parent().map(|node| node.kind())) {
        (K::Colon, Some(K::NamedArg)) => u32::from(token.text_range().start()) as usize,
        (K::Comma, Some(K::ArgList)) => end,
        _ => offset,
    }
}

/// Facts about the innermost call being edited, even when an argument is incomplete.
pub(super) struct Call<'a> {
    signature: Signature,
    active: Option<usize>,
    positional: Option<usize>,
    supplied: BTreeSet<&'a str>,
    pub(super) quoted: Option<TextRange>,
}

impl<'a> Call<'a> {
    fn named(&mut self, name: &'a str, active: bool) {
        self.supplied.insert(name);
        if active {
            self.active = self
                .signature
                .parameters
                .iter()
                .position(|p| p.named() == Some(name));
        }
    }

    pub(super) fn choices(&self) -> &[String] {
        self.active
            .and_then(|index| self.signature.parameters.get(index))
            .map_or(&[], |parameter| parameter.choices.as_slice())
    }

    pub(super) fn remaining_named(&self) -> impl Iterator<Item = (&str, &SignatureParameter)> {
        let remaining = self
            .positional
            .and_then(|position| self.signature.parameters.get(position..))
            .unwrap_or_default();
        let parameters = if remaining
            .first()
            .is_some_and(SignatureParameter::positional_only)
        {
            &[]
        } else {
            remaining
        };
        parameters.iter().filter_map(move |parameter| {
            let name = parameter.named()?;
            (!self.supplied.contains(name)).then_some((name, parameter))
        })
    }

    pub(super) fn help(self, markup: &MarkupKind) -> SignatureHelp {
        let active = self
            .active
            .map(|index| index.min(self.signature.parameters.len().saturating_sub(1)) as u32);
        SignatureHelp {
            signatures: vec![self.signature.information(active, markup)],
            active_signature: Some(0),
            active_parameter: active,
        }
    }
}

pub(super) fn call_at<'a>(
    snapshot: &Snapshot,
    module: EditorModule<'a>,
    source: &Source,
    host: &HostIndex,
    offset: usize,
) -> Option<Call<'a>> {
    // Trivia can lie outside a recovered inner call. Keep the actual cursor for
    // complete arguments, including the first byte of a name after a comma.
    let anchor = argument_offset(source, offset);
    let hir = module.hir();
    let call = hir
        .nodes
        .iter()
        .filter(|node| node.kind == HirKind::Call && contains(node.span, anchor))
        .min_by_key(|node| u32::from(node.span.len()))?;
    let Form::Call {
        callee,
        arguments,
        children,
        ..
    } = call.form
    else {
        return None;
    };
    let mut slots = ArgumentSlots::default();
    let mut call_info = Call {
        signature: signature_for(snapshot, module, source, host, callee)?,
        active: slots.next_position(),
        positional: None,
        supplied: BTreeSet::new(),
        quoted: None,
    };
    let named_tail = arguments.and_then(|node| match hir.node(node).form {
        Form::Arguments(ArgumentLayout::Direct { named_tail, .. }) => named_tail,
        _ => None,
    });
    let quoted = |value| {
        let expression = hir.node(value);
        (contains(expression.span, offset)
            && expression.kind == HirKind::String
            && hir.children(value).next().is_none())
        .then_some(expression.span)
    };
    for &element in arguments.into_iter().flat_map(|args| hir.elements(args)) {
        let argument = match element {
            HirElement::Token(token) => {
                if token.kind == K::Comma && usize::from(token.span.start()) < offset {
                    call_info.active = if call_info.supplied.is_empty() {
                        slots.next_position()
                    } else {
                        None // Positional arguments cannot follow named arguments.
                    };
                }
                continue;
            }
            HirElement::Node(id) => id,
        };
        let arg = hir.node(argument);
        let active = contains(arg.span, offset)
            || (arg.kind == HirKind::Error && contains(arg.span, anchor));
        let name = match arg.form {
            Form::Argument { name, value } => {
                let expression = hir.node(value);
                if active {
                    // A bare identifier can still become a named argument.
                    if name.is_none() && expression.kind == HirKind::Name {
                        continue;
                    }
                    call_info.quoted = quoted(value);
                }
                name
            }
            Form::Spread { value } if named_tail == Some(value) => {
                if active {
                    call_info.active = None;
                }
                for field in hir.children(value) {
                    let field = hir.node(field);
                    let Form::Field {
                        key: FieldKey::Name(name),
                        value,
                    } = field.form
                    else {
                        continue;
                    };
                    let current = contains(field.span, offset);
                    call_info.named(hir.text(name.span), current);
                    if current {
                        call_info.quoted = quoted(value);
                    }
                }
                continue;
            }
            Form::Spread { .. } => {
                let ty = module.facts()[argument.0 as usize].ty;
                let _ = slots.spread(&module.types()[ty.0 as usize]);
                if active {
                    call_info.active = None;
                }
                continue;
            }
            // Recovery turns a `name:` with no value into an Error node,
            // retaining only its direct identifier and colon.
            Form::Sequence if arg.kind == HirKind::Error => {
                let mut tokens = hir.tokens(argument);
                match (tokens.next(), tokens.next()) {
                    (Some(name), Some(colon))
                        if name.kind == K::Ident && colon.kind == K::Colon =>
                    {
                        Some(name)
                    }
                    _ => continue,
                }
            }
            _ => continue,
        };
        match slots.argument(name) {
            ArgumentSlot::Named(name) => call_info.named(hir.name(name), active),
            ArgumentSlot::Positional(index) if active => call_info.active = Some(index),
            ArgumentSlot::Unknown if active => call_info.active = None,
            _ => {}
        }
    }
    if let Some(index) = call_info.active
        && index >= call_info.signature.parameters.len()
        && call_info
            .signature
            .parameters
            .last()
            .is_some_and(|parameter| matches!(parameter.binding, ParameterBinding::Rest(_)))
    {
        call_info.active = Some(call_info.signature.parameters.len() - 1);
    }
    // A trailing block projects an outer call sharing the inner argument list.
    let parent = call.parent.map(|id| hir.node(id).form);
    if children.is_some()
        || matches!(
            parent,
            Some(Form::Call { arguments: Some(outer), children: Some(_), .. })
                if arguments == Some(outer)
        )
    {
        call_info.supplied.insert("children");
    }
    call_info.positional = slots.next_position();
    Some(call_info)
}
