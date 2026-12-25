use super::*;
use crate::localization::{Catalog, CatalogLoader};
use reel_ui::stage::{NodeId, NodeKind};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

// External-resource fixtures obtain the actual compiler identities. The author
// calls below use source text; no test reimplements the content hashing scheme.
fn fixture_catalog(text: &str) -> String {
    static KEYS: std::sync::OnceLock<HashMap<&'static str, Vec<String>>> =
        std::sync::OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        let mut keys: HashMap<_, Vec<_>> = HashMap::new();
        for (entry, original, params) in [
            ("hello", "你好", false),
            ("hello", "原文", false),
            ("hello", "source", false),
            ("base", "base source", false),
            ("count", "{ $n } 条消息", true),
            ("name", "Hello, { $name }!", true),
        ] {
            let code = format!(
                "fn fixture() {{ tr({original:?}{}); }}",
                if params { ", params: {}" } else { "" }
            );
            let compiled =
                source::compile_module(&code, "catalog_fixture", "catalog_fixture", 1).unwrap();
            keys.entry(entry)
                .or_default()
                .push(compiled.catalogs.messages[0].key.clone());
        }
        keys
    });
    let mut result = String::new();
    let mut current = None;
    let mut body = String::new();
    let flush = |current: Option<&str>, body: &str, result: &mut String| {
        if let Some(current) = current {
            if let Some(aliases) = keys.get(current) {
                for key in aliases {
                    result.push_str(key);
                    result.push_str(" =");
                    result.push_str(body);
                }
            } else {
                result.push_str(current);
                result.push_str(" =");
                result.push_str(body);
            }
        }
    };
    for line in text.split_inclusive('\n') {
        if !line.starts_with(char::is_whitespace)
            && let Some((name, value)) = line.split_once(" =")
        {
            flush(current, &body, &mut result);
            current = Some(name);
            body.clear();
            body.push_str(value);
        } else {
            body.push_str(line);
        }
    }
    flush(current, &body, &mut result);
    result
}

#[derive(Default)]
struct Loader {
    next: u64,
    pending: HashMap<u64, Result<Catalog, String>>,
    cancelled: Rc<RefCell<Vec<u64>>>,
}
impl CatalogLoader for Loader {
    fn resolve(&self, _locale: &str) -> Option<&str> {
        None
    }
    fn load(&mut self, locale: &str, source: &str) -> Result<u64, String> {
        self.next += 1;
        let text = match source {
            "valid.ftl" => {
                "hello = Hello\ncount = { $n ->\n [one] One\n *[other] { $n } messages\n }\nname = Hello, { $name }!\n"
            }
            "broken.ftl" => "hello = {\n",
            "pending.ftl" => return Ok(self.next),
            _ => return Err("missing catalog".into()),
        };
        self.pending.insert(
            self.next,
            Catalog::parse(locale, source, fixture_catalog(text)),
        );
        Ok(self.next)
    }
    fn poll(&mut self, id: u64) -> Option<Result<Catalog, String>> {
        self.pending.remove(&id)
    }
    fn cancel(&mut self, id: u64) {
        self.cancelled.borrow_mut().push(id);
        self.pending.remove(&id);
    }
}
fn click(vm: &mut Session, label: &str) -> NodeId {
    let id = stage_driver::button(vm, label);
    assert!(vm.click(id).unwrap());
    models::drive(vm, true);
    id
}

#[test]
fn cancellation_retires_catalog_request_and_prevents_late_publication() {
    let mut vm = models::prepared(
        "fn opening() { localization.load(\"en\", \"pending.ftl\"); throw \"resumed cancelled load\"; }",
    );
    let cancelled = Rc::new(RefCell::new(Vec::new()));
    vm.set_catalog_loader(Box::new(Loader {
        cancelled: cancelled.clone(),
        ..Default::default()
    }))
    .unwrap();
    models::drive(&mut vm, true);
    assert!(vm.localization_pending());
    assert!(vm.set_catalog_loader(Box::<Loader>::default()).is_err());
    vm.revoke(&mut None).unwrap();
    assert_eq!(&*cancelled.borrow(), &[1]);
    assert!(!vm.localization_pending());
    assert!(!vm.maintain_localization().unwrap());
}

#[derive(Default)]
struct CatalogRequests {
    started: Vec<(u64, String, String)>,
    cancelled: Vec<u64>,
    ready: HashMap<u64, Result<Catalog, String>>,
    text: HashMap<String, String>,
    held: HashSet<String>,
}
impl CatalogRequests {
    fn release(&mut self, source: &str) {
        self.held.remove(source);
        for (id, locale, key) in &self.started {
            if key == source {
                self.ready.insert(
                    *id,
                    Catalog::parse(locale, source, self.text[source].clone()),
                );
            }
        }
    }
}
struct IndexedLoader {
    index: HashMap<String, String>,
    requests: Rc<RefCell<CatalogRequests>>,
}
impl CatalogLoader for IndexedLoader {
    fn resolve(&self, locale: &str) -> Option<&str> {
        self.index.get(locale).map(String::as_str)
    }
    fn load(&mut self, locale: &str, source: &str) -> Result<u64, String> {
        let mut requests = self.requests.borrow_mut();
        let text = requests
            .text
            .get(source)
            .ok_or_else(|| format!("missing catalog {source}"))?
            .clone();
        let id = requests.started.len() as u64 + 1;
        requests.started.push((id, locale.into(), source.into()));
        if !requests.held.contains(source) {
            requests
                .ready
                .insert(id, Catalog::parse(locale, source, text));
        }
        Ok(id)
    }
    fn poll(&mut self, id: u64) -> Option<Result<Catalog, String>> {
        self.requests.borrow_mut().ready.remove(&id)
    }
    fn cancel(&mut self, id: u64) {
        let mut requests = self.requests.borrow_mut();
        requests.cancelled.push(id);
        requests.ready.remove(&id);
    }
}
fn indexed_loader(held: &[&str]) -> (Box<IndexedLoader>, Rc<RefCell<CatalogRequests>>) {
    let entries = [
        ("en", "en.ftl", "hello = Hello\nbase = Base\n"),
        ("en-US", "us.ftl", "hello = Howdy\n"),
        ("fr", "fr.ftl", "hello = Bonjour\nbase = Français\n"),
        ("fr-FR", "france.ftl", "hello = Salut\n"),
        ("de", "de.ftl", "hello = Hallo\n"),
        ("es", "es.ftl", "hello = Hola\n"),
        ("es-MX", "broken.ftl", "hello = {\n"),
    ];
    let index = entries
        .iter()
        .map(|(locale, source, _)| (locale.to_string(), source.to_string()))
        .collect();
    let requests = Rc::new(RefCell::new(CatalogRequests {
        text: entries
            .iter()
            .map(|(_, source, text)| (source.to_string(), fixture_catalog(text)))
            .collect(),
        held: held.iter().map(|source| source.to_string()).collect(),
        ..Default::default()
    }));
    (
        Box::new(IndexedLoader {
            index,
            requests: requests.clone(),
        }),
        requests,
    )
}
fn has_caption(vm: &Session, caption: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|node| matches!(&node.kind, NodeKind::Text(text) if &**text == caption))
}

#[test]
fn failed_indexed_selection_keeps_old_language_and_discards_every_candidate() {
    let code = r#"fn opening() {
        localization.set_locale("en");
        stage.replace(column {
            text(value: derive(|| tr("source")));
            button("Broken", on_click: || {
                let mut failed = false;
                try { localization.set_locale("es-MX"); } catch error {
                    failed = error.starts_with("broken.ftl:");
                }
                if !failed || localization.locale() != "en" || tr("source") != "Hello"
                    || tr("source",locale:"es") != "source" {
                    throw "failed selection changed installed state";
                }
            });
        });
        narrator("ready");
    }"#;

    let mut vm = models::prepared(code);
    let (loader, requests) = indexed_loader(&["es.ftl"]);
    vm.set_catalog_loader(loader).unwrap();
    models::drive(&mut vm, true);
    click(&mut vm, "Broken");
    assert_eq!(vm.locale().as_deref(), Some("en"));
    assert!(has_caption(&vm, "Hello"));
    assert!(!vm.localization_pending());
    assert_eq!(
        requests.borrow().cancelled.len(),
        1,
        "only the still-pending fallback request needs cancellation"
    );
    requests.borrow_mut().release("es.ftl");
    models::drive(&mut vm, true);
    assert_eq!(vm.locale().as_deref(), Some("en"));
    assert!(has_caption(&vm, "Hello"));
}
