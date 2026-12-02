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
pub(super) fn hover_signature(signature: &Signature, summarized: &BTreeSet<&str>) -> String {
    let parameters: Vec<_> = signature
        .parameters
        .iter()
        .filter(|(name, _)| !summarized.contains(name.as_str()))
        .map(|(_, label)| label.as_str())
        .collect();
    let label = format!(
        "{} {}({}) -> {}",
        signature.prefix,
        signature.name,
        parameters.join(", "),
        signature.result
    );
    if label.chars().count() <= SIGNATURE_LINE_LIMIT || parameters.is_empty() {
        return label;
    }
    format!(
        "{} {}(\n    {},\n) -> {}",
        signature.prefix,
        signature.name,
        parameters.join(",\n    "),
        signature.result
    )
}
pub(super) fn external_hover(
    symbol: &ExternalSymbol,
    snapshot: &Snapshot,
    host: &HostIndex,
    aliases: &std::collections::BTreeMap<String, String>,
    name: &str,
) -> (String, usize) {
    let mut presented = symbol.clone();
    presented.ty = hover_type(&symbol.ty, aliases);
    if let Some(signature) = &mut presented.signature {
        signature.result = hover_type(&signature.result, aliases);
        for parameter in &mut signature.parameters {
            parameter.ty = hover_type(&parameter.ty, aliases);
        }
    }
    if !symbol.type_only
        && symbol.class.is_none()
        && let Some(signature) = external_signature(&presented, snapshot, host)
    {
        let summarized = summarized_properties(symbol, host);
        return (hover_signature(&signature, &summarized), summarized.len());
    }
    if symbol.signature.is_none()
        && symbol.namespace.is_none()
        && !symbol.type_only
        && symbol.class.is_none()
        && symbol
            .reference
            .as_deref()
            .and_then(|reference| source_symbol(snapshot, reference))
            .is_none()
    {
        return (
            property_label_using(symbol, host, |ty| hint_label(&hover_type(ty, aliases))),
            0,
        );
    }
    (external_label(&presented, snapshot, host, name), 0)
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
pub(super) fn property_group_summary(symbol: &ExternalSymbol, host: &HostIndex) -> String {
    let Some(declaration) = host.declaration(symbol) else {
        return String::new();
    };
    let summarized = summarized_properties(symbol, host);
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
    let member = symbol
        .reference
        .as_deref()
        .and_then(|reference| host.members.get(reference));
    let mutable = member.is_some_and(|member| member.write_type.is_some());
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
    if let Some(write) = member
        .and_then(|member| member.write_type.as_ref())
        .filter(|write| *write != &symbol.ty)
    {
        label.push_str(&format!("\n// Write type: {}", display(write)));
    }
    label
}
