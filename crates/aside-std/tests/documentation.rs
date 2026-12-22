pub mod support;
use aside_host::{aside_compiler, aside_vm};
use aside_vm::{RootOwner, bytecode as bc, executor::*};
use support::{Dispatch::ReadOnlyLeaves, ProgramFormat::Asb, Script, function_id};

#[test]
fn source_documentation_examples_execute_against_registered_signatures() {
    for entry in aside_std::documentation() {
        assert!(
            !entry.markdown.trim().is_empty(),
            "{} has no documentation",
            entry.contract.symbol
        );
        for example in aside_compiler::documentation::examples(entry.markdown) {
            let context = format!(
                "{} documentation line {}",
                entry.contract.symbol, example.line
            );
            let mut resolver = support::resolver();
            let analyzed = aside_compiler::analyze_module(
                example.source,
                &aside_compiler::AnalysisOptions {
                    hosts: aside_std::prelude(),
                    ..Default::default()
                },
                &mut resolver,
            )
            .unwrap();
            let module = analyzed
                .into_module()
                .unwrap_or_else(|error| panic!("{context}: {error:?}"));
            let script = Script::lower(&module);
            let (mut vm, library) = script.load(Asb, ReadOnlyLeaves, VmLimits::default());
            let main = function_id(vm.program(), "main");
            for function in [script.initializer, main] {
                let task = vm
                    .start(function, &[], RootOwner(1), bc::Context::Ordinary)
                    .unwrap();
                loop {
                    match vm.run_slice(task, SliceBudget::default(), || 0).unwrap() {
                        RunOutcome::HostCall(ticket) => {
                            assert!(
                                library.dispatch(&mut vm, ticket, 64).unwrap().is_some(),
                                "{context}"
                            );
                        }
                        RunOutcome::BudgetYield(_) => {}
                        RunOutcome::Returned(delivery) => {
                            vm.discard_delivery(delivery).unwrap();
                            break;
                        }
                        outcome => panic!("{context}: {outcome:?}"),
                    }
                }
            }
        }
    }
}

#[test]
fn generated_declarations_keep_validated_numbers_and_known_table_results_precise() {
    use aside_compiler::semantic::TypeHint;
    let api = aside_std::api();
    let contracts = aside_std::contracts();
    let mut math_functions = 0;
    for declaration in &api.functions {
        let symbol = aside_host::source::canonical(&declaration.symbol);
        if symbol.starts_with("std::math::") && !symbol.starts_with("std::math::curve") {
            math_functions += 1;
            let source = declaration.symbol.signature.as_ref().unwrap();
            let result = match symbol.as_str() {
                "std::math::to_int" => TypeHint::Int,
                "std::math::clamp" | "std::math::min" | "std::math::max" => {
                    aside_host::source::number()
                }
                _ => TypeHint::Float,
            };
            assert_eq!(source.result, result, "{symbol}");
            let runtime = contracts
                .iter()
                .find(|contract| contract.symbol == symbol)
                .unwrap();
            assert_eq!(
                source.parameters.len(),
                runtime.parameters.len(),
                "{symbol}"
            );
            for (author, abi) in source.parameters.iter().zip(&runtime.parameters) {
                assert_eq!(
                    author.ty,
                    aside_host::source::number(),
                    "{symbol}::{}",
                    author.name
                );
                assert_eq!(
                    abi.ty,
                    bc::BuiltinType::Any,
                    "Rust validates numeric inputs at the same runtime boundary"
                );
            }
        }
    }
    assert_eq!(math_functions, 27);
    assert_eq!(
        api.native("std::time::parts")
            .symbol
            .signature
            .as_ref()
            .unwrap()
            .result,
        TypeHint::Table
    );
    assert_eq!(
        api.native("std::random::pick")
            .symbol
            .signature
            .as_ref()
            .unwrap()
            .result,
        TypeHint::Any,
        "a selected sequence element retains its arbitrary type and identity"
    );
    let documents = api.documents("std");
    let generated = documents
        .documents
        .iter()
        .map(|document| document.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for signature in [
        "fn sin(value: int | float) -> float",
        "fn atan2(y: int | float, x: int | float) -> float",
        "fn hypot(x: int | float, y: int | float) -> float",
        "fn pow(base: int | float, exponent: int | float) -> float",
        "fn parts(timestamp: int, timezone: string | null = null) -> table",
    ] {
        assert!(
            generated.contains(signature),
            "missing {signature}: {generated}"
        );
    }
}
