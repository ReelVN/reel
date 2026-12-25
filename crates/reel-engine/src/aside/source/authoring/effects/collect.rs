//! Discover effect entries through resolved calls while preserving ordinary lowering.
use super::*;
use aside_compiler::lowering;
use std::collections::HashSet;

pub(in crate::aside::source::authoring) fn collect_registered(
    modules: &[EditorModule<'_>],
    selected: &[lowering::BranchSelection],
) -> Result<Vec<CompiledEffect>, EffectDiagnostic> {
    let native = super::super::contract("reel::effect")
        .expect("effect is registered")
        .reference();
    let mut entries = HashSet::new();
    let mut output = Vec::new();
    for ((module_index, module), selected) in modules.iter().enumerate().zip(selected) {
        for (index, node) in module.hir().nodes.iter().enumerate() {
            if !selected.contains(h::NodeId(index as u32)) {
                continue;
            }
            let Form::Call {
                callee,
                arguments,
                children,
                ..
            } = node.form
            else {
                continue;
            };
            if module.canonical_reference(callee) != Some(&native) {
                continue;
            }
            let error = |span, message: &str| EffectDiagnostic {
                module: module_index,
                span,
                message: message.into(),
            };
            if children.is_some() {
                return Err(error(node.span, "effect does not accept a children block"));
            }
            let mut function = None;
            let mut positional = 0;
            for argument in arguments
                .into_iter()
                .flat_map(|arguments| module.hir().children(arguments))
            {
                let Form::Argument { name, value } = module.hir().node(argument).form else {
                    return Err(error(
                        module.hir().node(argument).span,
                        "effect requires an explicit static function argument",
                    ));
                };
                let name = if let Some(name) = name {
                    module.hir().name(name.name.unwrap())
                } else {
                    let name = ["function", "params"]
                        .get(positional)
                        .copied()
                        .unwrap_or("");
                    positional += 1;
                    name
                };
                if name == "function" && function.replace(value).is_some() {
                    return Err(error(node.span, "duplicate effect function argument"));
                }
            }
            let function =
                function.ok_or_else(|| error(node.span, "effect requires a function"))?;
            let entry =
                resolve_effect_function(modules, module_index, function).ok_or_else(|| {
                    error(
                        module.hir().node(function).span,
                        "effect requires a statically resolved function without captures",
                    )
                })?;
            if entries.insert(entry) {
                output.push(compile_effect(modules, entry)?);
            }
        }
    }
    Ok(output)
}

pub(in crate::aside::source::authoring) fn bind<'a>(
    entries: Vec<CompiledEffect>,
    program: &aside_vm::bytecode::VerifiedProgram,
    metadata: impl Fn(usize) -> &'a lowering::Metadata,
) -> Result<EffectProducts, EffectProductError> {
    let mut products = EffectProducts::default();
    for entry in entries {
        let module = metadata(entry.entry.module);
        if let Some(function) = module.functions[entry.entry.function.0 as usize].output {
            products.insert(program, function, entry.program, entry.mask)?;
        }
    }
    Ok(products)
}
