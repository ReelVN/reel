//! Character values and grouped ADV dialogue use the existing session wait.
use crate::media::MediaOutput;
use super::{
    AdapterError, CallReader, NativeBudget, NativeDispatch, Session, rich_text, set_host_type,
    story_wait::{PendingInteractionKind, StoryInput},
    text,
};
use crate::{DialogueInteraction, DialogueLineInput, HistoryInput};
use aside_vm::executor::{HostResponse, HostTicket, NativeInput};
use aside_vm::{Heap, HeapError, ObjectKind, RootKind, RootOwner, RootToken, Value, ValueTag};
pub(super) mod history_media;
mod voice;
pub(super) use voice::voice_input;

pub(super) fn revealed(dialogue: &DialogueInteraction) -> bool {
    dialogue
        .lines()
        .iter()
        .all(crate::DialogueLine::playback_complete)
}

pub(super) struct SayOptions {
    pub reveal_skippable: bool,
    pub wait: bool,
    pub voice: voice::VoiceRequests,
    pub portrait: Value,
}

pub(super) fn voice_type() -> aside_compiler::semantic::TypeHint {
    use aside_compiler::semantic::TypeHint;
    TypeHint::Union(vec![
        TypeHint::Null,
        TypeHint::String,
        TypeHint::Array,
        TypeHint::Dict,
    ])
}

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named, nullable};
    use aside_vm::bytecode::Const;
    let speech = named("reel::types::Speech");
    let character = named("reel::types::Character");
    let line = named("reel::types::CharacterLine");
    let text = TypeHint::Union(vec![TypeHint::String, named("reel::types::RichText")]);
    let history = TypeHint::Union(vec![TypeHint::Bool, text.clone()]);
    api.refine(
        "reel::character",
        character.clone(),
        &[("id", nullable(TypeHint::String))],
    );
    api.refine(
        "reel::character::line",
        line,
        &[
            ("character", character.clone()),
            ("text", text.clone()),
            ("history", history.clone()),
        ],
    );
    for symbol in ["reel::narrator", "reel::character::speak", "reel::say"] {
        let mut parameters = if symbol == "reel::say" {
            vec![("lines", TypeHint::Array)]
        } else {
            vec![("text", text.clone()), ("history", history.clone())]
        };
        parameters.extend([
            ("voice", voice_type()),
            ("voice_volume", aside_host::source::number()),
            ("id", nullable(TypeHint::String)),
        ]);
        api.refine(symbol, nullable(speech.clone()), &parameters);
        api.native_mut(symbol).result_cases(&[
            ("wait", Const::Bool(false), speech.clone()),
            ("wait", Const::Bool(true), TypeHint::Null),
        ]);
    }
    api.refine(
        "reel::character::speak",
        nullable(speech.clone()),
        &[("character", character)],
    );
    api.refine(
        "reel::speech::append",
        speech.clone(),
        &[
            ("speech", speech.clone()),
            ("text", text),
            ("history", history),
            ("voice", voice_type()),
            ("voice_volume", aside_host::source::number()),
            ("id", nullable(TypeHint::String)),
        ],
    );
    for method in ["wait", "revealed", "note_history"] {
        api.refine(
            &format!("reel::speech::{method}"),
            speech.clone(),
            &[("speech", speech.clone())],
        );
    }
    api.types.push(NamedType::new(
        "reel::types::Speech",
        "A submitted dialogue interaction. Chain text, playback waits and advancement on the same speech.",
        ["append", "wait", "revealed", "note_history"]
            .into_iter()
            .map(|method| {
                Member::method(
                    api.native(&format!("reel::speech::{method}"))
                        .clone()
                        .bound(method),
                )
            })
            .collect(),
    ));
    let members = vec![
        Member::field(
            "reel::types::Character",
            "id",
            TypeHint::String,
            None,
            "Stable character identity.",
            None,
        ),
        Member::field(
            "reel::types::Character",
            "name",
            TypeHint::String,
            None,
            "Displayed speaker name.",
            None,
        ),
        Member::method(api.native("reel::character::line").clone().bound("line")),
    ];
    let mut character = NamedType::new(
        "reel::types::Character",
        "A named dialogue speaker. Call it to submit speech, or compose a line for say.",
        members,
    );
    character.call = Some(api.native("reel::character::speak").clone().bound("speak"));
    api.types.push(character);
    api.types.push(NamedType::new(
        "reel::types::CharacterLine",
        "One immutable character line composed for say.",
        Vec::new(),
    ));
}

#[derive(Clone, Copy)]
pub(super) enum SpeechCommand {
    Append,
    Wait,
    Revealed,
    NoteHistory,
}

const SPEECH_TAG: i64 = super::host_tag::HostTag::Speech as i64;
const CHARACTER_TAG: i64 = super::host_tag::HostTag::Character as i64;

fn is_character(heap: &Heap, value: Value) -> bool {
    heap.host_payload_len(value).ok() == Some(3)
        && heap.host_payload(value, 0).ok().and_then(Value::as_int) == Some(CHARACTER_TAG)
}

pub(in crate::aside) fn is_speech(heap: &Heap, value: Value) -> bool {
    heap.host_payload_len(value).ok() == Some(2)
        && heap.host_payload(value, 0).ok().and_then(Value::as_int) == Some(SPEECH_TAG)
}

pub(in crate::aside) fn allocate_speech(
    heap: &mut Heap,
    generation: Value,
) -> Result<Value, HeapError> {
    let fields = heap.alloc_dict()?;
    let value = heap.alloc_host(
        fields,
        &[Value::int(SPEECH_TAG), generation],
        Some(&IMMUTABLE),
    )?;
    set_host_type(heap, value, "reel::types::Speech")?;
    Ok(value)
}

pub(super) static IMMUTABLE: aside_vm::HostPropertyValidator =
    aside_vm::HostPropertyValidator::new(immutable);

pub(super) fn immutable(
    _: &aside_vm::PropertyRead<'_>,
    _: Value,
    _: u32,
    _: Value,
) -> Result<(), HeapError> {
    Err(HeapError::ReadOnly)
}

fn character_values(heap: &Heap, value: Value) -> Result<[Value; 2], AdapterError> {
    if !is_character(heap, value) {
        return Err(AdapterError::Input("expected a character"));
    }
    Ok([heap.host_payload(value, 1)?, heap.host_payload(value, 2)?])
}

pub(super) enum HistoryText {
    Display,
    Omit,
    Text(reel_core::text::Text),
}
impl HistoryText {
    pub(super) fn read(heap: &Heap, value: Value) -> Result<Self, AdapterError> {
        Ok(match value.as_bool() {
            Some(true) => Self::Display,
            Some(false) => Self::Omit,
            None => Self::Text(rich_text::read(heap, value)?),
        })
    }
    pub(super) fn input(&self) -> HistoryInput<'_> {
        match self {
            Self::Display => HistoryInput::Display,
            Self::Omit => HistoryInput::Omit,
            Self::Text(text) => HistoryInput::Text(text.into()),
        }
    }
}

impl Session {
    pub(super) fn speech_handle(
        &mut self,
        id: crate::InteractionId,
    ) -> Result<Value, AdapterError> {
        let generation = self.vm.heap_mut().int(id.generation() as i64)?;
        let value = allocate_speech(self.vm.heap_mut(), generation)?;
        Ok(value)
    }

    pub(super) fn dispatch_speech(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        command: SpeechCommand,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let appending =
            matches!(ticket.input, NativeInput::Entry) && matches!(command, SpeechCommand::Append);
        if !appending && budget.with_minimum(1) == 0 {
            return Ok(NativeDispatch::need_work(1));
        }
        if matches!(ticket.input, NativeInput::WaitingFault) {
            self.forward_host_fault(ticket)?;
            return Ok(NativeDispatch::Ready { work: 1 });
        }
        if matches!(command, SpeechCommand::NoteHistory) {
            if self.task() != Some(ticket.task) {
                return Err(AdapterError::Vm(aside_vm::executor::VmError::Effect));
            }
        } else {
            self.check_story_wait_context(ticket)?;
        }
        let identity = if appending {
            match self.prepare_content_id(ticket, budget)? {
                super::content_identity::Preparation::Ready { id, work } => Some((id, work)),
                super::content_identity::Preparation::BudgetYield { required_work } => {
                    return Ok(NativeDispatch::need_work(required_work));
                }
            }
        } else {
            None
        };
        let args = self.vm.host_arguments(ticket)?;
        let heap = self.vm.heap();
        if !is_speech(heap, args[0]) {
            return Err(AdapterError::Input("expected a speech handle"));
        }
        let generation = heap
            .as_int(heap.host_payload(args[0], 1)?)
            .ok_or(AdapterError::Input("invalid speech handle"))? as u64;
        let id = crate::InteractionId {
            identity: self.reading.identity(),
            generation,
        };
        let receiver = args[0];
        if matches!(ticket.input, NativeInput::WaitingReturned) {
            // The original argument remains rooted by this native frame while the
            // interaction waits. Returning it preserves identity without a host root.
            self.respond_ready(ticket, receiver)?;
            return Ok(NativeDispatch::Ready { work: 1 });
        }
        let dialogue = self.reading.open_dialogue(id)?;
        if self.jumping() && matches!(command, SpeechCommand::Revealed) {
            let Some(crate::Interaction::Dialogue(current)) = &mut self.reading.fg.reading_data.active else {
                unreachable!("open dialogue validated above");
            };
            for line in &mut current.lines {
                line.complete_display();
            }
            self.sync_narrative()?;
            self.respond_ready(ticket, receiver)?;
            return Ok(NativeDispatch::Ready { work: 1 });
        }
        if matches!(command, SpeechCommand::NoteHistory) {
            if let Some(index) = self
                .reading
                .fg.reading_data
                .history
                .find_interaction(generation)
            {
                let history = &self.reading.fg.reading_data.history;
                let media = history[index]
                    .lines()
                    .last()
                    .and_then(|line| line.media.as_ref());
                if media.is_some_and(|media| media.notes.len() >= 64) {
                    return Err(AdapterError::Input(
                        "speech history accepts at most 64 notes",
                    ));
                }
                let note = history_media::read_data(heap, args[1])?;
                self.reading
                    .fg.reading_data
                    .history
                    .edit_last_line_media(index, |media| {
                        media.notes.push(note.into());
                    });
                self.reading
                    .fg.reading_data
                    .history
                    .enforce_limits(self.reading.history_limits());
                self.sync_history_media(id)?;
            }
            self.respond_ready(ticket, receiver)?;
            return Ok(NativeDispatch::Ready { work: 1 });
        }
        if matches!(ticket.input, NativeInput::Entry) && !matches!(command, SpeechCommand::Wait) {
            let wait = !matches!(command, SpeechCommand::Append)
                || args[3]
                    .as_bool()
                    .ok_or(AdapterError::Input("wait must be bool"))?;
            if wait && self.reading.completion_pending() {
                return Err(crate::SessionError::CompletionPending.into());
            }
            if matches!(command, SpeechCommand::Append) {
                let text = self.localized_line(ticket, args[1], args[6])?;
                let history = HistoryText::read(heap, args[2])?;
                let tracks = if args[4].tag() == ValueTag::Null {
                    None
                } else {
                    Some(voice_input(heap, args[4], args[5])?)
                };
                let owner = if tracks.as_ref().is_some_and(|tracks| !tracks.is_empty()) {
                    self.activity_owner(ticket.task, Value::NULL)?
                } else {
                    Value::NULL
                };
                let content_id = &identity.as_ref().expect("append identity admitted").0;
                self.reading
                    .append_dialogue(self.owner, id, &text, content_id, history.input())?;
                if let Some(mut tracks) = tracks {
                    if !tracks.is_empty()
                        && !matches!(history, HistoryText::Omit)
                        && let Some(index) = self
                            .reading
                            .fg.reading_data
                            .history
                            .find_interaction(generation)
                    {
                        self.reading
                            .fg.reading_data
                            .history
                            .edit_last_line_media(index, |media| {
                                media
                                    .voices
                                    .extend(tracks.iter().map(|track| track.source.clone()));
                            });
                        self.reading
                            .fg.reading_data
                            .history
                            .enforce_limits(self.reading.history_limits());
                        self.sync_history_media(id)?;
                    } else {
                        self.sync_narrative()?;
                    }
                    if self.reading.skipping_effects().is_some() {
                        tracks.clear();
                    }
                    self.set_dialogue_voices(devices, ticket.task, owner, tracks)?;
                } else {
                    self.sync_narrative()?;
                }
            }
            if wait {
                // Continue once before waiting so the same frame can return its
                // receiver after completion, including across cancellation/save.
                self.continue_at(ticket, 0, &[])?;
            } else {
                self.respond_ready(ticket, receiver)?;
            }
            return Ok(NativeDispatch::Ready {
                work: identity.map_or(1, |(_, work)| work),
            });
        }
        let kind = match (ticket.input, command) {
            (NativeInput::Entry, SpeechCommand::Wait) => {
                if self.reading.completion_pending() {
                    return Err(crate::SessionError::CompletionPending.into());
                }
                PendingInteractionKind::input(StoryInput::Advance(receiver))
            }
            (NativeInput::Continue { .. }, SpeechCommand::Revealed) => {
                if revealed(dialogue) {
                    self.respond_ready(ticket, receiver)?;
                    return Ok(NativeDispatch::Ready { work: 1 });
                }
                PendingInteractionKind::Reveal
            }
            (NativeInput::Continue { .. }, _) => {
                PendingInteractionKind::input(StoryInput::Advance(Value::NULL))
            }
            _ => return Err(AdapterError::Input("invalid speech continuation")),
        };
        match kind {
            PendingInteractionKind::Input { reply, .. } => {
                self.accept_story_input(ticket, id, reply)?;
                self.reading.wait_dialogue(self.owner, id)?;
            }
            PendingInteractionKind::Reveal => {
                self.respond(ticket, HostResponse::Pending(ticket.wait_id()))?;
                self.install_wait(ticket, id, kind);
            }
        }
        Ok(NativeDispatch::Published {
            interaction: id,
            work: 1,
        })
    }

    pub(super) fn record_history(
        &mut self,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let (content_id, work) = match self.prepare_content_id(ticket, budget)? {
            super::content_identity::Preparation::Ready { id, work } => (id, work),
            super::content_identity::Preparation::BudgetYield { required_work } => {
                return Ok(NativeDispatch::need_work(required_work));
            }
        };
        let args = self.vm.host_arguments(ticket)?;
        let text = self.localized_line(ticket, args[0], Value::NULL)?;
        let speaker = if args[1].tag() == ValueTag::Null {
            None
        } else {
            let [id, name] = character_values(self.vm.heap(), args[1])?;
            Some((
                text::read_string(self.vm.heap(), id)?,
                text::read_string(self.vm.heap(), name)?,
            ))
        };
        let locale = self.translations.locale.as_deref().unwrap_or(locale);
        let voices = voice_input(self.vm.heap(), args[2], Value::int(1))?;
        let media = history_media::read(self.vm.heap(), args[3], &voices)?;
        self.reading.record_history_with_media(
            &[DialogueLineInput {
                speaker_id: speaker.as_ref().map(|s| s.0.as_str()),
                speaker_name: speaker.as_ref().map_or("", |s| s.1.as_str()),
                content_id: &content_id,
                text: (&text).into(),
                history: HistoryInput::Display,
            }],
            locale,
            media,
        )?;
        // A script can already hold game.history() and read it immediately
        // after record returns, before yielding to a frame or another service.
        self.sync_narrative()?;
        self.respond_ready(ticket, Value::NULL)?;
        Ok(NativeDispatch::Ready { work })
    }

    pub(super) fn character(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let name = args[0];
        let id = if args[1].tag() == ValueTag::Null {
            name
        } else {
            args[1]
        };
        let info = self.vm.heap().info(id)?;
        if info.kind != ObjectKind::String || info.len == 0 {
            return Err(AdapterError::Input(
                "character id must be a nonempty string",
            ));
        }
        let heap = self.vm.heap_mut();
        if heap.info(name)?.kind != ObjectKind::String {
            return Err(AdapterError::Input("character name must be a string"));
        }
        let fields = heap.alloc_dict()?;
        for (index, (key, field)) in [("id", id), ("name", name)].into_iter().enumerate() {
            let key = heap.alloc_string(key)?;
            heap.dict_store(fields, index as u32, key, field)?;
        }
        let value = heap.alloc_host(
            fields,
            &[Value::int(CHARACTER_TAG), id, name],
            Some(&IMMUTABLE),
        )?;
        set_host_type(heap, value, "reel::types::Character")?;
        self.respond_ready(ticket, value)
    }

    pub(super) fn character_line(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let [id, name] = character_values(self.vm.heap(), args[0])?;
        let text = args[1];
        rich_text::source(self.vm.heap(), text)?;
        let history = args[2];
        if history.as_bool().is_none() {
            rich_text::source(self.vm.heap(), history)?;
        }
        let heap = self.vm.heap_mut();
        let fields = heap.alloc_dict()?;
        let value = heap.alloc_host(fields, &[id, name, text, history], Some(&IMMUTABLE))?;
        set_host_type(heap, value, "reel::types::CharacterLine")?;
        self.respond_ready(ticket, value)
    }

    pub(super) fn character_speak(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait_context(ticket)?;
        let (content_id, work) = match self.prepare_content_id(ticket, budget)? {
            super::content_identity::Preparation::Ready { id, work } => (id, work),
            super::content_identity::Preparation::BudgetYield { required_work } => {
                return Ok(NativeDispatch::need_work(required_work));
            }
        };
        let args = self.vm.host_arguments(ticket)?;
        let [id, name] = character_values(self.vm.heap(), args[0])?;
        let read = |value| text::read_string(self.vm.heap(), value);
        let (id, name) = (read(id)?, read(name)?);
        let text = self.localized_line(ticket, args[1], args[8])?;
        let history = HistoryText::read(self.vm.heap(), args[2])?;
        let reveal_skippable = args[3]
            .as_bool()
            .ok_or(AdapterError::Input("reveal_skippable must be bool"))?;
        let wait = args[4]
            .as_bool()
            .ok_or(AdapterError::Input("wait must be bool"))?;
        let voice = voice_input(self.vm.heap(), args[5], args[6])?;
        let interaction = self.publish_say(
            devices,
            ticket,
            &[DialogueLineInput {
                history: history.input(),
                speaker_id: Some(&id),
                speaker_name: &name,
                content_id: &content_id,
                text: (&text).into(),
            }],
            locale,
            SayOptions {
                reveal_skippable,
                wait,
                voice,
                portrait: args[7],
            },
        )?;
        Ok(NativeDispatch::Published { interaction, work })
    }

    pub(super) fn dispatch_say(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait_context(ticket)?;
        // Reserve the path hash before decoding. Even an already complete
        // reader is retained unchanged when the caller supplies too little work.
        let identity_work = self.content_id_required_work(ticket)?;
        let required_work = identity_work.saturating_add(1);
        let budget = budget.with_minimum(required_work);
        if budget < required_work {
            return Ok(NativeDispatch::need_work(required_work));
        }
        let args = self.vm.host_arguments(ticket)?;
        let reveal_skippable = args[1]
            .as_bool()
            .ok_or(AdapterError::Input("reveal_skippable must be bool"))?;
        let wait = args[2]
            .as_bool()
            .ok_or(AdapterError::Input("wait must be bool"))?;
        let mut reader = match self.fg.scheduler.reader().take() {
            Some(CallReader::Dialogue(reader)) => reader,
            Some(_) => unreachable!("the issued ticket cannot change routes"),
            None => {
                let lines = args[0];
                DialogueReader::new(self.vm.heap_mut(), lines, self.fg.root_owner)?
            }
        };
        let step = reader
            .step(self.vm.heap_mut(), budget - identity_work)
            .and_then(|(done, work)| {
                if done {
                    reader.translate(self, ticket)?;
                }
                Ok((done, work))
            });
        match step {
            Err(AdapterError::AwaitRange) => {
                *self.fg.scheduler.reader() = Some(CallReader::Dialogue(reader));
                Err(AdapterError::AwaitRange)
            }
            Ok((false, work)) => {
                *self.fg.scheduler.reader() = Some(CallReader::Dialogue(reader));
                Ok(NativeDispatch::Decoding { work })
            }
            Ok((true, work)) => {
                let rows = std::mem::take(&mut reader.rows);
                reader.release(self.vm.heap_mut())?;
                let super::content_identity::Preparation::Ready {
                    id: base,
                    work: id_work,
                } = self.prepare_content_id(ticket, NativeBudget::Exact(identity_work))?
                else {
                    unreachable!("the unchanged caller path was admitted before decoding");
                };
                let args = self.vm.host_arguments(ticket)?;
                let voice = voice_input(self.vm.heap(), args[3], args[4])?;
                let portrait = args[5];
                let ids: Vec<_> = (0..rows.len()).map(|i| format!("{base}:line{i}")).collect();
                let inputs: Vec<_> = rows
                    .iter()
                    .zip(&ids)
                    .map(|(row, id)| DialogueLineInput {
                        history: row.3.input(),
                        speaker_id: Some(&row.0),
                        speaker_name: &row.1,
                        text: (&row.2).into(),
                        content_id: id,
                    })
                    .collect();
                let result = self.publish_say(
                    devices,
                    ticket,
                    &inputs,
                    locale,
                    SayOptions {
                        reveal_skippable,
                        wait,
                        voice,
                        portrait,
                    },
                );
                result.map(|interaction| NativeDispatch::Published {
                    interaction,
                    work: work + id_work,
                })
            }
            Err(error) => {
                reader.release(self.vm.heap_mut())?;
                Err(error)
            }
        }
    }
}

pub(super) struct DialogueReader {
    array: Value,
    version: u64,
    count: u32,
    root: RootToken,
    roots: Value,
    current: Option<[Value; 4]>,
    field: usize,
    bytes: Vec<u8>,
    row: [String; 4],
    rows: Vec<(String, String, reel_core::text::Text, HistoryText)>,
    translated: usize,
    rich: [bool; 2],
}
impl DialogueReader {
    fn translate(&mut self, session: &Session, ticket: HostTicket) -> Result<(), AdapterError> {
        let id = session.vm.host_arguments(ticket)?[6];
        let key = text::optional(session.vm.heap(), id)?;
        for (i, (_, _, line, _)) in self.rows.iter_mut().enumerate().skip(self.translated) {
            let suffix = key.as_ref().filter(|_| i > 0).map(|k| format!("{k}.{i}"));
            let original = line.markup().map_or(line.as_ref(), |s| s.as_ref());
            let key = suffix.as_deref().or(key.as_deref());
            if let Some(s) = session.translated(ticket, key, i, original, None)? {
                *line = rich_text::decode(s, line.markup().is_some())?;
            }
            self.translated += 1;
        }
        Ok(())
    }

    fn new(heap: &mut Heap, array: Value, owner: RootOwner) -> Result<Self, AdapterError> {
        let info = heap.info(array)?;
        if info.kind != ObjectKind::Array || info.len == 0 {
            return Err(AdapterError::Input(
                "say requires a nonempty array of character lines",
            ));
        }
        let roots = heap.alloc_array(&[array, Value::NULL])?;
        let root = heap.add_root(owner, RootKind::Host, roots)?;
        Ok(Self {
            array,
            version: info.content_version,
            count: info.len,
            root,
            roots,
            current: None,
            field: 0,
            bytes: Vec::new(),
            row: Default::default(),
            rows: Vec::new(),
            translated: 0,
            rich: [false; 2],
        })
    }
    fn step(&mut self, heap: &mut Heap, budget: u32) -> Result<(bool, u32), AdapterError> {
        if heap.info(self.array)?.content_version != self.version {
            return Err(HeapError::ConcurrentModification.into());
        }
        let mut work = 0;
        while work < budget && self.rows.len() < self.count as usize {
            if self.current.is_none() {
                let line = heap.sequence_get(self.array, self.rows.len() as u32)?;
                if heap.host_payload_len(line)? != 4 {
                    return Err(AdapterError::Input(
                        "say expects character.line(text) values",
                    ));
                }
                let mut values = [
                    heap.host_payload(line, 0)?,
                    heap.host_payload(line, 1)?,
                    heap.host_payload(line, 2)?,
                    heap.host_payload(line, 3)?,
                ];
                for (index, value) in values.iter_mut().enumerate().skip(2) {
                    if index == 3 && value.as_bool().is_some() {
                        continue;
                    }
                    let (source, rich) = rich_text::source(heap, *value)?;
                    *value = source;
                    self.rich[index - 2] = rich;
                }
                for value in &values[..2] {
                    if heap.info(*value)?.kind != ObjectKind::String {
                        return Err(AdapterError::Input("invalid dialogue line"));
                    }
                }
                heap.set_field(self.roots, 1, line)?;
                self.current = Some(values);
                work += 1;
                continue;
            }
            let value = self.current.unwrap()[self.field];
            let len = if value.as_bool().is_some() {
                0
            } else {
                heap.info(value)?.len as usize
            };
            if self.bytes.len() < len {
                let bytes = heap.byte_segment(value, self.bytes.len() as u32)?;
                let count = bytes.len().min((budget - work) as usize);
                self.bytes
                    .try_reserve(count)
                    .map_err(|_| AdapterError::Allocation)?;
                self.bytes.extend_from_slice(&bytes[..count]);
                work += count as u32;
            } else {
                self.row[self.field] = String::from_utf8(std::mem::take(&mut self.bytes))
                    .map_err(|_| AdapterError::Input("invalid UTF-8 string"))?;
                self.field += 1;
                work += 1;
                if self.field == 4 {
                    self.rows
                        .try_reserve(1)
                        .map_err(|_| AdapterError::Allocation)?;
                    let [id, name, text, history] = std::mem::take(&mut self.row);
                    let history = match value.as_bool() {
                        Some(true) => HistoryText::Display,
                        Some(false) => HistoryText::Omit,
                        None => HistoryText::Text(rich_text::decode(history, self.rich[1])?),
                    };
                    self.rows
                        .push((id, name, rich_text::decode(text, self.rich[0])?, history));
                    self.current = None;
                    self.field = 0;
                }
            }
        }
        Ok((self.rows.len() == self.count as usize, work))
    }
    pub fn release(self, heap: &mut Heap) -> Result<(), AdapterError> {
        heap.release_root(self.root)?;
        Ok(())
    }
}
