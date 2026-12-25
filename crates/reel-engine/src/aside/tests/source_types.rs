use super::*;
use aside_compiler::semantic::TypeHint;

#[test]
fn binding_intrinsics_have_source_declarations_without_native_abi() {
    use aside_compiler::semantic::Intrinsic;
    let api = source::api();
    for (name, intrinsic, parameter, result) in [
        (
            "bind",
            Intrinsic::Bind,
            "property",
            TypeHint::Named("binding".into()),
        ),
        ("value_of", Intrinsic::ValueOf, "value", TypeHint::Any),
    ] {
        let symbol = format!("reel::{name}");
        let declaration = api.native(&symbol);
        let signature = declaration.symbol.signature.as_ref().unwrap();
        assert_eq!(signature.parameters[0].name, parameter);
        assert_eq!(signature.result, result);
        assert_eq!(declaration.symbol.intrinsic, Some(intrinsic));
        assert!(!declaration.documentation.is_empty());
        assert!(
            !source::contracts()
                .iter()
                .any(|native| native.symbol == symbol)
        );
    }
    source::compile_module(
        "use reel::{bind as reference, value_of as read}; fn main() {let state = model({value: 42}); read(reference(state.value))}",
        "main",
        "src/main.aside",
        1,
    )
    .unwrap();
}

#[test]
fn registered_host_types_reject_missing_members_during_compilation() {
    for code in [
        "fn main(){let label=text(\"Hello\");label.font_szie=24;}",
        "fn main(){let other=stack();other.saturation=0;}",
        "fn main(){let portrait=layered_image([]);portrait.saturaton=0;}",
        "use reel::types::TextNode; fn edit(label:TextNode|null){label?.missing();}",
    ] {
        let error = source::compile_module(code, "main", "src/main.aside", 1)
            .err()
            .expect("missing members must fail compilation");
        assert!(error.to_string().contains("unknown member"), "{error}");
    }
    source::compile_module(
        "fn main(){let label=text(\"Hello\");label.font_size=24;}",
        "main",
        "src/main.aside",
        1,
    )
    .unwrap();
}

#[test]
fn callable_annotations_pass_functions_and_bound_methods_to_real_host_callbacks() {
    use crate::aside::transitions::{TransitionAcceptance, TransitionPhase};
    for annotation in ["closure", "fn()->null"] {
        for callback in [
            "plain",
            "Scene().change",
            "||{game.record(\"closure\");null}",
        ] {
            let code = format!(
                r#"
            fn plain()->null {{game.record("plain");null}}
            class Scene {{fn change(self)->null {{game.record("bound");null}}}}
            fn run(change:{annotation}) {{stage.transition(change,duration:0);}}
            fn start(entry:{annotation}) {{game.start(entry);}}
            fn opening() {{
                let callback:{annotation}={callback};
                run(callback);
                if game.history().len()!=1 {{throw "callback was not invoked exactly once";}}
            }}
        "#
            );

            let mut vm = models::prepared(&code);
            models::drive(&mut vm, false);
            let view = vm
                .transition_views()
                .next()
                .expect("transition awaits final presentation");
            assert_eq!(view.phase(), TransitionPhase::FinalPending);
            let receipt = view.receipt(vm.presentation_request());
            assert_eq!(
                vm.accept_transition(receipt, vm.logical_time()).unwrap(),
                TransitionAcceptance::Finished,
            );
            models::drive(&mut vm, false);
            assert!(vm.task().is_none());
            assert!(vm.transition_views().next().is_none());
        }
    }
}
