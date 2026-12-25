//! Real Function bindings survive source lowering, release ASB and engine admission.
use aside_compiler::semantic::SourceModule;
use reel_package::{self as package, EffectProducts, ErrorKind};
use std::{collections::BTreeMap, sync::Arc};

const SHADER: &str = r#"
pub fn reveal(pixel, progress: float = 0.25) -> float {
    let (r, g, b, a) = pixel.sample(pixel.uv);
    if progress > 0.5 { return a; }
    r * progress
}
pub fn tint(pixel, amount: float = 0.2) -> (float, float, float, float) {
    let (r, g, b, a) = pixel.sample(pixel.uv);
    (r * amount, g, b, a)
}
"#;

fn checked(shader: &str, alias: &str) -> reel_cli::Checked {
    let source = format!(
        r#"
use game::shader::{{reveal as {alias}, tint}};
use reel::{{effect as prepare}};
fn main() {{
    let first = prepare({alias}, {{progress: 0.4}});
    let second = prepare(function: {alias}, params: {{progress: 0.7}});
    let color = effect(tint, {{amount: 0.3}});
}}
"#
    );
    reel_cli::check_sources(
        &[
            SourceModule {
                canonical_path: "game::main".into(),
                source_path: Some("src/main.aside".into()),
                version: "1".into(),
                source: source.into(),
            },
            SourceModule {
                canonical_path: "game::shader".into(),
                source_path: Some("src/shader.aside".into()),
                version: "1".into(),
                source: shader.into(),
            },
        ],
        &BTreeMap::new(),
    )
    .unwrap()
}

#[test]
fn source_function_bindings_survive_debug_release_and_reencoding() {
    let checked = checked(SHADER, "edge");
    assert_eq!(checked.effects.bindings().len(), 2);
    assert_eq!(checked.effects.definitions().len(), 2);
    for profile in [
        reel_cli::BuildProfile::Debug,
        reel_cli::BuildProfile::Release,
    ] {
        let artifact = reel_cli::build_with_profile(&checked, Some("main::main"), profile).unwrap();
        let package = package::decode(&artifact.bytes, Default::default()).unwrap();
        assert_eq!(package.effects().bindings.len(), 2);
        for binding in &package.effects().bindings {
            let function = &package.program().package().functions[binding.function as usize];
            assert_eq!(function.module.0, binding.module);
            assert_eq!(
                checked
                    .effects
                    .get(aside_vm::bytecode::FunctionId(binding.function))
                    .unwrap()
                    .id,
                package.effects().definitions[binding.definition as usize].id
            );
        }
        let distribution = package::distribution::Distribution {
            game_id: "effect-test".into(),
            volumes: vec![],
            text: None,
            resources: vec![],
            catalogs: BTreeMap::new(),
            loose: Some(package::distribution::LooseResources::Project),
            vita_script_memory_mib: None,
        };
        let rebound = package::encode(
            &package.program().encode(Default::default()).unwrap(),
            package.metadata(),
            Some(&distribution),
            package.effects(),
            Default::default(),
        )
        .unwrap();
        let decoded = package::decode(&rebound, Default::default()).unwrap();
        assert_eq!(decoded.effects(), package.effects());
        let story = reel_player::distribution::story_from_package(decoded).unwrap();
        for binding in checked.effects.bindings() {
            let restored = story.effects.get(binding.function).unwrap();
            assert_eq!(restored.id, binding.definition.id);
            assert!(Arc::ptr_eq(
                restored,
                story.effects.by_id(restored.id).unwrap()
            ));
        }
        for definition in checked.effects.definitions() {
            let restored = story
                .effects
                .definitions()
                .find(|other| other.id == definition.id)
                .unwrap();
            assert_eq!(restored.program, definition.program);
        }
    }
}

#[test]
fn package_and_engine_validate_distinct_effect_boundaries() {
    let checked = checked(SHADER, "edge");
    let artifact = reel_cli::build(&checked, Some("main::main")).unwrap();
    let loaded = package::decode(&artifact.bytes, Default::default()).unwrap();
    let bytecode = loaded.program().encode(Default::default()).unwrap();
    let encode = |products: &EffectProducts| {
        package::encode(
            &bytecode,
            loaded.metadata(),
            None,
            products,
            Default::default(),
        )
    };
    let mut reversed = loaded.effects().clone();
    reversed.definitions.reverse();
    for binding in &mut reversed.bindings {
        binding.definition = reversed.definitions.len() as u32 - 1 - binding.definition;
    }
    let story = reel_player::distribution::decode_story(&encode(&reversed).unwrap()).unwrap();
    for binding in checked.effects.bindings() {
        assert_eq!(
            story.effects.get(binding.function).unwrap().id,
            binding.definition.id
        );
    }
    let reject = |change: fn(&mut EffectProducts), reason| {
        let mut products = loaded.effects().clone();
        change(&mut products);
        assert_eq!(encode(&products).unwrap_err().kind, reason);
    };
    reject(|p| p.bindings[0].module = u32::MAX, ErrorKind::Metadata);
    reject(|p| p.bindings[0].definition = u32::MAX, ErrorKind::Metadata);
    reject(
        |p| p.bindings.push(p.bindings[0].clone()),
        ErrorKind::Metadata,
    );
    reject(|p| p.definitions[0].id[0] ^= 1, ErrorKind::Integrity);
    reject(
        |p| p.definitions[0] = p.definitions[1].clone(),
        ErrorKind::Metadata,
    );
    reject(|p| p.bindings.clear(), ErrorKind::Metadata);
    let mut products = loaded.effects().clone();
    products.definitions[0].bytes = b"REELFXD1\xff\xff\xff\xff\x0f".to_vec();
    let hex = package::digest(&products.definitions[0].bytes);
    products.definitions[0].id =
        std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap());
    let bytes = encode(&products).unwrap();
    let container = package::decode(&bytes, Default::default()).unwrap();
    assert!(
        reel_player::distribution::story_from_package(container).is_err(),
        "typed admission must reject malformed opaque IR before publication"
    );
}
