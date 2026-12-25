use reel_engine::{
    Session,
    aside::{Step, Progress},
    media::MediaOutput,
};

#[track_caller]
pub(super) fn drive(vm: &mut Session, devices: &mut MediaOutput) {
    for _ in 0..100_000 {
        let input = Step::Run {
            devices,
            budget: Default::default(),
            host_work: 1024,
            locale: "en",
        };
        match vm.step(input, || 0).unwrap() {
            Progress::Faulted(_) => panic!("{:?}", vm.fault()),
            Progress::ResourceBlocked(e) => panic!("{e:?}"),
            Progress::Finished => return,
            Progress::Idle | Progress::Waiting
                if !vm.has_runnable_tasks() && !vm.activities_pending() =>
            {
                vm.sync_stage().unwrap();
                return;
            }
            _ => {}
        }
    }
    panic!("script did not settle");
}
