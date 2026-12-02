//! Native host contract driver shared by the desktop demonstration binaries.
use super::*;
use reel_engine::{ChoiceInput, CompletionOutcome, DialogueLineInput, Epoch, SessionId};

/// Native diagnostic driver for host/UI contract binaries.
pub(crate) struct SessionHostDiagnostic {
    pub(crate) ui: SessionUi,
    step: u8,
}
impl SessionHostDiagnostic {
    #[cfg(all(
        test,
        feature = "gpu-tests",
        any(target_os = "linux", target_os = "windows")
    ))]
    pub(crate) fn diagnostic_step(&self) -> u8 {
        self.step
    }
    pub(crate) fn new() -> Result<Self, Error> {
        let mut session = Session::new(SessionId(1), Epoch(1))?;
        session.begin_say(
            session.root_owner(),
            &[DialogueLineInput {
                history: Default::default(),
                speaker_id: Some("host"),
                speaker_name: "Host",
                content_id: "host-diagnostic/first",
                text: ("This window displays a real Rust session through the existing Reel UI.")
                    .into(),
            }],
            "en",
            true,
        )?;
        Ok(Self {
            ui: SessionUi::preview(session)?,
            step: 0,
        })
    }
    pub(crate) fn after_input(
        &mut self,
        bridge: &mut PresentationBridge,
        root_id: WidgetId,
    ) -> Result<(), Error> {
        if let Some(completion) = self.ui.session.take_completion() {
            match (self.step, completion.outcome()) {
                (0, CompletionOutcome::Advanced) => {
                    self.ui.session.begin_say(self.ui.session.root_owner(), &[DialogueLineInput {
                        history: Default::default(),
                        speaker_id: Some("host"), speaker_name: "Host", content_id: "host-diagnostic/second",
                        text: ("The first click reveals the full line. The next click settles this interaction once.").into(),
                    }], "en", true)?;
                    self.step = 1;
                }
                (1, CompletionOutcome::Advanced) => {
                    self.ui.session.begin_choice(
                        self.ui.session.root_owner(),
                        &[
                            ChoiceInput {
                                key: "window",
                                label: "Walk to the window",
                            },
                            ChoiceInput {
                                key: "door",
                                label: "Stay by the door",
                            },
                        ],
                    )?;
                    self.step = 2;
                }
                (2, CompletionOutcome::Selected(key)) => {
                    self.ui.background = if key == "window" {
                        Color::from_rgb8(57, 105, 94)
                    } else {
                        Color::from_rgb8(104, 77, 91)
                    };
                    self.ui.session.end()?;
                    self.step = 3;
                }
                (_, CompletionOutcome::Cancelled(_)) => {
                    self.step = 3;
                }
                _ => return Err("unexpected Rust host diagnostic completion".into()),
            }
        }
        self.ui.sync(bridge, root_id)
    }
}
