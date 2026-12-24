use aside_vm::{
    GcPhase, RootOwner, Value, bytecode as bc,
    executor::{HostResponse, RunOutcome, SliceBudget, TaskId, Vm},
};
use std::time::Instant;

pub const DEADLINE_NS: u64 = 2_000_000;
const OWNER: RootOwner = RootOwner(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Batch,
    Benchmark,
    Sliced,
    IncrementalGc,
    Deadline,
}

impl Mode {
    fn budget(self) -> SliceBudget {
        match self {
            Self::Benchmark | Self::Batch => SliceBudget {
                instructions: 100_000,
                work: 1_000_000,
                allocation_bytes: 16 << 20,
                deadline_ns: None,
            },
            Self::Sliced => SliceBudget {
                instructions: 32,
                work: 512,
                allocation_bytes: 64 << 10,
                deadline_ns: None,
            },
            Self::IncrementalGc => SliceBudget {
                instructions: 256,
                work: 4096,
                allocation_bytes: 64 << 10,
                deadline_ns: None,
            },
            Self::Deadline => SliceBudget {
                // Renew the player's 2 ms monotonic deadline before each slice.
                deadline_ns: Some(0),
                ..SliceBudget::default()
            },
        }
    }
}

pub struct Row {
    pub elapsed: std::time::Duration,
    pub instructions: u64,
    pub work: u64,
    pub slices: u64,
    pub host_entries: u64,
    pub derived_starts: u64,
    pub heap_peak: u64,
    pub gc_units: u64,
    pub clock_queries: u64,
    pub max_slice_ns: u64,
    pub overdue_slices: u64,
}

#[derive(Default)]
struct Progress {
    slices: u64,
    clock_queries: u64,
    max_slice_ns: u64,
    overdue_slices: u64,
}

pub enum Host {
    Kernels,
    Standard(aside_std::StandardLibrary),
}

pub struct Machine {
    vm: Vm,
    host: Host,
}

impl Machine {
    pub fn new(mut vm: Vm, host: Host, initializer: bc::FunctionId) -> Self {
        let task = vm
            .start(initializer, &[], OWNER, bc::Context::Init)
            .unwrap();
        host.finish(&mut vm, task, Mode::Batch, &mut Progress::default());
        Self { vm, host }
    }

    pub fn run(&mut self, name: &str, n: i64, mode: Mode, expected: Value) -> Row {
        let vm = &mut self.vm;
        let function = super::support::function_id(vm.program(), name);
        let before = vm.stats();
        let mut progress = Progress::default();
        let start = Instant::now();
        let task = vm
            .start(function, &[Value::int(n)], OWNER, bc::Context::Ordinary)
            .unwrap();
        let value = self.host.finish(vm, task, mode, &mut progress);
        let elapsed = start.elapsed();
        assert!(
            expected.same_bits(value),
            "{name}({n}) returned {value:?}, expected {expected:?}"
        );
        let after = vm.stats();
        Row {
            elapsed,
            instructions: after.cumulative_instructions - before.cumulative_instructions,
            work: after.cumulative_work - before.cumulative_work,
            slices: after.slices - before.slices,
            host_entries: after.native_entries - before.native_entries,
            derived_starts: after.derived_starts - before.derived_starts,
            heap_peak: after.heap.peak_charged_bytes,
            gc_units: after.heap.gc_units - before.heap.gc_units,
            clock_queries: progress.clock_queries,
            max_slice_ns: progress.max_slice_ns,
            overdue_slices: progress.overdue_slices,
        }
    }
}

impl Host {
    fn finish(&self, vm: &mut Vm, task: TaskId, mode: Mode, progress: &mut Progress) -> Value {
        let mut budget = mode.budget();
        let clock = (mode == Mode::Deadline).then(Instant::now);
        loop {
            let outcome = if let Some(clock) = clock {
                let elapsed = || u64::try_from(clock.elapsed().as_nanos()).unwrap();
                let start = elapsed();
                budget.deadline_ns = Some(start.saturating_add(DEADLINE_NS));
                let outcome = vm
                    .run_slice(task, budget, || {
                        progress.clock_queries += 1;
                        elapsed()
                    })
                    .unwrap();
                let duration = elapsed() - start;
                progress.max_slice_ns = progress.max_slice_ns.max(duration);
                progress.overdue_slices += u64::from(duration > DEADLINE_NS);
                outcome
            } else {
                vm.run_slice(task, budget, || 0).unwrap()
            };
            progress.slices += 1;
            // The standalone host pays for collection at safe points during a sample.
            // Leaving it off would let large AWFY workloads accumulate all their garbage.
            if matches!(mode, Mode::Benchmark | Mode::Deadline) && vm.heap().collection_due() {
                vm.begin_collection().unwrap();
                while !vm.gc_step(vm.heap().gc_budget()).unwrap().cycle_complete {}
            }
            if mode == Mode::IncrementalGc
                && (progress.slices == 1 || progress.slices.is_multiple_of(8))
            {
                if vm.heap().phase() == GcPhase::Idle {
                    vm.begin_collection().unwrap();
                }
                vm.gc_step(vm.heap().gc_budget()).unwrap();
            }
            match outcome {
                RunOutcome::BudgetYield(usage) => {
                    budget.work = mode.budget().work.max(usage.required_work);
                    budget.allocation_bytes = mode
                        .budget()
                        .allocation_bytes
                        .max(usage.required_allocation);
                }
                RunOutcome::HostCall(ticket) => match self {
                    Self::Standard(library) => {
                        library
                            .dispatch(vm, ticket, u32::MAX)
                            .unwrap()
                            .expect("unregistered standard native");
                    }
                    Self::Kernels => match ticket.native.0 {
                        0 => {
                            let value = vm.host_arguments(ticket).unwrap()[0];
                            vm.respond(ticket, HostResponse::Ready(value)).unwrap();
                        }
                        1 => {
                            vm.respond_model(ticket, 64).unwrap();
                        }
                        2 => {
                            vm.respond_derive(ticket).unwrap();
                        }
                        3 => {
                            while let Some(output) = vm.heap_mut().next_derived().unwrap() {
                                let observer = vm.start_derived(output, OWNER).unwrap();
                                self.finish(vm, observer, mode, progress);
                            }
                            vm.respond(ticket, HostResponse::Ready(Value::NULL))
                                .unwrap();
                        }
                        4 => {
                            let fields = vm.host_arguments(ticket).unwrap()[0];
                            let count = vm.heap().dict_len(fields).unwrap();
                            let host = vm.heap_mut().alloc_host(fields, &[], None).unwrap();
                            let ty = vm.heap().host_type("benchmark::Host").unwrap();
                            vm.heap_mut().set_host_type(host, ty).unwrap();
                            vm.heap_mut()
                                .observe_host_properties(host, 0, count)
                                .unwrap();
                            vm.respond(ticket, HostResponse::Ready(host)).unwrap();
                        }
                        5 => {
                            let value = vm.host_arguments(ticket).unwrap()[1];
                            vm.respond(ticket, HostResponse::Ready(value)).unwrap();
                        }
                        _ => unreachable!(),
                    },
                },
                RunOutcome::Returned(delivery) => {
                    let value = vm.delivery_value(delivery).unwrap();
                    vm.discard_delivery(delivery).unwrap();
                    return value;
                }
                RunOutcome::Fault(delivery) => {
                    panic!("VM kernel fault: {:?}", vm.delivery_fault(delivery))
                }
                other => panic!("unexpected VM kernel result: {other:?}"),
            }
        }
    }
}
