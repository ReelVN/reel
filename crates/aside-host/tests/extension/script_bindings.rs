//! Script method bindings use the same bounded weak cache as native methods.
use aside_compiler::{AnalysisOptions, analyze_module, lowering, semantic::NoModules};
use aside_vm::{RootOwner, SessionEpoch, Value, bytecode as bc, executor::*};

fn load(source: &str) -> (Vm, bc::FunctionId) {
    let analyzed = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
    let module = analyzed
        .into_module()
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    let compiled = lowering::compile(
        &module,
        &lowering::Linkage::default(),
        lowering::Options::default(),
    )
    .unwrap();
    let program = compiled.program;
    let main = super::function(&program, "main");
    let mut vm = Vm::load(
        program,
        bc::RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let task = vm
        .start(compiled.entry, &[], RootOwner(1), bc::Context::Init)
        .unwrap();
    finish(&mut vm, task);
    (vm, main)
}
fn finish(vm: &mut Vm, task: TaskId) -> Value {
    let mut budget = SliceBudget::default();
    loop {
        match vm.run_slice(task, budget, || 0).unwrap() {
            RunOutcome::BudgetYield(usage) => {
                budget.work = budget.work.max(usage.required_work);
                budget.allocation_bytes = budget.allocation_bytes.max(usage.required_allocation);
            }
            RunOutcome::Returned(delivery) => {
                let value = vm.delivery_value(delivery).unwrap();
                vm.discard_delivery(delivery).unwrap();
                return value;
            }
            other => panic!("{other:?}"),
        }
    }
}

fn invoke(vm: &mut Vm, name: &str, args: &[Value]) -> Value {
    let function = super::function(vm.program(), name);
    let task = vm
        .start(function, args, RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    finish(vm, task)
}
fn collect(vm: &mut Vm) {
    if vm.heap().phase() == aside_vm::GcPhase::Idle {
        vm.begin_collection().unwrap();
    }
    while vm.heap().phase() != aside_vm::GcPhase::Idle {
        vm.gc_step(aside_vm::GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
}

#[test]
fn script_method_cache_preserves_receivers_super_static_and_forwarded_call_contracts() {
    let (mut vm, main) = load(
        r#"
        class Base { let value:int; fn init(self,value:int){self.value=value;} fn read(self,extra:int=0){self.value+extra} }
        class Child:Base { fn read(self,extra:int=0){super.read(extra:extra)+2} }
        class Other { static fn read(extra:int=0){40+extra} }
        fn forward(method:fn(int)->int){method(2)}
        fn main(){
            let a=Child(38); let b=Base(41);
            let inherited=a.read; let ordinary=b.read; let shared=Other.read;
            for i in 0..20 {
                if a.read(extra:2)!=42 || b.read()!=41 || Other.read(2)!=42 {throw "receiver";}
            }
            if ordinary()!=41 || shared(2)!=42 {throw "saved methods";}
            forward(inherited)
        }
    "#,
    );
    let task = vm
        .start(main, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(finish(&mut vm, task).as_int(), Some(42));
    // Direct calls to non-super methods (b.read(), Other.read(2)) dispatch without
    // allocating BoundScript records; only a.read (which uses super) hits the binding cache.
    assert!(vm.stats().script_binding_hits >= 20);
    assert!(vm.stats().script_binding_misses <= 5);
}

#[test]
fn script_method_cache_is_weak_at_gc_cutoff() {
    use aside_vm::{GcBudget, GcPhase, RootKind};
    let (mut vm, _) = load(
        "class Item {let value=42; fn read(self){self.value}} fn main(){Item()} fn method(item){item.read} fn call(method){method()}",
    );
    let item = invoke(&mut vm, "main", &[]);
    vm.heap_mut()
        .add_root(RootOwner(1), RootKind::Host, item)
        .unwrap();
    let first = invoke(&mut vm, "method", &[item]);
    let first_root = vm
        .heap_mut()
        .add_root(RootOwner(1), RootKind::Host, first)
        .unwrap();
    assert!(invoke(&mut vm, "method", &[item]).same_bits(first));
    collect(&mut vm);
    assert!(invoke(&mut vm, "method", &[item]).same_bits(first));
    vm.heap_mut().release_root(first_root).unwrap();
    vm.begin_collection().unwrap();
    while vm.heap().phase() == GcPhase::Mark {
        vm.gc_step(GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert!(vm.heap().info(first).is_err());
    let replacement = invoke(&mut vm, "method", &[item]);
    assert!(!replacement.same_bits(first));
    vm.heap_mut()
        .add_root(RootOwner(1), RootKind::Host, replacement)
        .unwrap();
    collect(&mut vm);
    assert_eq!(invoke(&mut vm, "call", &[replacement]).as_int(), Some(42));
}

#[test]
fn direct_script_method_calls_avoid_binding_cache_thrash_above_256_receivers() {
    let (mut vm, _) = load(
        r#"
        class Item {
            let value: int;
            fn init(self, value: int) { self.value = value; }
            fn add(self, extra: int) { self.value + extra }
            fn doubled(self) { self.value * 2 }
        }
        fn setup() {
            let items = [];
            for i in 0..300 {
                items.append(Item(i));
            }
            items
        }
        fn run(items) {
            let mut total = 0;
            for round in 0..2 {
                for i in 0..300 {
                    let item = items[i];
                    total = total + item.add(1) + item.doubled();
                }
            }
            total
        }
        fn main() { 0 }
        "#,
    );
    let items = invoke(&mut vm, "setup", &[]);
    let root = vm
        .heap_mut()
        .add_root(RootOwner(1), aside_vm::RootKind::Host, items)
        .unwrap();

    let stats_before = vm.stats();
    let heap_before = vm.heap().stats();
    let total = invoke(&mut vm, "run", &[items]);
    // Sum_{i=0..299} (3*i + 1) = 3 * (299*300/2) + 300 = 134850; 2 rounds = 269700.
    assert_eq!(total.as_int(), Some(269_700));
    let stats_after = vm.stats();
    let heap_after = vm.heap().stats();
    assert_eq!(
        stats_after.script_binding_misses, stats_before.script_binding_misses,
        "direct script method calls must not allocate BoundScript"
    );
    assert_eq!(
        stats_after.script_binding_hits, stats_before.script_binding_hits,
        "direct script method calls must bypass MethodBindings"
    );
    assert_eq!(
        heap_after.live_objects, heap_before.live_objects,
        "direct script method calls across 300 instances must allocate zero heap objects"
    );
    vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn direct_method_call_preserves_impure_argument_evaluation_order_and_faults() {
    let (mut vm, main) = load(
        r#"
        fn first(x: int) { x + 10 }
        fn second(x: int) { x + 100 }
        class Box {
            let mut cb;
            let mut touched: int;
            fn init(self) {
                self.cb = first;
                self.touched = 0;
            }
        }
        fn swap(b: Box) {
            b.cb = second;
            b.touched = b.touched + 1;
            5
        }
        fn main() {
            let b = Box();
            // `b.cb` must be read BEFORE `swap(b)` mutates `b.cb`, so `first(5) == 15`.
            let r1 = b.cb(swap(b));
            // Now `b.cb` is `second`, so `second(5) == 105`.
            let r2 = b.cb(5);
            r1 * 1000 + r2
        }
        "#,
    );
    let task = vm
        .start(main, &[], RootOwner(1), bc::Context::Ordinary)
        .unwrap();
    assert_eq!(finish(&mut vm, task).as_int(), Some(15_105));
}
