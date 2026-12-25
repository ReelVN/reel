//! Headless host running a story through the same session boundary as a player.
use reel_engine::aside::{Progress, Session, SessionBudget, Step, VmLimits, source};
use reel_engine::{Epoch, InputAction, InteractionView, Reading, SessionId};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let story = source::compile_story(include_str!("story_contract.aside"), "story", 7, "main")?;
    let reading = Reading::new(SessionId(1), Epoch(1))?;
    let mut session = Session::open(reading, story, VmLimits::default())?;
    let mut lines = Vec::new();
    for _ in 0..10_000 {
        let input = Step::Run {
            budget: Default::default(),
            host_work: 64,
            locale: "en",
            devices: &mut None,
        };
        match session.step(input, || 0)? {
            Progress::Interaction(_) => {
                let owner = session.reader().root_owner();
                let action = match session.reader().view().interaction.unwrap() {
                    InteractionView::Dialogue(line) => {
                        println!("{}", line.text());
                        lines.push(line.text().to_owned());
                        let id = line.id();
                        session.step(
                            Step::Reveal {
                                id,
                                elapsed: std::time::Duration::from_secs(1),
                                speed: 0.,
                            },
                            || 0,
                        )?;
                        InputAction::Advance(id)
                    }
                    InteractionView::Choice(choice) => {
                        InputAction::Select(choice.options()[0].id().clone())
                    }
                };
                session.step(Step::Read { owner, action }, || 0)?;
            }
            Progress::Finished => break,
            Progress::Faulted(_) => return Err(format!("{:?}", session.fault()?).into()),
            _ => {}
        }
    }
    assert_eq!(session.state(), reel_engine::aside::StoryState::Finished);
    assert_eq!(lines, ["A short story.", "continue"]);
    while session.cleanup_pending() {
        session.cleanup_step(256, SessionBudget::RetryMinimum(Default::default()), || 0)?;
    }
    println!("Story finished, owner retired.");
    Ok(())
}
