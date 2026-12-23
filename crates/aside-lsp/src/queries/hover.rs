//! Hover labels and named property summaries.
use super::*;

pub(super) fn hover_type_aliases(
    module: EditorModule<'_>,
    offset: usize,
    host: &HostIndex,
) -> std::collections::BTreeMap<String, String> {
    let mut aliases = std::collections::BTreeMap::new();
    for id in visible(module, offset) {
        let Some(symbol) = external(module, None, Some(id)).filter(|symbol| symbol.type_only)
        else {
            continue;
        };
        let (Some(reference), TypeHint::Named(canonical)) =
            (symbol.reference.as_deref(), &symbol.ty)
        else {
            continue;
        };
        let Some(export) = &reference.export else {
            continue;
        };
        if format!("{}::{export}", reference.module) != *canonical
            || !host.declarations.contains_key(reference)
        {
            continue;
        }
        let name = module
            .hir()
            .name(module.symbols()[id.0 as usize].name)
            .to_owned();
        aliases
            .entry(canonical.clone())
            .and_modify(|alias: &mut String| {
                if (name.chars().count(), &name) < (alias.chars().count(), alias) {
                    alias.clone_from(&name);
                }
            })
            .or_insert(name);
    }
    aliases
}
pub(super) fn hover_type(
    ty: &TypeHint,
    aliases: &std::collections::BTreeMap<String, String>,
) -> TypeHint {
    match ty {
        TypeHint::Named(name) => TypeHint::Named(aliases.get(name).unwrap_or(name).clone()),
        TypeHint::TypedArray(item) => TypeHint::TypedArray(Box::new(hover_type(item, aliases))),
        TypeHint::Tuple(types) => {
            TypeHint::Tuple(types.iter().map(|ty| hover_type(ty, aliases)).collect())
        }
        TypeHint::Union(types) => {
            TypeHint::Union(types.iter().map(|ty| hover_type(ty, aliases)).collect())
        }
        TypeHint::Record(fields) => TypeHint::Record(
            fields
                .iter()
                .map(|(name, ty)| (name.clone(), hover_type(ty, aliases)))
                .collect(),
        ),
        TypeHint::OptionalField(ty) => TypeHint::OptionalField(Box::new(hover_type(ty, aliases))),
        TypeHint::Callable(parameters, result) => TypeHint::Callable(
            parameters
                .iter()
                .map(|ty| hover_type(ty, aliases))
                .collect(),
            Box::new(hover_type(result, aliases)),
        ),
        _ => ty.clone(),
    }
}
pub(super) fn external_hover(
    symbol: &ExternalSymbol,
    snapshot: &Snapshot,
    host: &HostIndex,
    aliases: &std::collections::BTreeMap<String, String>,
    name: &str,
) -> (String, Option<String>, String) {
    let display = |ty: &TypeHint| hint_label(&hover_type(ty, aliases));
    let signature = external_signature(symbol, snapshot, host, display);
    let summarized = summarized_properties(symbol, host);
    let groups = property_group_summary(symbol, host, &summarized);
    if !symbol.type_only
        && symbol.class.is_none()
        && let Some(signature) = signature
    {
        let (label, docs) = signature.hover(&summarized);
        let extra = if summarized.is_empty() {
            groups
        } else {
            format!(
                "\n\nAdditional named properties: {}. Use named-argument completion or Go to Definition.{groups}",
                summarized.len()
            )
        };
        return (label, docs, extra);
    }
    let label = if symbol.signature.is_none()
        && symbol.namespace.is_none()
        && !symbol.type_only
        && symbol.class.is_none()
        && symbol
            .reference
            .as_deref()
            .and_then(|reference| source_symbol(snapshot, reference))
            .is_none()
    {
        property_label_using(symbol, host, display)
    } else {
        external_label(symbol, name, snapshot, host, signature.as_ref())
    };
    let docs = match signature {
        Some(signature) => signature.markdown,
        None => external_docs(symbol, snapshot, host),
    };
    (label, docs, groups)
}
pub(super) fn summarized_properties<'a>(
    symbol: &'a ExternalSymbol,
    host: &HostIndex,
) -> BTreeSet<&'a str> {
    let property_names = host
        .declaration(symbol)
        .map(|declaration| {
            declaration
                .property_parameters
                .iter()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    symbol
        .signature
        .as_ref()
        .into_iter()
        .flat_map(|signature| &signature.parameters)
        .filter(|parameter| parameter.default && property_names.contains(parameter.name.as_str()))
        .map(|parameter| parameter.name.as_str())
        .collect()
}
pub(super) fn property_group_summary(
    symbol: &ExternalSymbol,
    host: &HostIndex,
    summarized: &BTreeSet<&str>,
) -> String {
    let Some(declaration) = host.declaration(symbol) else {
        return String::new();
    };
    declaration
        .property_groups
        .iter()
        .filter_map(|group| {
            let names = group
                .parameters
                .iter()
                .filter(|name| summarized.contains(name.as_str()))
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>();
            (!names.is_empty()).then(|| format!("\n\n{}: {}.", group.name, names.join(", ")))
        })
        .collect()
}
pub(super) fn property_label(symbol: &ExternalSymbol, host: &HostIndex) -> String {
    property_label_using(symbol, host, hint_label)
}
fn property_label_using(
    symbol: &ExternalSymbol,
    host: &HostIndex,
    display: impl Fn(&TypeHint) -> String,
) -> String {
    if symbol.type_only {
        return format!("class {}", symbol.name);
    }
    let write_type = symbol
        .reference
        .as_deref()
        .and_then(|reference| host.member_writes.get(reference))
        .and_then(Option::as_ref);
    let mutable = write_type.is_some();
    let default = host
        .declaration(symbol)
        .and_then(|declaration| declaration.property_default.as_deref())
        .map(|value| format!(" = {value}"))
        .unwrap_or_default();
    let mut label = format!(
        "let {}{}: {}{default}",
        if mutable { "mut " } else { "" },
        symbol.name,
        display(&symbol.ty)
    );
    if let Some(write) = write_type.filter(|write| *write != &symbol.ty) {
        label.push_str(&format!("\n// Write type: {}", display(write)));
    }
    label
}
