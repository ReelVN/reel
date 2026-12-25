//! Classes cross source, ASB, sliced execution and GC using the shared VM.
use aside_compiler::{AnalysisOptions, analyze_module, lowering, semantic::NoModules};
use aside_vm::{RootOwner, SessionEpoch, Value, bytecode as bc, executor::*};
use support::*;

#[path = "execution/support.rs"]
mod support;

#[path = "classes/callables.rs"]
mod callables;
#[path = "classes/dynamic_index.rs"]
mod dynamic_index;

fn run(source: &str) {
    assert_source_result(source, 42);
}

#[test]
fn fields_methods_and_author_data() {
    for source in [
        "class C{fn init(self,n){null}} fn main(){let n=1;let c=C(n);try{c.init(n);}catch e{return 42;}0}",
        "class Word { let text:string; let score:int; fn init(self,text,score=42){self.text=text;self.score=score;} fn value(self){self.score} } fn main(){let word:Word=Word(text:\"poem\");let score=word.value;score()}",
        "class Counter {let mut value:int=0; let items=[]; fn add(self,n=1){self.value+=n;} } fn main(){let a=Counter();let b=Counter();a.add(42);a.items.append(1);if b.value==0 && b.items.len()==0 {a.value}else{0}}",
        "fn main(){let seed=40;let C=class {let value=seed;fn read(self){self.value+2}};C().read()}",
        "class Base {let value:int;fn init(self,value){self.value=value;} fn get(self){self.value}} class Child:Base {fn get(self){super.get()+2}} fn main(){let child:Base=Child(40);child.get()}",
        "class Base {let value:int;fn init(self,value){self.value=value;} fn get(self){self.value}} class Child:Base {fn init(self){super.init(40);} fn get(self){let read=||super.get();read()+2}} fn main(){Child().get()}",
        "class Word {static let base:int=40;static let mut calls:int=0;static fn score(){Word.calls+=1;Word.base+Word.calls}} fn main(){Word.score();Word.score()}",
        "class Word {let value=40;static let value=2;}fn main(){Word().value+Word.value}",
        "class Value {let n:int=42;} fn accept(v:Value)->Value{v} fn main(){let value=accept(Value());if value is Value {value.n}else{0}}",
        "class Value {let n:int=42;} fn bad(v){v.n=\"wrong\";} fn main(){let v=Value();let mut caught=false;try {bad(v);}catch e {caught=true;}if caught{v.n}else{0}}",
        "class Base{let mut n=0;fn init(self){self.n+=1;}} class Child:Base{fn init(self){super.init();try{super.init();}catch e{self.n+=41;}}}fn main(){Child().n}",
        "let mut escaped=null;class Broken {let value:int;fn init(self){escaped=self;throw \"broken\";}fn get(self){42}} fn main(){let mut caught=0;try{Broken();}catch e{caught+=1;}try{escaped.value;}catch e{caught+=1;}try{escaped.get();}catch e{caught+=1;}if caught==3{42}else{0}}",
    ] {
        run(source);
    }
}

#[test]
fn cancellation_invalidates_escaped_instance_and_retained_method() {
    let source = "let mut escaped=null;let mut method=null;class Building{let value:int;fn init(self){escaped=self;method=self.read;loop{}}fn read(self){42}}fn make(){Building();}fn published(){escaped!=null}fn field(){escaped.value}fn bound(){method()}fn indexed(){escaped[\"value\"]}fn indexed_write(){escaped[\"value\"]=42;}fn indexed_method(){escaped[\"read\"]()}";
    let compiled = compile_source(source);
    let p = compiled.program.package();
    let ids = [
        "make",
        "published",
        "field",
        "bound",
        "indexed",
        "indexed_write",
        "indexed_method",
    ]
    .map(|name| function_id(p, name));
    for cooperative in [false, true] {
        let mut vm = load_initialized(compiled.program.clone(), compiled.entry, true);
        let make = vm
            .start(ids[0], &[], RootOwner(2), bc::Context::Ordinary)
            .unwrap();
        assert!(matches!(
            vm.run_slice(make, SliceBudget::default(), || 0).unwrap(),
            RunOutcome::BudgetYield(_)
        ));
        let published = vm
            .start(ids[1], &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        assert_eq!(finish(&mut vm, published, false).as_bool(), Some(true));
        if cooperative {
            vm.cancel_cooperatively(make).unwrap();
            let RunOutcome::Fault(id) = run_to_outcome(&mut vm, make, false) else {
                panic!("expected cancellation")
            };
            assert_eq!(
                vm.delivery_fault(id).unwrap().unwrap().kind,
                FaultKind::Cancelled
            );
            vm.discard_delivery(id).unwrap();
        } else {
            vm.cancel(RootOwner(2)).unwrap();
            loop {
                match vm.run_slice(make, SliceBudget::default(), || 0) {
                    Ok(RunOutcome::BudgetYield(_)) => {}
                    Err(VmError::Idle) => break,
                    other => panic!("cancel outcome: {other:?}"),
                }
            }
        }
        for function in &ids[2..] {
            let task = vm
                .start(*function, &[], RootOwner(1), bc::Context::Ordinary)
                .unwrap();
            let RunOutcome::Fault(id) = run_to_outcome(&mut vm, task, false) else {
                panic!("used a cancelled instance")
            };
            assert_eq!(
                vm.delivery_fault(id).unwrap().unwrap().kind,
                FaultKind::ConstructionFailed
            );
            vm.discard_delivery(id).unwrap();
        }
    }
}

#[test]
fn class_payload_charges_match_capacity_growth_and_inheritance() {
    let source = r#"
        class Fields {
            let f0 = 0; let f1 = 1; let f2 = 2; let f3 = 3;
            let f4 = 4; let f5 = 5; let f6 = 6; let f7 = 7;
        }
        class FieldsChild: Fields {}
        class Methods {
            fn m0(self) { 0 } fn m1(self) { 1 } fn m2(self) { 2 } fn m3(self) { 3 }
            fn m4(self) { 4 } fn m5(self) { 5 } fn m6(self) { 6 } fn m7(self) { 7 }
        }
        class MethodsChild: Methods { fn m0(self) { 35 } }
        fn main() { FieldsChild().f7 + MethodsChild().m0() }
    "#;
    let compiled = compile_source(source);
    let mut package = compiled.program.package().clone();
    package
        .types
        .resize(512, bc::TypeDef::Builtin(bc::BuiltinType::Any));
    let main = function_id(&package, "main");
    let mut vm = Vm::load(
        bc::verify(package, bc::Limits::default()).unwrap(),
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let mut charged = 0;
    for function in [compiled.entry, main] {
        let task = vm
            .start(function, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let mut allocation_bytes = 0;
        loop {
            let before = vm.heap().stats().payload_bytes;
            let outcome = vm
                .run_slice(
                    task,
                    SliceBudget {
                        instructions: 1,
                        allocation_bytes,
                        ..SliceBudget::default()
                    },
                    || 0,
                )
                .unwrap();
            let usage = vm.stats().usage;
            let actual = vm.heap().stats().payload_bytes - before;
            assert_eq!(
                usage.allocation_bytes, actual,
                "a phase ending at capacity and an inherited method override do not append"
            );
            charged += actual;
            match outcome {
                RunOutcome::BudgetYield(usage) => allocation_bytes = usage.required_allocation,
                RunOutcome::Returned(id) => {
                    if function == main {
                        assert_eq!(vm.delivery_value(id).unwrap().as_int(), Some(42));
                    }
                    vm.discard_delivery(id).unwrap();
                    break;
                }
                other => panic!("unexpected class outcome: {other:?}"),
            }
        }
    }
    assert!(charged > 0);
}

#[test]
fn class_initialization_and_exception_cleanup_run_once_across_slices() {
    let source = r#"
        let mut writes = 0;
        class CounterBase {
            let items = [1, 2, 3];
            let mut reads: int = 0;
            fn item(self, index) { self["reads"] += 1; self["items"][index] }
        }
        class Counter: CounterBase {
            fn read(self) { self.read_at() }
            fn read_at(self, index = self.reads + 1) {
                let lookup = || super.item(index);
                lookup()
            }
        }
        fn value() {
            let counter = Counter();
            let tuple = (counter, [counter]);
            let get:fn(string,any)->any = {count: counter}.get;
            let fallback = get(...["missing", {counter: counter}]);
            if get("count",null) != counter || fallback.counter != counter { throw "get roots"; }
            let parts = "中::🙂::::".split("::");
            if parts.len() != 4 || parts[1] != "🙂" || parts[3] != "" { throw "split state"; }
            try { throw 7; } catch caught {
                writes += 1;
                try { let method:fn()->int=counter["read"]; let value=method(); if counter["reads"]!=1 {throw "indexed method replay";} return value + 39 + writes; }
                finally { writes += 1; let joined = "x" + "y"; if tuple[1][0] != counter || joined != "xy" { throw 0; } }
            } finally { writes += 1; }
        }
        fn main() { let answer = value(); if writes != 3 { throw writes; } answer }
    "#;
    let compiled = compile_source(source);
    let package = compiled.program.package();
    // Only read_at owns the captured super. Neither read nor the generated
    // parameter default may allocate another slot or construct a super object.
    for function in &package.functions {
        let name = &package.symbols[function.name.index()];
        let expected = usize::from(name == "read_at");
        let bindings = function
            .bindings
            .iter()
            .filter(|binding| package.symbols[binding.name.index()] == "super")
            .count();
        let references = function
            .code
            .iter()
            .filter(|op| op.opcode == bc::Opcode::SuperRef as u16)
            .count();
        assert_eq!((bindings, references), (expected, expected), "{name}");
    }
    let main = function_id(package, "main");
    let mut vm = load_initialized(compiled.program, compiled.entry, false);
    let task = vm
        .start(main, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(finish(&mut vm, task, true).as_int(), Some(42));
}
