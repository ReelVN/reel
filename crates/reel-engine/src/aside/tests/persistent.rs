use super::*;
use crate::aside::data::DataDocument;
use crate::aside::saves::{SaveOperation, SaveResult};

#[test]
fn persistent_read_keeps_the_first_response_while_rebuilding_the_value() {
    let code = r#"fn opening() {
        let data = await persistent.read("progress", default: "missing");
        if data[0] != 17 { throw "lost the accepted progress"; }
    }"#;
    let mut vm = models::prepared(code);
    let roots = vm.vm.heap().stats().roots;
    models::drive(&mut vm, false);
    let request = vm.take_save_request().unwrap();
    let data = |byte| SaveResult::Data(Some(DataDocument::from_bytes(vec![byte]).into()));
    assert!(vm.complete_save_request(request.id, data(17)).unwrap());
    vm.maintain_save_results(1).unwrap();
    assert!(vm.save_results_pending());
    assert!(
        !vm.complete_save_request(request.id, SaveResult::Failed("late error".into()))
            .unwrap()
    );
    assert!(!vm.complete_save_request(request.id, data(99)).unwrap());

    collect(&mut vm);
    vm.maintain_save_results(64).unwrap();
    assert!(!vm.save_results_pending());
    assert!(
        !vm.complete_save_request(request.id, SaveResult::Data(None))
            .unwrap()
    );
    models::drive(&mut vm, false);
    assert!(vm.task().is_none());
    assert_eq!(vm.vm.heap().stats().roots, roots);
}

#[test]
fn instance_records_preserve_inherited_data_aliases_cycles_and_model_values() {
    let code = r#"
        class Base {
            let revision: int = 1;
            static let code = || null;
            fn label(self) { "code" }
        }
        class Settings: Base {
            let mut volume: float = 0.8;
            let flags: dict = {};
            let mut rows: array = [];
            let mut alias: array = [];
            let mut parent = null;
            fn init(self, record: dict | null = null) {
                if record != null { self.volume = record.volume; }
            }
        }
        fn opening() {
            let original = Settings();
            original.rows = [original];
            original.alias = original.rows;
            original.parent = original;
            let state = model(original);
            state.volume = 0.6;
            for i in 0..24 { state.flags[f"unlock{i}"] = i; }
            await persistent.write("settings", state);
            let record = await persistent.read("settings");
            if record.revision != 1 || record.volume != 0.6 { throw "field values"; }
            for i in 0..24 {
                if record.flags.get(f"unlock{i}") != i { throw "unreachable key"; }
            }
            if record.rows != record.alias || record.rows[0] != record || record.parent != record {
                throw "data graph identity";
            }
            if record.has_own("code") || record.has_own("label") { throw "executable members"; }
            let loaded = model(Settings(record));
            if loaded.volume != 0.6 || loaded.label() != "code" { throw "typed reconstruction"; }
            true
        }
    "#;

    let mut vm = models::prepared(code);
    let mut stored = None;
    let mut writes = 0;
    loop {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(1))
                    .unwrap();
                collect(&mut vm);
            }
            RunOutcome::Returned(id) => {
                assert_eq!(vm.vm.delivery_value(id).unwrap().as_bool(), Some(true));
                vm.discard_delivery().unwrap();
                break;
            }
            RunOutcome::Waiting(_) => {}
            other => panic!("record round trip: {other:?}"),
        }
        while let Some(request) = vm.take_save_request() {
            let result = match request.operation {
                SaveOperation::WriteData { key, data } => {
                    assert_eq!(key, "settings");
                    let mut bytes = Vec::new();
                    data.write_to(&mut bytes).unwrap();
                    stored = Some(std::sync::Arc::new(DataDocument::decode(&bytes).unwrap()));
                    writes += 1;
                    SaveResult::Done
                }
                SaveOperation::ReadData { key } => {
                    assert_eq!(key, "settings");
                    SaveResult::Data(stored.clone())
                }
                other => panic!("unexpected storage request: {other:?}"),
            };
            assert!(vm.complete_save_request(request.id, result).unwrap());
        }
        vm.maintain_save_results(1).unwrap();
    }
    assert_eq!(writes, 1);
}
