//! Count nonblank lines of tracked Rust, including comments, at a Git revision.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    env,
    path::{Component, Path, PathBuf},
    process::Command,
};
use syn::{
    Attribute, Expr, Item, Lit, Meta,
    punctuated::Punctuated,
    spanned::Spanned,
    visit::{self, Visit},
};

const IMPL_LINE_LIMIT: usize = 1500;
const TEST_FILE_LINE_LIMIT: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Production,
    Integration,
    Module,
    Inline,
    Feature,
}

fn string_value(meta: &Meta, key: &str) -> Option<String> {
    if let Meta::NameValue(kv) = meta
        && kv.path.is_ident(key)
        && let Expr::Lit(literal) = &kv.value
        && let Lit::Str(value) = &literal.lit
    {
        return Some(value.value());
    }
    None
}

fn gate(meta: &Meta) -> Option<Kind> {
    if meta.path().is_ident("test") {
        return Some(Kind::Inline);
    }
    if let Some(name) = string_value(meta, "feature") {
        return (name == "test-support" || name.ends_with("-tests")).then_some(Kind::Feature);
    }
    let Meta::List(list) = meta else { return None };
    let any = list.path.is_ident("any");
    if !any && !list.path.is_ident("all") && !list.path.is_ident("cfg") {
        return None;
    }
    let args = list
        .parse_args_with(Punctuated::<Meta, syn::Token![,]>::parse_terminated)
        .ok()?;
    // Every branch of any() must require a test build. One branch suffices for all().
    let mut result = None;
    for child in args {
        let kind = gate(&child);
        if any && kind.is_none() {
            return None;
        }
        result = result.or(kind);
    }
    result
}

struct Source {
    directory: PathBuf,
    file: PathBuf,
    lines: Vec<Kind>,
    imports: Vec<(PathBuf, Kind)>,
    scope: Kind,
}

impl Source {
    fn mark(&mut self, attrs: &[Attribute], span: proc_macro2::Span) -> Kind {
        let kind = attrs
            .iter()
            .find_map(|a| gate(&a.meta))
            .unwrap_or(self.scope);
        if self.scope == Kind::Production && kind != Kind::Production {
            self.lines[span.start().line - 1..span.end().line].fill(kind);
        }
        kind
    }
}

impl<'ast> Visit<'ast> for Source {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs = match item {
            Item::Const(x) => &x.attrs,
            Item::Enum(x) => &x.attrs,
            Item::ExternCrate(x) => &x.attrs,
            Item::Fn(x) => &x.attrs,
            Item::ForeignMod(x) => &x.attrs,
            Item::Impl(x) => &x.attrs,
            Item::Macro(x) => &x.attrs,
            Item::Mod(x) => &x.attrs,
            Item::Static(x) => &x.attrs,
            Item::Struct(x) => &x.attrs,
            Item::Trait(x) => &x.attrs,
            Item::TraitAlias(x) => &x.attrs,
            Item::Type(x) => &x.attrs,
            Item::Union(x) => &x.attrs,
            Item::Use(x) => &x.attrs,
            _ => return,
        };
        let parent = self.scope;
        self.scope = self.mark(attrs, item.span());
        visit::visit_item(self, item);
        self.scope = parent;
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let name = module.ident.to_string();
        if module.content.is_some() {
            self.directory.push(&name);
            visit::visit_item_mod(self, module);
            self.directory.pop();
            return;
        }
        let mut link = |path: PathBuf| self.imports.push((path, self.scope));
        if let Some(path) = module
            .attrs
            .iter()
            .find_map(|a| string_value(&a.meta, "path"))
        {
            let mut full = self.file.parent().unwrap().to_owned();
            for component in Path::new(&path).components() {
                match component {
                    Component::ParentDir => {
                        full.pop();
                    }
                    Component::Normal(name) => full.push(name),
                    _ => {}
                }
            }
            link(full);
        } else {
            link(self.directory.join(format!("{name}.rs")));
            link(self.directory.join(name).join("mod.rs"));
        }
    }
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.mark(&item.attrs, item.span());
        visit::visit_impl_item_fn(self, item);
    }
    fn visit_field(&mut self, item: &'ast syn::Field) {
        self.mark(&item.attrs, item.span());
        visit::visit_field(self, item);
    }
    fn visit_local(&mut self, item: &'ast syn::Local) {
        self.mark(&item.attrs, item.span());
        visit::visit_local(self, item);
    }
    fn visit_expr_block(&mut self, item: &'ast syn::ExprBlock) {
        self.mark(&item.attrs, item.span());
        visit::visit_expr_block(self, item);
    }
    fn visit_expr_method_call(&mut self, item: &'ast syn::ExprMethodCall) {
        self.mark(&item.attrs, item.span());
        visit::visit_expr_method_call(self, item);
    }
}

fn load_revision(revision: &str) -> Result<(BTreeMap<PathBuf, String>, BTreeMap<PathBuf, Source>)> {
    let mut git = Command::new("git");
    git.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "grep",
            "--full-name",
            "--no-color",
            "--no-line-number",
            "-z",
            "-e",
            "^",
        ]);
    if revision != "worktree" {
        git.arg(revision);
    }
    let out = git.args(["--", "*.rs"]).output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut files = BTreeMap::<PathBuf, String>::new();
    for line in std::str::from_utf8(&out.stdout)?.lines() {
        let (file, line) = line.split_once('\0').context("missing git grep path")?;
        let path = Path::new(file.split_once(':').map_or(file, |(_, name)| name));
        let text = files.entry(path.into()).or_default();
        text.push_str(line);
        text.push('\n');
    }
    let mut sources = BTreeMap::new();
    let mut queue = Vec::new();
    for (path, text) in &files {
        let directory = match path.file_stem().and_then(|s| s.to_str()) {
            Some("lib" | "main" | "mod" | "build") => path.parent().unwrap().to_owned(),
            _ => path.with_extension(""),
        };
        let mut source = Source {
            directory,
            file: path.clone(),
            lines: vec![Kind::Production; text.lines().count()],
            imports: Vec::new(),
            scope: Kind::Production,
        };
        if path.iter().nth(2).is_some_and(|s| s == "tests") {
            source.scope = Kind::Integration;
        } else if text.contains("mod ") || text.contains("test") {
            let ast = syn::parse_file(text).with_context(|| path.display().to_string())?;
            if let Some(kind) = ast.attrs.iter().find_map(|a| gate(&a.meta)) {
                queue.push((path.clone(), kind));
            }
            source.visit_file(&ast);
            queue.extend(
                source
                    .imports
                    .iter()
                    .filter(|(_, k)| *k != Kind::Production)
                    .cloned(),
            );
        }
        sources.insert(path.clone(), source);
    }
    // Test modules may recursively import helpers with no cfg on the helper itself.
    while let Some((path, kind)) = queue.pop() {
        if let Some(source) = sources.get_mut(&path)
            && source.scope == Kind::Production
        {
            source.scope = if kind == Kind::Feature {
                kind
            } else {
                Kind::Module
            };
            queue.extend(
                source
                    .imports
                    .iter()
                    .map(|(p, _)| (p.clone(), source.scope)),
            );
        }
    }
    Ok((files, sources))
}

fn measure(revision: &str) -> Result<()> {
    let (files, sources) = load_revision(revision)?;
    let mut counts = BTreeMap::<&str, [usize; 5]>::new();
    for (path, source) in &sources {
        let name = path
            .iter()
            .nth(1)
            .and_then(|s| s.to_str())
            .unwrap_or("root");
        let row = counts.entry(name).or_default();
        for (line, &kind) in files[path].lines().zip(&source.lines) {
            if !line.trim().is_empty() {
                let category = if source.scope == Kind::Production {
                    kind
                } else {
                    source.scope
                };
                row[category as usize] += 1;
            }
        }
    }
    let mut total = [0; 5];
    for row in counts.values() {
        for (dst, n) in total.iter_mut().zip(row) {
            *dst += n;
        }
    }
    counts.insert("TOTAL", total);
    for (name, row) in counts {
        let [production, integration, modules, inline, features] = row;
        let tests = integration + modules + inline + features;
        println!(
            "{revision},{name},{},{production},{tests},{integration},{modules},{inline},{features}",
            production + tests
        );
    }
    Ok(())
}

fn check_limits(revision: &str) -> Result<()> {
    let (_, sources) = load_revision(revision)?;
    let mut violations = Vec::new();
    let mut max_entry: Option<(&Path, usize, usize)> = None;

    for (path, source) in &sources {
        let line_count = source.lines.len();
        let has_tests = source.scope != Kind::Production
            || source.lines.iter().any(|&kind| kind != Kind::Production);
        let limit = if has_tests {
            TEST_FILE_LINE_LIMIT
        } else {
            IMPL_LINE_LIMIT
        };
        if max_entry.is_none_or(|(_, max_lines, _)| line_count > max_lines) {
            max_entry = Some((path.as_path(), line_count, limit));
        }
        if line_count > limit {
            violations.push(format!(
                "{}: {line_count} lines (limit {limit})",
                path.display()
            ));
        }
    }

    if !violations.is_empty() {
        bail!(
            "Rust source file-size limit exceeded (AGENTS.md):\n{}",
            violations.join("\n")
        );
    }

    if let Some((path, lines, limit)) = max_entry {
        println!(
            "checked {} Rust source files ({revision}): all within AGENTS.md limits (largest: {} at {lines}/{limit} lines)",
            sources.len(),
            path.display()
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(first) = args.first()
        && first == "--check-limits"
    {
        let revisions = &args[1..];
        if revisions.is_empty() {
            return check_limits("worktree");
        }
        for revision in revisions {
            check_limits(revision)?;
        }
        return Ok(());
    }
    println!("revision,crate,nonblank,non_test,test,integration,test_modules,inline,test_features");
    if args.is_empty() {
        return measure("worktree");
    }
    for revision in &args {
        measure(revision)?;
    }
    Ok(())
}
