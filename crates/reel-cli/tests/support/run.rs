//! Windowless project execution uses the same admitted events as a player.
use reel_engine::{
    Epoch, InputAction, Reading, Session, SessionId,
    aside::{Progress, Step, source::CompiledStory},
};

pub fn open(story: CompiledStory) -> Session {
    let reading = Reading::new(SessionId(1), Epoch(1)).unwrap();
    let mut vm = Session::open(reading, story, Default::default()).unwrap();
    settle(&mut vm);
    vm
}

pub fn advance(vm: &mut Session) {
    let id = vm.reader().view().interaction.unwrap().id();
    let owner = vm.reader().root_owner();
    for _ in 0..2 {
        vm.step(
            Step::Read {
                owner,
                action: InputAction::Advance(id),
            },
            || 0,
        )
        .unwrap();
    }
    settle(vm);
}

fn settle(vm: &mut Session) {
    for _ in 0..100_000 {
        vm.maintain_localization().unwrap();
        let run = Step::Run {
            devices: &mut None,
            budget: Default::default(),
            host_work: 256,
            locale: "en",
        };
        match vm.step(run, || 0).unwrap() {
            Progress::Finished => return,
            Progress::Idle | Progress::Waiting
                if vm.stage_ready() && !vm.has_runnable_tasks() && !vm.localization_pending() =>
            {
                vm.sync_stage().unwrap();
                return;
            }
            Progress::Faulted(_) => panic!("{:?}", vm.fault()),
            Progress::ResourceBlocked(error) => panic!("{error:?}"),
            _ => {}
        }
    }
    panic!("project failed to reach a wait or finish");
}
