//! Module declaration syntax becomes current-code locators in the shared ResumeTable.
use super::*;
use crate::lowering::{
    GlobalIdentity,
    project::{GlobalTarget, ProjectLinks},
};
use aside_vm::typed_data::TypeKey;
use std::mem::size_of;

#[derive(Debug)]
pub(crate) struct SourceState {
    target: GlobalTarget,
    key: String,
    fields: Vec<(String, String)>,
    span: TextRange,
}
#[derive(Debug)]
pub(crate) struct SourceRoot {
    target: GlobalTarget,
    key: String,
    span: TextRange,
}
fn static_target_form(
    m: &h::AnalyzedModule,
    node: h::NodeId,
    b: &mut Budget,
) -> Result<(), Box<Error>> {
    b.span = m.hir().node(node).span;
    if !matches!(
        m.hir().node(node).form,
        h::Form::Name { .. }
            | h::Form::Member {
                optional: false,
                chain: false,
                ..
            }
    ) {
        return Err(b.error(
            ErrorKind::Unsupported,
            "State and Root targets require static module declarations",
        ));
    }
    Ok(())
}
fn target(
    m: &h::AnalyzedModule,
    node: h::NodeId,
    module: bc::ModuleId,
    globals: &[GlobalIdentity],
    project: Option<&ProjectLinks>,
    b: &mut Budget,
) -> Result<GlobalTarget, Box<Error>> {
    static_target_form(m, node, b)?;
    if let Some(target) = project.and_then(|p| p.node(node)) {
        return Ok(target);
    }
    if let Some(symbol) = m.facts()[node.0 as usize].symbol {
        if let Some(target) = project.and_then(|p| p.symbol(symbol)) {
            return Ok(target);
        }
        if let Ok(index) = globals.binary_search_by_key(&symbol.0, |g| g.source.0) {
            return Ok(GlobalTarget {
                module,
                global: globals[index].global,
            });
        }
    }
    Err(b.error(
        ErrorKind::Unsupported,
        "State or Root target has no static module binding",
    ))
}
fn arguments(
    m: &h::AnalyzedModule,
    node: h::NodeId,
    third: Option<&str>,
    b: &mut Budget,
) -> Result<(h::NodeId, h::NodeId, Option<h::NodeId>), Box<Error>> {
    let h::Form::Call {
        arguments: Some(args),
        children: None,
        optional: false,
        chain: false,
        ..
    } = m.hir().node(node).form
    else {
        return Err(b.error(
            ErrorKind::Unsupported,
            "State and Root declarations require a direct call",
        ));
    };
    let mut slots = [None; 3];
    let mut positional = 0;
    for arg in m.hir().children(args) {
        let h::Form::Argument { name, value } = m.hir().node(arg).form else {
            return Err(b.error(
                ErrorKind::Unsupported,
                "State and Root declarations do not accept spread arguments",
            ));
        };
        let index = if let Some(name) = name {
            match m.hir().name(name.name.unwrap()) {
                "target" => 0,
                "key" => 1,
                name if Some(name) == third => 2,
                _ => {
                    return Err(b.error(
                        ErrorKind::Unsupported,
                        "unknown State or Root declaration argument",
                    ));
                }
            }
        } else {
            let index = positional;
            positional += 1;
            index
        };
        if index >= if third.is_some() { 3 } else { 2 } || slots[index].replace(value).is_some() {
            return Err(b.error(
                ErrorKind::Unsupported,
                "duplicate State or Root declaration argument",
            ));
        }
    }
    Ok((
        slots[0]
            .ok_or_else(|| b.error(ErrorKind::Unsupported, "State or Root target is required"))?,
        slots[1].ok_or_else(|| {
            b.error(
                ErrorKind::Unsupported,
                "stable State or Root key is required",
            )
        })?,
        slots[2],
    ))
}
fn state_field_keys(
    m: &h::AnalyzedModule,
    value: Option<h::NodeId>,
    b: &mut Budget,
) -> Result<Vec<(String, String)>, Box<Error>> {
    let mut fields = Vec::new();
    let Some(value) = value else {
        return Ok(fields);
    };
    b.span = m.hir().node(value).span;
    if m.hir().node(value).kind != h::HirKind::Object {
        return Err(b.error(
            ErrorKind::Unsupported,
            "State fields must be a literal field-key map",
        ));
    }
    for field in m.hir().children(value) {
        b.span = m.hir().node(field).span;
        let h::Form::Field { key, value } = m.hir().node(field).form else {
            return Err(b.error(
                ErrorKind::Unsupported,
                "State field-key maps do not accept spread",
            ));
        };
        let name = match key {
            h::FieldKey::Name(token) => b.string(m.hir().name(token.name.unwrap()))?,
            h::FieldKey::Expression(value) => literal(m, value, b)?,
        };
        let key = literal(m, value, b)?;
        b.push(&mut fields, (name, key))?;
    }
    Ok(fields)
}

fn module_markers(m: &h::AnalyzedModule) -> impl Iterator<Item = (h::NodeId, Intrinsic)> + '_ {
    m.hir().children(h::NodeId(0)).filter_map(|statement| {
        let h::Form::Statement { expression, .. } = m.hir().node(statement).form else {
            return None;
        };
        let intrinsic = m.facts()[expression.0 as usize].intrinsic?;
        matches!(intrinsic, Intrinsic::ResumeState | Intrinsic::ResumeRoot)
            .then_some((expression, intrinsic))
    })
}

fn check_placement(
    m: &h::AnalyzedModule,
    seen: &std::collections::BTreeSet<u32>,
    b: &mut Budget,
) -> Result<(), Box<Error>> {
    for (index, facts) in m.facts().iter().enumerate() {
        if matches!(
            facts.intrinsic,
            Some(Intrinsic::ResumeState | Intrinsic::ResumeRoot)
        ) && !seen.contains(&(index as u32))
        {
            b.span = m.hir().nodes[index].span;
            return Err(b.error(
                ErrorKind::Unsupported,
                "State and Root declarations must be standalone module statements",
            ));
        }
    }
    Ok(())
}

struct DeclarationMarker {
    expression: h::NodeId,
    intrinsic: Intrinsic,
    target: h::NodeId,
    key: h::NodeId,
    fields: Option<h::NodeId>,
}

fn parse_markers(
    m: &h::AnalyzedModule,
    b: &mut Budget,
    mut visit: impl FnMut(DeclarationMarker, &mut Budget) -> Result<(), Box<Error>>,
) -> Result<(), Box<Error>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut root = false;
    for (expression, intrinsic) in module_markers(m) {
        b.span = m.hir().node(expression).span;
        b.work(1)?;
        seen.insert(expression.0);
        let (target, key, fields) = arguments(
            m,
            expression,
            (intrinsic == Intrinsic::ResumeState).then_some("fields"),
            b,
        )?;
        visit(
            DeclarationMarker {
                expression,
                intrinsic,
                target,
                key,
                fields,
            },
            b,
        )?;
        if intrinsic == Intrinsic::ResumeRoot && std::mem::replace(&mut root, true) {
            b.span = m.hir().node(expression).span;
            return Err(b.error(ErrorKind::Unsupported, "a module can declare only one Root"));
        }
    }
    check_placement(m, &seen, b)
}

pub(super) fn check_source(m: &h::AnalyzedModule, b: &mut Budget) -> Result<(), Box<Error>> {
    parse_markers(m, b, |marker, b| {
        static_target_form(m, marker.target, b)?;
        b.span = m.hir().node(marker.key).span;
        literal(m, marker.key, b)?;
        state_field_keys(m, marker.fields, b)?;
        Ok(())
    })
}

pub(crate) fn collect(
    m: &h::AnalyzedModule,
    module: bc::ModuleId,
    globals: &[GlobalIdentity],
    project: Option<&ProjectLinks>,
    b: &mut Budget,
) -> Result<(Vec<SourceState>, Option<SourceRoot>), Box<Error>> {
    let mut states = Vec::new();
    let mut root = None;
    parse_markers(m, b, |marker, b| {
        let destination = target(m, marker.target, module, globals, project, b)?;
        b.span = m.hir().node(marker.key).span;
        let key = literal(m, marker.key, b)?;
        let span = m.hir().node(marker.expression).span;
        if marker.intrinsic == Intrinsic::ResumeState {
            let fields = state_field_keys(m, marker.fields, b)?;
            b.push(
                &mut states,
                SourceState {
                    target: destination,
                    key,
                    fields,
                    span,
                },
            )?;
        } else {
            root = Some(SourceRoot {
                target: destination,
                key,
                span,
            });
        }
        Ok(())
    })?;
    Ok((states, root))
}
fn root_state(
    program: &bc::VerifiedProgram,
    ty: bc::TypeId,
    root_key: &str,
    states: &mut Vec<r::StateDecl>,
    b: &mut Budget,
) -> Result<TypeKey, Box<Error>> {
    if let Some(state) = states.iter().find(|state| state.class.nominal == ty) {
        return Ok(state.key.clone());
    }
    let p = program.package();
    let bc::TypeDef::Named { module, name, .. } = p.types[ty.index()] else {
        return Err(b.error(
            ErrorKind::Unsupported,
            "Root parameter must use one direct State type",
        ));
    };
    let globals = &p.modules[module.index()].globals;
    b.work(globals.len() as u64)?;
    let global = globals
        .iter()
        .position(|global| global.name == name)
        .ok_or_else(|| b.error(ErrorKind::Unsupported, "Root State requires a module class"))?;
    let class = r::class_locator(program, module, bc::GlobalId(global as u32))
        .map_err(|e| b.error(ErrorKind::Unsupported, format!("Root State: {e}")))?;

    let suffix = ".state";
    let length = root_key.len() + suffix.len();
    b.work(length as u64)?;
    b.capacity(length)?;
    let mut name = String::new();
    name.try_reserve_exact(length)
        .map_err(|_| b.error(ErrorKind::Allocation, "Root State key reservation failed"))?;
    b.capacity(name.capacity() - length)?;
    name.push_str(root_key);
    name.push_str(suffix);
    for state in states.iter() {
        if b.compare(&state.key.name, &name)?.is_eq() {
            return Err(b.error(
                ErrorKind::Unsupported,
                format!("inferred Root State key {name:?} is already in use. Declare the Root class with state(Class, key)."),
            ));
        }
    }
    let key = TypeKey {
        module: String::new(),
        name: b.string(&name)?,
    };
    b.push(
        states,
        r::StateDecl {
            class,
            key: TypeKey {
                module: String::new(),
                name,
            },
            fields: Vec::new(),
        },
    )?;
    Ok(key)
}

pub(super) fn build(
    program: &bc::VerifiedProgram,
    modules: &[&Metadata],
    table: &mut r::ResumeTable,
    b: &mut Budget,
) -> Result<(), Box<Error>> {
    let p = program.package();
    for source in modules.iter().flat_map(|m| m.state_source.iter()) {
        b.span = source.span;
        let class = r::class_locator(program, source.target.module, source.target.global)
            .map_err(|e| b.error(ErrorKind::Unsupported, e.to_string()))?;
        let bc::Descriptor::Class(definition) =
            &p.functions[class.function.index()].descriptors[class.descriptor.index()]
        else {
            unreachable!()
        };
        b.work(definition.fields.len() as u64)?;
        let scratch =
            definition.fields.len() * (4 * (size_of::<&str>() + size_of::<bc::SymbolId>() + 64));
        b.capacity(scratch)?;
        let names = definition
            .fields
            .iter()
            .filter(|f| !f.is_static)
            .map(|f| (p.symbols[f.name.index()].as_str(), f.name))
            .collect::<std::collections::BTreeMap<_, _>>();
        let mut fields = Vec::new();
        for (name, key) in &source.fields {
            let field = *names.get(name.as_str()).ok_or_else(|| {
                b.error(
                    ErrorKind::Unsupported,
                    "State field override does not name a current field",
                )
            })?;
            let key = b.string(key)?;
            b.push(&mut fields, r::FieldKeyOverride { field, key })?;
        }
        drop(names);
        b.release_bytes(scratch);
        let key = TypeKey {
            module: String::new(),
            name: b.string(&source.key)?,
        };
        b.push(&mut table.states, r::StateDecl { class, key, fields })?;
    }
    for source in modules.iter().filter_map(|m| m.root_source.as_ref()) {
        b.span = source.span;
        if table.root.is_some() {
            return Err(b.error(
                ErrorKind::Unsupported,
                "a project can declare only one Root",
            ));
        }
        let function =
            r::static_global_function(program, source.target.module, source.target.global)
                .map_err(|e| {
                    b.error(
                        ErrorKind::Unsupported,
                        format!("Root requires a static module function: {e}"),
                    )
                })?;
        let signature = &p.signatures[p.functions[function.index()].signature.index()];
        let [parameter] = signature.parameters.as_slice() else {
            return Err(b.error(
                ErrorKind::Unsupported,
                "Root requires one State parameter with a default value",
            ));
        };
        let state = root_state(program, parameter.ty, &source.key, &mut table.states, b)?;
        table.root = Some(r::RootDecl {
            key: r::RootKey(b.string(&source.key)?),
            function,
            state,
        });
    }
    Ok(())
}
