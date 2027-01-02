use super::*;
use reel_ui::stage::NodeKind;

fn has_caption(vm: &Session, caption: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|node| matches!(&node.kind, NodeKind::Text(text) if &**text == caption))
}

#[test]
fn language_change_updates_ui_and_substitutes_each_argument_once() {
    let mut vm = models::prepared(
        r#"fn opening() {
        stage.replace(column {
            text(value: derive(|| tr("Hello {name}", id: "greet", params: {name: "{num}", num: 2})));
            text(value: derive(|| "[" + tr("phonetic") + tr("untranslated") + "]"));
            button("Switch", on_click: || localization.set_locale("zh-CN"));
        });
        narrator("ready");
    }"#,
    );
    let mut tables = crate::localization::Tables::default();
    let bytes = r#"["greet","{num}次，你好{name}"]
["Hello {name}","错"]
["phonetic",null]
["untranslated",""]"#
        .as_bytes();
    let mut feed = tables.index(
        "tl/zh.jsonl",
        bytes.len() as u64,
        std::sync::Arc::new(|_, _| unreachable!()),
    );
    for chunk in bytes.chunks(7) {
        feed(chunk).unwrap();
    }
    drop(feed);
    vm.set_translations(tables.into(), "en");
    models::drive(&mut vm, true);
    assert!(has_caption(&vm, "Hello {num}"));
    let button = stage_driver::button(&vm, "Switch");
    assert!(vm.click(button).unwrap());
    models::drive(&mut vm, true);
    assert!(has_caption(&vm, "2次，你好{num}"));
    assert!(has_caption(&vm, "[untranslated]"));
}

#[test]
fn paged_choices_resume_at_the_requested_label_and_return_the_original_key() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let mut data = b"[\"a\",\"Left\"]\n[\"b\",\"Right\"]\n[\"note\",null]\n".to_vec();
    data.resize((2 << 20) + 1, b' ');
    let mut tables = crate::localization::Tables::default();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let file = Arc::new(data);
    let source = file.clone();
    let read = move |at: u64, len| {
        if count.fetch_add(1, Ordering::Relaxed).is_multiple_of(2) {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        Ok(source[at as usize..at as usize + len].to_vec())
    };
    tables.index("tl/en.txt", file.len() as u64, Arc::new(read))(&file).unwrap();
    let mut vm = models::prepared(
        r#"fn opening() {
        if tr("note") != "" { throw "blank translation lost"; }
        let key = choose([{key:"a",label:"Go"}, {key:"b",label:"Go"}]);
        if key != "b" { throw "changed key"; }
    }"#,
    );
    vm.set_translations(tables.into(), "en");
    for _ in 0..100 {
        let run = Step::Run {
            devices: &mut None,
            budget: Default::default(),
            host_work: 32,
            locale: "en",
        };
        match vm.step(run, || 0).unwrap() {
            Progress::Interaction(_) => {
                let Some(crate::InteractionView::Choice(c)) = vm.reader().view().interaction else {
                    panic!()
                };
                assert_eq!(
                    [c.options()[0].label(), c.options()[1].label()],
                    ["Left", "Right"]
                );
                let action = InputAction::Select(c.options()[1].id().clone());
                vm.step(
                    Step::Read {
                        owner: vm.reader().root_owner(),
                        action,
                    },
                    || 0,
                )
                .unwrap();
            }
            Progress::Finished => {
                assert_eq!(reads.load(Ordering::Relaxed), 6);
                return;
            }
            Progress::Faulted(_) => panic!("{:?}", vm.fault()),
            _ => {}
        }
    }
    panic!("translation range did not resume");
}

#[test]
fn deferred_locales_load_lazily_on_demand_with_fallback_and_hash_verification() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let en_bytes = r#"["hello","Hello"]"#.as_bytes();
    let zh_bytes = r#"["hello","你好"]
["only_base","基础中文"]"#
        .as_bytes();
    let zh_cn_bytes = r#"["hello","简体你好"]"#.as_bytes();
    let ja_bytes = r#"["hello","こんにちは"]"#.as_bytes();

    let zh_reads = Arc::new(AtomicUsize::new(0));
    let zh_cn_reads = Arc::new(AtomicUsize::new(0));
    let ja_reads = Arc::new(AtomicUsize::new(0));

    let make_deferred_reader = |data: &'static [u8], counter: Arc<AtomicUsize>| {
        Arc::new(move |at: u64, len: usize| {
            // Return WouldBlock on every even call to simulate async chunked range fetches.
            if counter.fetch_add(1, Ordering::Relaxed).is_multiple_of(2) {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            Ok(data[at as usize..at as usize + len].to_vec())
        })
    };

    let mut tables = crate::localization::Tables::default();
    tables.index(
        "tl/en.jsonl",
        en_bytes.len() as u64,
        Arc::new(|_, _| unreachable!()),
    )(en_bytes)
    .unwrap();
    tables.defer(
        "tl/zh.jsonl",
        zh_bytes.len() as u64,
        16,
        Some(*blake3::hash(zh_bytes).as_bytes()),
        make_deferred_reader(zh_bytes, zh_reads.clone()),
        || panic!("valid translation invalidated"),
    );
    tables.defer(
        "tl/zh-CN.jsonl",
        zh_cn_bytes.len() as u64,
        16,
        Some(*blake3::hash(zh_cn_bytes).as_bytes()),
        make_deferred_reader(zh_cn_bytes, zh_cn_reads.clone()),
        || panic!("valid translation invalidated"),
    );
    tables.defer(
        "tl/ja.jsonl",
        ja_bytes.len() as u64,
        16,
        Some(*blake3::hash(ja_bytes).as_bytes()),
        make_deferred_reader(ja_bytes, ja_reads.clone()),
        || panic!("valid translation invalidated"),
    );

    assert!(crate::localization::matches_locale("zh-CN", "zh-CN"));
    assert!(crate::localization::matches_locale("zh", "zh-CN"));
    assert!(!crate::localization::matches_locale("ja", "zh-CN"));

    let mut vm = models::prepared(
        r#"fn opening() {
        if tr("hello") != "Hello" { throw "en mismatch"; }
        narrator("after-en");
        localization.set_locale("zh-CN");
        if tr("hello") != "简体你好" { throw "zh-CN exact mismatch"; }
        if tr("only_base") != "基础中文" { throw "zh base fallback mismatch"; }
        if tr("hello", locale: "ja") != "こんにちは" { throw "ja explicit locale mismatch"; }
    }"#,
    );
    vm.set_translations(tables.into(), "en");

    // Step until the first narrator interaction ("after-en"): inactive locales must have 0 reads!
    let mut saw_interaction = false;
    for _ in 0..32 {
        let run = Step::Run {
            devices: &mut None,
            budget: Default::default(),
            host_work: 32,
            locale: "en",
        };
        match vm.step(run, || 0).unwrap() {
            Progress::Interaction(id) => {
                saw_interaction = true;
                assert_eq!(zh_reads.load(Ordering::Relaxed), 0);
                assert_eq!(zh_cn_reads.load(Ordering::Relaxed), 0);
                assert_eq!(ja_reads.load(Ordering::Relaxed), 0);
                for _ in 0..2 {
                    vm.step(
                        Step::Read {
                            owner: vm.reader().root_owner(),
                            action: InputAction::Advance(id),
                        },
                        || 0,
                    )
                    .unwrap();
                }
                break;
            }
            Progress::Faulted(_) => panic!("{:?}", vm.fault()),
            _ => {}
        }
    }
    assert!(
        saw_interaction,
        "expected narrator pause before locale switch"
    );

    // Drive remaining script through deferred zh-CN, zh fallback, and explicit ja lookup.
    for _ in 0..200 {
        let run = Step::Run {
            devices: &mut None,
            budget: Default::default(),
            host_work: 32,
            locale: "en",
        };
        match vm.step(run, || 0).unwrap() {
            Progress::Interaction(id) => {
                vm.step(
                    Step::Read {
                        owner: vm.reader().root_owner(),
                        action: InputAction::Advance(id),
                    },
                    || 0,
                )
                .unwrap();
            }
            Progress::Finished => {
                assert!(zh_cn_reads.load(Ordering::Relaxed) > 0);
                assert!(zh_reads.load(Ordering::Relaxed) > 0);
                assert!(ja_reads.load(Ordering::Relaxed) > 0);
                return;
            }
            Progress::Faulted(_) => panic!("{:?}", vm.fault()),
            _ => {}
        }
    }
    panic!("deferred locale script did not finish");
}

#[test]
fn deferred_locale_digest_mismatch_faults_on_lookup() {
    use std::sync::Arc;

    let bytes = r#"["hello","こんにちは"]"#.as_bytes();
    let wrong_hash = [0xAAu8; 32];
    let invalidated = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = invalidated.clone();
    let mut tables = crate::localization::Tables::default();
    tables.defer(
        "tl/ja.jsonl",
        bytes.len() as u64,
        1024,
        Some(wrong_hash),
        Arc::new(move |at, len| Ok(bytes[at as usize..at as usize + len].to_vec())),
        move || flag.store(true, std::sync::atomic::Ordering::Relaxed),
    );
    let mut vm = models::prepared(
        r#"fn opening() {
        let _ = tr("hello", locale: "ja");
    }"#,
    );
    vm.set_translations(tables.into(), "en");
    for _ in 0..16 {
        let run = Step::Run {
            devices: &mut None,
            budget: Default::default(),
            host_work: 32,
            locale: "en",
        };
        if let Err(err) = vm.step(run, || 0) {
            assert!(invalidated.load(std::sync::atomic::Ordering::Relaxed));
            let msg = format!("{err:?}");
            assert!(
                msg.contains("Translation digest mismatch"),
                "unexpected error: {msg}"
            );
            return;
        }
    }
    panic!("expected digest mismatch error for corrupt deferred locale");
}
