//! Context-owned observable narrative data, independent of its presentation.
mod contexts;
mod history;
mod projection;
pub(super) use contexts::Contexts;
pub(in crate::aside) use projection::ReadingProjection;

#[derive(Clone, Copy)]
pub(super) enum Command {
    Dialogue,
    Choice,
    History,
    Reading,
    ClearReadProgress,
    ClearHistory,
    SetAuto,
    SetSkip,
    Pause,
    ClearDialogue,
    SelectChoice,
}

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Present one dialogue line on the main story task. `history` accepts true, false,
        /// or replacement text. With `wait: false`, return a speech handle immediately;
        /// call its `append` and `wait` methods to stage the line in segments.
        /// Reveal input completes visible text before advancing an armed wait.
        /// `voice` accepts a path, a {source, volume} track or up to eight simultaneous tracks.
        /// `voice_volume` defaults to 1. Fast-forward keeps paths without playing a skippable line.
        /// `portrait` copies plain data to this history line.
        /// Playback uses the story task's current owner.
        "reel::narrator" | "reel::character::speak";
        /// Create a speaker with a display name and an optional stable id.
        /// Calling the speaker presents a line; `.line(text)` creates data for `say`.
        "reel::character";
        /// Create immutable line data for `say`, preserving this speaker and history text.
        /// This prepares content without starting a dialogue interaction.
        "reel::character::line";
        /// Present an array of character line values as one dialogue interaction.
        /// All lines share reveal and advance; `wait: false` returns its speech handle.
        /// `voice` and `voice_volume` follow the single-line dialogue rules and play once
        /// for the whole group. The first retained history line holds the voice paths and
        /// the optional plain-data `portrait`.
        /// For a resumable group composed by script calls, use `wait: false` and
        /// call `speech.wait()` in a declared flow to save the active group's wait.
        /// Use the observable dialogue lines to construct the visual arrangement.
        "reel::say";
        /// Append plain or rich text to the current single-speaker speech handle.
        /// Keep its already revealed prefix and history entry. `history` selects the
        /// appended history text. Wait for advance by default; `wait: false` returns
        /// immediately for sounds or choreography before the next advance point.
        /// `voice` and `voice_volume` have the same meaning as in narrator. Omitting
        /// voice keeps current automatic playback. A retained append adds its paths.
        /// Return the same Speech in either case so further operations can be chained.
        /// A newer dialogue or choice retires the handle.
        "reel::speech::append";
        /// Copy one plain-data note to the last retained line of this open Speech.
        /// Notes are exposed in order by the history line. The method returns this Speech.
        /// When the line has no retained history, no note is copied.
        "reel::speech::note_history";
        /// Arm and wait for advance on the current speech handle. May be called again
        /// after an append. The handle belongs to the main story task and survives saves.
        /// Return the same Speech after the advancement checkpoint.
        "reel::speech::wait";
        /// Wait for this speech's text and inline pauses to finish, then return the same
        /// Speech. This observes playback without arming advance or recording a read
        /// checkpoint. Manual reveal and the normal playback policy continue to apply.
        /// Author-owned visual effects remain separate ordinary activities.
        ///
        /// ```aside
        /// use reel::types::Speech;
        /// fn main() {
        ///     let line: Speech = narrator("Listen.", wait: false);
        ///     line.revealed().append("\nThe wind is quiet.", wait: false).wait();
        /// }
        /// ```
        "reel::speech::revealed";
        /// Return the active reading context's observable dialogue view: lines, text, reveal, active, ready,
        /// speaker_name, speaker_id, content_id, read and advance_requested. Bind these values to ordinary
        /// text nodes. `ready` means printing and inline pauses have completed.
        /// `advance_requested` records an accepted manual advance for the active segment,
        /// including ready text. Protected incomplete reveal and playback do not set it.
        /// Append, new dialogue and clear reset it. The root field is false after
        /// the interaction ends. Older displayed rows retain their last
        /// projected value; current_line_ids identifies the active segment's lines.
        /// `voice` is the most recent automatically started Playback in this context,
        /// or null. Awaiting it is separate from dialogue advance.
        /// Capture this object when constructing a component. A later getter,
        /// including an event callback's getter, selects the then-active context.
        "reel::game::dialogue";
        /// Clear displayed lines and ADV fields while retaining the current speech's
        /// wait and advance ownership. History entries are retained. Append displays
        /// the updated speech again. A checkpoint of the current speech preserves
        /// the cleared display state.
        "reel::dialogue::clear";
        /// Return the active reading context's observable choice view with options and active. Call `.select(option.id)`
        /// from an authored control using the opaque id of a current option. The option's
        /// string key is author data; it is not the input identity accepted by select.
        "reel::game::choice";
        /// Present an array of `{key, label}` options and wait on the main story task.
        /// Return the selected string key. Render the options through `game.choice()`.
        "reel::choose";
        /// Submit the opaque `id` of a current choice option. Return true when the input
        /// is accepted, or false for a stale/unrecognized id or disallowed input owner.
        /// The waiting `choose` call returns that option's author-supplied string key.
        "reel::choice::select";
        /// Return the active reading context's observable dialogue history collection.
        /// Entries retain their speaker, text and content identity independently of layout.
        /// Each line exposes `voices` in track order, the first path as `voice`, its `portrait`,
        /// and any `notes` submitted with Speech.note_history.
        /// Each reading defaults to 200 recent lines and 1 MiB of logical history
        /// storage, releasing older rows in batches. The newest line remains readable
        /// when its own payload exceeds that allowance. Retained row IDs stay fixed.
        /// Configure this policy through the history_limit and history_bytes fields of game.configure.
        /// Capture the array in a component and refresh from that same array.
        "reel::game::history";
        /// Append plain or rich text to history without presenting dialogue.
        /// Pass a Character as `speaker` to record its display name and stable id.
        /// `voice` records paths for replay and `portrait` copies plain data.
        "reel::game::record";
        /// Replace this Reading's dialogue voice with a path, track, or array of tracks.
        /// Explicit replay works during fast-forward. The optional owner controls its lifetime.
        "reel::game::replay_voice";
        /// Return the active reading context's observable controls: auto, paused,
        /// delay, skipping and auto_ready. Direct getters inside derive follow
        /// context switches; captured objects retain their original context.
        /// Capture this context's object in components. Its set_auto, set_skip and
        /// pause methods control that context even while another context is active.
        /// On exit, retained models keep their last values; control operations fail.
        "reel::game::reading";
        /// Pause or resume dialogue reveal and automatic advancement. Other tasks,
        /// animations and media keep running, so menus can own their own behavior.
        /// Return the same Reading. Retiring its context releases this pause.
        "reel::reading::pause";
        /// Configure automatic dialogue advance. Null arguments preserve the current value
        /// or binding. `enabled` accepts bool; `delay` accepts nonnegative finite seconds.
        /// `condition` accepts bool or a bind/derive reference and resolves to auto_ready.
        /// False resets only the automatic countdown; reveal, manual input, skip and
        /// [next] continue normally. True replaces any previous condition binding.
        /// Once ready, wait the full delay after presentation. Bindings survive saves.
        /// Segmented speech advances only at `wait`.
        /// The condition belongs to this context; delay is shared across contexts.
        /// Return the same Reading.
        "reel::reading::set_auto";
        /// Enable or disable dialogue skipping. `unread` permits unread content;
        /// `after_choices` keeps skipping after a choice. Both options default to false.
        /// Return the same Reading.
        "reel::reading::set_skip";
        /// Clear the session's accumulated read-content identities.
        "reel::game::clear_read_progress";
        /// Discard older history entries and retain up to the last `keep_last` lines
        /// within the reading's automatic history window. Retained IDs stay fixed.
        /// The default zero clears this context's history. Return the same Reading.
        "reel::reading::clear_history";
    }
}
use super::*;
use crate::{DialogueInteraction, DialogueLine, InteractionView};
use aside_vm::{Heap, ObjectKind, PropertyId, ValueTag};

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named, nullable, number};
    let text = TypeHint::Union(vec![TypeHint::String, named("reel::types::RichText")]);
    let reading = named("reel::types::Reading");
    api.refine(
        "reel::game::record",
        TypeHint::Null,
        &[
            ("text", text.clone()),
            ("speaker", nullable(named("reel::types::Character"))),
            ("voice", super::dialogue::voice_type()),
        ],
    );
    api.refine(
        "reel::game::replay_voice",
        TypeHint::Null,
        &[
            ("voice", super::dialogue::voice_type()),
            ("owner", super::scopes::owner_type()),
        ],
    );
    api.refine(
        "reel::reading::clear_history",
        reading.clone(),
        &[("reading", reading.clone()), ("keep_last", TypeHint::Int)],
    );
    api.refine(
        "reel::reading::pause",
        reading.clone(),
        &[("reading", reading.clone()), ("paused", TypeHint::Bool)],
    );
    api.refine(
        "reel::reading::set_auto",
        reading.clone(),
        &[
            ("reading", reading.clone()),
            ("enabled", nullable(TypeHint::Bool)),
            ("delay", nullable(number())),
            (
                "condition",
                nullable(TypeHint::Union(vec![TypeHint::Bool, named("Binding")])),
            ),
        ],
    );
    api.refine(
        "reel::reading::set_skip",
        reading.clone(),
        &[
            ("reading", reading),
            ("enabled", TypeHint::Bool),
            ("unread", TypeHint::Bool),
            ("after_choices", TypeHint::Bool),
        ],
    );
    let mut dialogue = Vec::new();
    for (name, ty, documentation) in [
        (
            "lines",
            TypeHint::Array,
            "Lines on the displayed dialogue page, including retained lines in append mode.",
        ),
        (
            "current_line_ids",
            TypeHint::Array,
            "Opaque ids of lines belonging to the active dialogue interaction.",
        ),
        (
            "speaker_name",
            TypeHint::String,
            "Display name of the first line in the most recent dialogue group. An unnamed speaker yields an empty string.",
        ),
        (
            "text",
            text,
            "Plain or rich text of the first line in the most recent dialogue group.",
        ),
        (
            "reveal",
            TypeHint::Int,
            "Number of revealed UTF-8 bytes in the first line's plain text.",
        ),
        (
            "active",
            TypeHint::Bool,
            "Whether a dialogue interaction is active in this reading context.",
        ),
        (
            "read",
            TypeHint::Bool,
            "Whether the dialogue group had already been read when it appeared.",
        ),
        (
            "speaker_id",
            nullable(TypeHint::String),
            "Stable Character id for the first line in the most recent dialogue group, or null.",
        ),
        (
            "content_id",
            nullable(TypeHint::String),
            "Stable content id for the first line in the most recent dialogue group, or null.",
        ),
        (
            "ready",
            TypeHint::Bool,
            "Whether all text and inline pauses in the active dialogue have finished.",
        ),
        (
            "advance_requested",
            TypeHint::Bool,
            "Whether manual input requested advancement of the current dialogue segment.",
        ),
        (
            "voice",
            nullable(named("reel::types::Playback")),
            "First voice playback handle. Unvoiced or skipped dialogue yields null.",
        ),
        (
            "voices",
            TypeHint::Array,
            "Read-only voice playback handles in track order.",
        ),
    ] {
        dialogue.push(Member::field(
            "reel::types::Dialogue",
            name,
            ty,
            None,
            documentation,
            None,
        ));
    }
    dialogue.push(Member::method(
        api.native("reel::dialogue::clear").clone().bound("clear"),
    ));
    api.types.push(NamedType::new(
        "reel::types::Dialogue",
        "A reading context's observable dialogue lines and advancement state.",
        dialogue,
    ));
    let mut choice = vec![
        Member::field(
            "reel::types::Choice",
            "options",
            TypeHint::Array,
            None,
            "Currently available choice options.",
            None,
        ),
        Member::field(
            "reel::types::Choice",
            "active",
            TypeHint::Bool,
            None,
            "Whether a choice is accepting input.",
            None,
        ),
    ];
    choice.push(Member::method(
        api.native("reel::choice::select").clone().bound("select"),
    ));
    api.types.push(NamedType::new(
        "reel::types::Choice",
        "The current observable choice and its selection method.",
        choice,
    ));
    let mut reading: Vec<Member> = [
        (
            "auto",
            TypeHint::Bool,
            "Whether automatic advancement is enabled.",
        ),
        (
            "paused",
            TypeHint::Bool,
            "Whether authored reading controls pause this context.",
        ),
        (
            "delay",
            TypeHint::Float,
            "Automatic advancement delay in seconds.",
        ),
        (
            "skipping",
            TypeHint::Bool,
            "Whether fast-forward is enabled.",
        ),
        (
            "skip_unread",
            TypeHint::Bool,
            "Whether fast-forward may advance unread dialogue.",
        ),
        (
            "skip_after_choices",
            TypeHint::Bool,
            "Whether fast-forward stays enabled after resolving a choice.",
        ),
        (
            "auto_ready",
            TypeHint::Bool,
            "Whether the author's condition permits the automatic advancement countdown.",
        ),
    ]
    .into_iter()
    .map(|(name, ty, documentation)| {
        Member::field("reel::types::Reading", name, ty, None, documentation, None)
    })
    .collect();
    for method in ["set_auto", "set_skip", "pause", "clear_history"] {
        let symbol = format!("reel::reading::{method}");
        api.native_mut(&symbol).returns_parameter("reading");
        reading.push(Member::method(api.native(&symbol).clone().bound(method)));
    }
    api.types.push(NamedType::new(
        "reel::types::Reading",
        "A reading context's observable controls and receiver-based operations.",
        reading,
    ));
    for (function, ty) in [
        ("dialogue", "Dialogue"),
        ("choice", "Choice"),
        ("reading", "Reading"),
    ] {
        api.refine(
            &format!("reel::game::{function}"),
            named(&format!("reel::types::{ty}")),
            &[],
        );
    }
    api.refine("reel::game::history", TypeHint::Array, &[]);
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum DialogueField {
    Lines,
    CurrentLineIds,
    SpeakerName,
    Text,
    Reveal,
    Active,
    Read,
    SpeakerId,
    ContentId,
    Ready,
    AdvanceRequested,
    Voice,
    Voices,
}
#[derive(Clone, Copy)]
#[repr(u32)]
enum LineField {
    Id,
    SpeakerName,
    Text,
    Reveal,
    SpeakerId,
    ContentId,
    Ready,
    Read,
    AdvanceRequested,
}

fn line_id(id: crate::DialogueLineId) -> String {
    format!("{}:{}", id.interaction_id().generation(), id.index())
}

#[derive(Clone, Copy)]
struct LineValues {
    id: Value,
    speaker_id: Value,
    speaker_name: Value,
    content_id: Value,
    text: Value,
}

impl LineValues {
    fn from_row(heap: &Heap, row: Value) -> Result<Self, HeapError> {
        let field = |field: LineField| {
            heap.host_property(PropertyId {
                host: row,
                field: field as u32,
            })
        };
        Ok(Self {
            id: field(LineField::Id)?,
            speaker_id: field(LineField::SpeakerId)?,
            speaker_name: field(LineField::SpeakerName)?,
            content_id: field(LineField::ContentId)?,
            text: field(LineField::Text)?,
        })
    }

    fn dialogue_record(
        self,
        heap: &mut Heap,
        progress: DialogueProgress,
    ) -> Result<Value, AdapterError> {
        record(
            heap,
            &[
                ("id", self.id),
                ("speaker_name", self.speaker_name),
                ("text", self.text),
                ("reveal", Value::int(progress.reveal as i64)),
                ("speaker_id", self.speaker_id),
                ("content_id", self.content_id),
                ("ready", Value::bool(progress.ready)),
                ("read", Value::bool(progress.read)),
                ("advance_requested", Value::bool(progress.requested)),
            ],
            &[],
        )
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct DialogueProgress {
    reveal: usize,
    read: bool,
    ready: bool,
    requested: bool,
}

impl DialogueProgress {
    fn line(line: &DialogueLine) -> Self {
        Self {
            reveal: line.reveal().visible_bytes.end,
            read: line.previously_read(),
            ready: line.playback_complete(),
            requested: line.advance_requested(),
        }
    }

    fn group() -> Self {
        Self {
            read: true,
            ready: true,
            ..Self::default()
        }
    }

    /// The first line drives ADV text. Read and ready apply to the whole group.
    fn include(&mut self, index: usize, line: Self) {
        if index == 0 {
            self.reveal = line.reveal;
        }
        self.read &= line.read;
        self.ready &= line.ready;
        self.requested |= line.requested;
    }

    fn publish_row(self, heap: &mut Heap, row: Value) -> Result<(), AdapterError> {
        for (field, value) in [
            (LineField::Reveal, Value::int(self.reveal as i64)),
            (LineField::Read, Value::bool(self.read)),
            (LineField::Ready, Value::bool(self.ready)),
            (LineField::AdvanceRequested, Value::bool(self.requested)),
        ] {
            publish(heap, row, field as u32, value)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum ProjectedInteraction {
    Idle,
    Dialogue {
        id: InteractionId,
        text_revision: u64,
        // A traced payload on the dialogue model keeps rows alive while cleared.
        rows: Value,
    },
    Choice(InteractionId),
}

impl ProjectedInteraction {
    fn id(self) -> Option<InteractionId> {
        match self {
            Self::Idle => None,
            Self::Dialogue { id, .. } | Self::Choice(id) => Some(id),
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum ChoiceField {
    Options,
    Active,
}
#[repr(u32)]
enum OptionField {
    Id,
}

fn push_option(
    heap: &mut Heap,
    options: Value,
    index: usize,
    key: Value,
    label: Value,
) -> Result<(), AdapterError> {
    let id = record(heap, &[], &[Value::int(index as i64)])?;
    let row = record(heap, &[("id", id), ("key", key), ("label", label)], &[])?;
    heap.array_push(options, row)?;
    Ok(())
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum ReadingField {
    Auto,
    Paused,
    Delay,
    Skipping,
    SkipUnread,
    SkipAfterChoices,
    AutoReady,
}

pub(super) struct Narrative {
    dialogue: Value,
    choice: Value,
    interaction: ProjectedInteraction,
    pub(in crate::aside) page: crate::reading::checkpoint::DisplayPage,
    roots: Value,
    root: RootToken,
    reading: Value,
    auto_condition: Value,
    reading_values: [Value; 7],
    #[cfg(test)]
    pub(super) reading_publishes: usize,
    history: Option<history::History>,
}

use super::observable::{array, publish, record};

pub(super) static AUTO_CONDITION: aside_vm::HostPropertyValidator =
    aside_vm::HostPropertyValidator::new("reel.auto-condition", 1, auto_condition_validator);

pub(super) fn auto_condition_validator(
    _: &aside_vm::PropertyRead<'_>,
    _: Value,
    _: u32,
    value: Value,
) -> Result<(), HeapError> {
    value.as_bool().map(|_| ()).ok_or(HeapError::TypeMismatch)
}

fn clear_collection(heap: &mut Heap, host: Value, field: u32) -> Result<(), AdapterError> {
    let current = heap.host_property(PropertyId { host, field })?;
    if heap.sequence_len(current)? != 0 {
        let empty = array(heap)?;
        publish(heap, host, field, empty)?;
    }
    Ok(())
}

impl Narrative {
    #[cfg(test)]
    pub(super) fn condition_weak(&self, heap: &Heap) -> Result<aside_vm::WeakHandle, HeapError> {
        let (source, _) = heap.property_source(PropertyId {
            host: self.auto_condition,
            field: 0,
        })?;
        heap.downgrade(heap.derived_closure(source.host)?)
    }

    fn condition(&self, heap: &Heap) -> Result<bool, AdapterError> {
        heap.host_property(PropertyId {
            host: self.auto_condition,
            field: 0,
        })?
        .as_bool()
        .ok_or(AdapterError::Input("auto condition requires bool"))
    }
    fn new(heap: &mut Heap, owner: RootOwner) -> Result<Self, AdapterError> {
        let lines = array(heap)?;
        let ids = array(heap)?;
        let options = array(heap)?;
        let empty = heap.alloc_string("")?;
        let voices = super::observable::array(heap)?;
        let dialogue = record(
            heap,
            &[
                ("lines", lines),
                ("current_line_ids", ids),
                ("speaker_name", empty),
                ("text", empty),
                ("reveal", Value::int(0)),
                ("active", Value::bool(false)),
                ("read", Value::bool(false)),
                ("speaker_id", Value::NULL),
                ("content_id", Value::NULL),
                ("ready", Value::bool(false)),
                ("advance_requested", Value::bool(false)),
                ("voice", Value::NULL),
                ("voices", voices),
            ],
            &[Value::NULL],
        )?;
        let choice = record(
            heap,
            &[("options", options), ("active", Value::bool(false))],
            &[],
        )?;
        let reading = record(
            heap,
            &[
                ("auto", Value::bool(false)),
                ("paused", Value::bool(false)),
                ("delay", Value::float(2.)),
                ("skipping", Value::bool(false)),
                ("skip_unread", Value::bool(false)),
                ("skip_after_choices", Value::bool(false)),
                ("auto_ready", Value::bool(true)),
            ],
            &[],
        )?;
        let fields = heap.alloc_dict()?;
        let key = heap.alloc_string("condition")?;
        heap.dict_store(fields, 0, key, Value::bool(true))?;
        let auto_condition = heap.alloc_host(fields, &[], Some(&AUTO_CONDITION))?;
        heap.observe_host_properties(auto_condition, 1, 0)?;
        let roots = heap.alloc_array(&[dialogue, choice, reading, auto_condition])?;
        for (value, ty) in [
            (dialogue, "reel::types::Dialogue"),
            (choice, "reel::types::Choice"),
            (reading, "reel::types::Reading"),
        ] {
            set_host_type(heap, value, ty)?;
        }
        let root = heap.add_root(owner, RootKind::Host, roots)?;
        Ok(Self {
            dialogue,
            choice,
            interaction: ProjectedInteraction::Idle,
            page: Default::default(),
            roots,
            root,
            reading,
            auto_condition,
            reading_values: [Value::NULL; 7],
            #[cfg(test)]
            reading_publishes: 0,
            history: None,
        })
    }

    fn sync_reading(&mut self, heap: &mut Heap, session: &Session) -> Result<(), AdapterError> {
        let reading = session.reading();
        let fields = [
            (ReadingField::Auto, Value::bool(reading.automatic())),
            (ReadingField::AutoReady, Value::bool(reading.auto_ready())),
            (ReadingField::Paused, Value::bool(reading.paused())),
            (ReadingField::Skipping, Value::bool(reading.skipping())),
            (ReadingField::SkipUnread, Value::bool(reading.skip_unread())),
            (
                ReadingField::SkipAfterChoices,
                Value::bool(reading.skip_after_choices()),
            ),
            (
                ReadingField::Delay,
                Value::float(reading.delay().as_secs_f64()),
            ),
        ];
        for (field, value) in fields {
            self.publish_control(heap, field, value)?;
        }
        Ok(())
    }

    fn publish_control(
        &mut self,
        heap: &mut Heap,
        field: ReadingField,
        value: Value,
    ) -> Result<(), AdapterError> {
        let previous = &mut self.reading_values[field as usize];
        if !previous.same_bits(value) {
            publish(heap, self.reading, field as u32, value)?;
            *previous = value;
            #[cfg(test)]
            {
                self.reading_publishes += 1;
            }
        }
        Ok(())
    }

    fn publish_first(
        &self,
        heap: &mut Heap,
        first: Option<LineValues>,
    ) -> Result<(), AdapterError> {
        let (name, text, speaker, content) = match first {
            Some(line) => (
                line.speaker_name,
                line.text,
                line.speaker_id,
                line.content_id,
            ),
            None => {
                let empty = heap.alloc_string("")?;
                (empty, empty, Value::NULL, Value::NULL)
            }
        };
        for (field, value) in [
            (DialogueField::SpeakerName, name),
            (DialogueField::Text, text),
            (DialogueField::SpeakerId, speaker),
            (DialogueField::ContentId, content),
        ] {
            publish(heap, self.dialogue, field as u32, value)?;
        }
        Ok(())
    }

    /// Read and reveal describe the visible page. A cleared, still-active
    /// speech keeps receiving manual input independently of that page.
    fn publish_progress(
        &self,
        heap: &mut Heap,
        progress: DialogueProgress,
    ) -> Result<(), AdapterError> {
        let active = matches!(self.interaction, ProjectedInteraction::Dialogue { .. });
        let visible = !self.page.cleared;
        for (field, value) in [
            (
                DialogueField::Reveal,
                Value::int(if visible { progress.reveal as i64 } else { 0 }),
            ),
            (DialogueField::Read, Value::bool(visible && progress.read)),
            (
                DialogueField::Ready,
                Value::bool(visible && active && progress.ready),
            ),
            (
                DialogueField::AdvanceRequested,
                Value::bool(active && progress.requested),
            ),
        ] {
            publish(heap, self.dialogue, field as u32, value)?;
        }
        Ok(())
    }

    fn install_interaction(
        &mut self,
        heap: &mut Heap,
        next: ProjectedInteraction,
    ) -> Result<(), AdapterError> {
        let rows = match next {
            ProjectedInteraction::Dialogue { rows, .. } => rows,
            _ => Value::NULL,
        };
        publish(
            heap,
            self.dialogue,
            DialogueField::Active as u32,
            Value::bool(matches!(next, ProjectedInteraction::Dialogue { .. })),
        )?;
        publish(
            heap,
            self.choice,
            ChoiceField::Active as u32,
            Value::bool(matches!(next, ProjectedInteraction::Choice(_))),
        )?;
        if !matches!(next, ProjectedInteraction::Dialogue { .. }) {
            for field in [DialogueField::Ready, DialogueField::AdvanceRequested] {
                publish(heap, self.dialogue, field as u32, Value::bool(false))?;
            }
        }
        // Keep the old projection rooted through all fallible property writes.
        heap.set_host_payload(self.dialogue, 0, rows)?;
        self.interaction = next;
        Ok(())
    }

    fn clear_display(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        clear_collection(heap, self.dialogue, DialogueField::Lines as u32)?;
        clear_collection(heap, self.dialogue, DialogueField::CurrentLineIds as u32)?;
        self.publish_first(heap, None)?;
        self.page.clear();
        self.publish_progress(heap, DialogueProgress::default())
    }

    fn settle_dialogue(
        &mut self,
        heap: &mut Heap,
        id: InteractionId,
        rows: Value,
    ) -> Result<DialogueProgress, AdapterError> {
        let settled = self.page.settle(id);
        let mut progress = DialogueProgress::group();
        for i in 0..heap.sequence_len(rows)? {
            let row = heap.sequence_get(rows, i)?;
            let reveal = if let Some(line) = settled.get(i as usize) {
                let state = DialogueProgress::line(line);
                progress.include(i as usize, state);
                state.reveal
            } else {
                // A script can still hold a row from a cleared speech.
                let text = heap.host_property(PropertyId {
                    host: row,
                    field: LineField::Text as u32,
                })?;
                super::rich_text::len(heap, text)?
            };
            publish(
                heap,
                row,
                LineField::Reveal as u32,
                Value::int(reveal as i64),
            )?;
            publish(heap, row, LineField::Ready as u32, Value::bool(true))?;
        }
        Ok(progress)
    }

    /// A new interaction owns new row identities. An append after clear
    /// puts the same speech's retained rows back on the visible page.
    fn show_dialogue(
        &mut self,
        heap: &mut Heap,
        dialogue: &DialogueInteraction,
        retained: Option<Value>,
    ) -> Result<DialogueProgress, AdapterError> {
        let rows = match retained {
            Some(rows) => rows,
            None => heap.alloc_array(&[])?,
        };
        let ids = array(heap)?;
        let lines = heap.host_property(PropertyId {
            host: self.dialogue,
            field: DialogueField::Lines as u32,
        })?;
        let mut first = None;
        let mut progress = DialogueProgress::group();
        progress.read = dialogue.previously_read();
        for (index, line) in dialogue.lines().iter().enumerate() {
            let state = DialogueProgress::line(line);
            progress.include(index, state);
            let text = super::rich_text::alloc(heap, line.content().styled())?;
            let fields = if retained.is_some() {
                let row = heap.sequence_get(rows, index as u32)?;
                publish(heap, row, LineField::Text as u32, text)?;
                state.publish_row(heap, row)?;
                LineValues::from_row(heap, row)?
            } else {
                let fields = LineValues {
                    id: heap.alloc_string(&line_id(line.id()))?,
                    speaker_id: line
                        .speaker_id()
                        .map_or(Ok(Value::NULL), |id| heap.alloc_string(id))?,
                    content_id: heap.alloc_string(line.content_id())?,
                    speaker_name: heap.alloc_string(line.speaker_name())?,
                    text,
                };
                let row = fields.dialogue_record(heap, state)?;
                heap.array_push(rows, row)?;
                fields
            };
            heap.array_push(ids, fields.id)?;
            first.get_or_insert(fields);
        }
        // Finish allocation of the whole group before exposing its rows.
        for index in 0..heap.sequence_len(rows)? {
            heap.array_push(lines, heap.sequence_get(rows, index)?)?;
        }
        publish(
            heap,
            self.dialogue,
            DialogueField::CurrentLineIds as u32,
            ids,
        )?;
        self.publish_first(heap, first)?;
        if retained.is_none() {
            self.install_interaction(
                heap,
                ProjectedInteraction::Dialogue {
                    id: dialogue.id(),
                    text_revision: dialogue.text_revision,
                    rows,
                },
            )?;
        }
        self.page.show(dialogue);
        Ok(progress)
    }

    fn update_dialogue(
        &mut self,
        heap: &mut Heap,
        dialogue: &DialogueInteraction,
        rows: Value,
        update_text: bool,
    ) -> Result<(), AdapterError> {
        if self.page.cleared && update_text {
            let progress = self.show_dialogue(heap, dialogue, Some(rows))?;
            return self.publish_progress(heap, progress);
        }
        let mut progress = DialogueProgress::group();
        progress.read = dialogue.previously_read();
        let mut changed = dialogue.lines().is_empty();
        for (index, line) in dialogue.lines().iter().enumerate() {
            let state = DialogueProgress::line(line);
            progress.include(index, state);
            let saved = self.page.current_line_mut(dialogue, index);
            if update_text
                || saved
                    .as_deref()
                    .is_none_or(|old| DialogueProgress::line(old) != state)
            {
                changed = true;
                let row = heap.sequence_get(rows, index as u32)?;
                if update_text {
                    let text = super::rich_text::alloc(heap, line.content().styled())?;
                    publish(heap, row, LineField::Text as u32, text)?;
                    if index == 0 {
                        publish(heap, self.dialogue, DialogueField::Text as u32, text)?;
                    }
                }
                state.publish_row(heap, row)?;
            }
            if let Some(saved) = saved {
                saved.revealed_count = line.revealed_count;
                saved.advance_requested = line.advance_requested;
                saved.previously_read = line.previously_read;
                saved.timing.clone_from(&line.timing);
                if update_text {
                    saved.content.clone_from(&line.content);
                    saved
                        .grapheme_boundaries
                        .clone_from(&line.grapheme_boundaries);
                }
            }
        }
        if changed {
            self.publish_progress(heap, progress)?;
        }
        Ok(())
    }

    fn select_choice(
        &self,
        session: &mut Session,
        owner: OwnerHandle,
        heap: &Heap,
        input: Value,
    ) -> Result<bool, HeapError> {
        let (ProjectedInteraction::Choice(projected), Some(InteractionView::Choice(current))) =
            (self.interaction, session.view().interaction)
        else {
            return Ok(false);
        };
        if current.id() != projected
            || input.tag() != ValueTag::Object
            || heap.info(input)?.kind != ObjectKind::Host
            || heap.host_payload_len(input)? != 1
        {
            return Ok(false);
        }
        let Some(index) = heap
            .host_payload(input, 0)?
            .as_int()
            .and_then(|index| u32::try_from(index).ok())
        else {
            return Ok(false);
        };
        if index as usize >= current.options().len() {
            return Ok(false);
        }
        // A position only finds a candidate. The id must be the very object
        // exposed for this row, even if an earlier choice reused its key.
        let options = heap.host_property(PropertyId {
            host: self.choice,
            field: ChoiceField::Options as u32,
        })?;
        let row = heap.sequence_get(options, index)?;
        let id = heap.host_property(PropertyId {
            host: row,
            field: OptionField::Id as u32,
        })?;
        Ok(id.same_bits(input)
            && session
                .select_projected_choice(owner, projected, index as usize)
                .is_ok())
    }

    fn switch_interaction(
        &mut self,
        heap: &mut Heap,
        active: Option<InteractionView<'_>>,
    ) -> Result<(), AdapterError> {
        let settled = match self.interaction {
            ProjectedInteraction::Dialogue { id, rows, .. } => {
                Some(self.settle_dialogue(heap, id, rows)?)
            }
            ProjectedInteraction::Choice(_) => {
                clear_collection(heap, self.choice, ChoiceField::Options as u32)?;
                None
            }
            ProjectedInteraction::Idle => None,
        };
        if let Some(InteractionView::Dialogue(dialogue)) = active {
            let progress = self.show_dialogue(heap, dialogue, None)?;
            return self.publish_progress(heap, progress);
        }
        let next = if let Some(InteractionView::Choice(choice)) = active {
            let options = array(heap)?;
            for (index, option) in choice.options().iter().enumerate() {
                let key = heap.alloc_string(option.key())?;
                let label = heap.alloc_string(option.label())?;
                push_option(heap, options, index, key, label)?;
            }
            publish(heap, self.choice, ChoiceField::Options as u32, options)?;
            ProjectedInteraction::Choice(choice.id())
        } else {
            ProjectedInteraction::Idle
        };
        self.install_interaction(heap, next)?;
        if let Some(progress) = settled {
            clear_collection(heap, self.dialogue, DialogueField::CurrentLineIds as u32)?;
            self.publish_progress(heap, progress)?;
        }
        Ok(())
    }

    pub(super) fn sync(&mut self, heap: &mut Heap, session: &Session) -> Result<(), AdapterError> {
        let active = session.view().interaction;
        let changed = self.interaction.id() != active.map(|view| view.id());
        if changed {
            self.switch_interaction(heap, active)?;
        }
        let mut update_text = false;
        let current = match (active, self.interaction) {
            (
                Some(InteractionView::Dialogue(dialogue)),
                ProjectedInteraction::Dialogue {
                    rows,
                    text_revision,
                    ..
                },
            ) => {
                if !changed {
                    update_text = dialogue.text_revision != text_revision;
                    self.update_dialogue(heap, dialogue, rows, update_text)?;
                }
                Some((dialogue, rows))
            }
            _ => None,
        };
        self.sync_reading(heap, session)?;
        if let Some(history) = &mut self.history {
            history.sync(heap, session, current, self.roots)?;
        }
        if update_text && let Some((dialogue, rows)) = current {
            if let Some(history) = &mut self.history {
                history.update_dialogue(heap, session, dialogue, rows)?;
            }
            self.interaction = ProjectedInteraction::Dialogue {
                id: dialogue.id(),
                rows,
                text_revision: dialogue.text_revision,
            };
        }
        Ok(())
    }
}

impl SessionVm {
    pub(crate) fn checkpoint_display(&self) -> Option<&crate::reading::checkpoint::DisplayPage> {
        self.narratives.current.as_ref().map(|model| &model.page)
    }

    pub(super) fn sync_auto_condition(
        &mut self,
        session: &mut Session,
    ) -> Result<(), AdapterError> {
        if let Some(model) = &self.narratives.current {
            session.set_auto_condition(model.condition(self.vm.heap())?);
        }
        self.sync_context_conditions(session)?;
        Ok(())
    }

    /// Publish reading controls and accepted narrative input at the stable input boundary.
    pub fn sync_reading(&mut self, session: &Session) -> Result<(), AdapterError> {
        self.same_session(session)?;
        if self.phase.active()
            && self.scheduler.batch_closed()
            && self.scheduler.derived().is_none()
            && self.narratives.current.is_some()
        {
            self.sync_narrative(session)?;
        }
        Ok(())
    }

    pub(super) fn sync_narrative(&mut self, session: &Session) -> Result<(), AdapterError> {
        if let Some(model) = &mut self.narratives.current {
            model.sync(self.vm.heap_mut(), session)?;
        }
        Ok(())
    }
    pub(super) fn sync_history_media(
        &mut self,
        session: &Session,
        id: InteractionId,
    ) -> Result<(), AdapterError> {
        self.sync_narrative(session)?;
        if let Some(history) = self
            .narratives
            .current
            .as_mut()
            .and_then(|model| model.history.as_mut())
        {
            history.sync_line_media(self.vm.heap_mut(), session.view().history, id.generation())?;
        }
        Ok(())
    }
    pub(in crate::aside) fn dialogue_voices(&self) -> Result<Value, AdapterError> {
        let Some(model) = &self.narratives.current else {
            return Ok(Value::NULL);
        };
        Ok(self.vm.heap().host_property(PropertyId {
            host: model.dialogue,
            field: DialogueField::Voices as u32,
        })?)
    }

    pub(in crate::aside) fn publish_dialogue_voices(
        &mut self,
        handles: &[Value],
    ) -> Result<(), AdapterError> {
        let dialogue = self
            .narratives
            .ensure_current(self.vm.heap_mut(), self.root_owner)?
            .dialogue;
        let heap = self.vm.heap_mut();
        let voices = heap.alloc_array(handles)?;
        heap.observe_readonly_collection(voices)?;
        publish(
            heap,
            dialogue,
            DialogueField::Voice as u32,
            handles.first().copied().unwrap_or(Value::NULL),
        )?;
        publish(heap, dialogue, DialogueField::Voices as u32, voices)
    }
    pub(super) fn dispatch_narrative(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        command: Command,
    ) -> Result<(), AdapterError> {
        let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
        let sync = !heap.reactive_evaluating();
        let (id, model, sync) = match command {
            Command::Dialogue
            | Command::Choice
            | Command::Reading
            | Command::History
            | Command::ClearReadProgress => {
                let sync = sync || self.narratives.current.is_none();
                let model = self
                    .narratives
                    .selected(heap, self.root_owner, session.reading_id)?;
                (session.reading_id, model, sync)
            }
            Command::ClearHistory
            | Command::SetAuto
            | Command::SetSkip
            | Command::Pause
            | Command::ClearDialogue
            | Command::SelectChoice => {
                heap.host_fields(args[0])?;
                let (id, model) = self.narratives.receiver(session.reading_id, args[0])?;
                (id, model, sync)
            }
        };
        let callback = match command {
            Command::SetSkip | Command::SelectChoice => self.scheduler.callback(ticket.task),
            _ => None,
        };
        let owner = callback.map_or(self.owner, |callback| callback.owner);
        let previous_delay = session.reading().delay();
        let value = session.with_reading(id, |session| -> Result<Value, AdapterError> {
            // Clearing preserves the current speech even if it has not been projected yet.
            if sync && matches!(command, Command::ClearDialogue) {
                model.sync(heap, session)?;
            }
            let value = model.apply(session, command, heap, args, owner)?;
            if sync {
                match command {
                    Command::SetAuto | Command::SetSkip | Command::Pause => {
                        model.sync_reading(heap, session)?
                    }
                    _ => model.sync(heap, session)?,
                }
            }
            Ok(value)
        })??;
        match command {
            Command::SetSkip if id == session.reading_id => {
                self.narratives.skip_input =
                    callback
                        .and_then(|callback| callback.node())
                        .filter(|node| {
                            session.reading().skipping()
                                && self.stage.scene.node(*node).is_some_and(|node| {
                                    matches!(node.kind, reel_ui::stage::NodeKind::Input { .. })
                                })
                        });
            }
            Command::ClearReadProgress if !session.reading().skipping() => {
                self.narratives.skip_input = None
            }
            _ => {}
        }
        self.respond_ready(ticket, value)?;
        // Auto delay is global. Clearing progress also resets read flags and skip
        // state on dialogue retained by parked contexts.
        match command {
            Command::SetAuto if session.reading().delay() != previous_delay => {
                self.narratives
                    .sync_delay(self.vm.heap_mut(), session.reading().delay())?;
            }
            Command::ClearReadProgress => self.sync_parked_narratives(session)?,
            _ => {}
        }
        Ok(())
    }
}

impl Narrative {
    fn apply(
        &mut self,
        session: &mut Session,
        command: Command,
        heap: &mut Heap,
        args: &[Value],
        owner: OwnerHandle,
    ) -> Result<Value, AdapterError> {
        Ok(match command {
            Command::Dialogue => self.dialogue,
            Command::Choice => self.choice,
            Command::Reading => self.reading,
            Command::ClearHistory => {
                let keep =
                    args[1]
                        .as_int()
                        .filter(|&value| value >= 0)
                        .ok_or(AdapterError::Input(
                            "history keep_last requires a nonnegative int",
                        ))?;
                session.clear_history(usize::try_from(keep).unwrap_or(usize::MAX));
                self.reading
            }
            Command::ClearReadProgress => {
                session.clear_read_progress()?;
                Value::NULL
            }
            Command::History => match &mut self.history {
                Some(history) => history.value,
                slot @ None => {
                    let history = history::History::new(heap)?;
                    heap.array_push(self.roots, history.value)?;
                    slot.insert(history).value
                }
            },
            Command::SetAuto => {
                let enabled = if args[1].tag() == ValueTag::Null {
                    session.reading().automatic()
                } else {
                    args[1]
                        .as_bool()
                        .ok_or(AdapterError::Input("auto requires bool or null"))?
                };
                let delay = if args[2].tag() == ValueTag::Null {
                    None
                } else {
                    let seconds = args[2]
                        .as_float()
                        .or_else(|| heap.as_int(args[2]).map(|n| n as f64))
                        .ok_or(AdapterError::Input("auto delay requires seconds"))?;
                    Some(
                        std::time::Duration::try_from_secs_f64(seconds).map_err(|_| {
                            AdapterError::Input(
                                "auto delay must be finite, nonnegative and representable",
                            )
                        })?,
                    )
                };
                let condition = args[3];
                if condition.tag() != ValueTag::Null {
                    let property = PropertyId {
                        host: self.auto_condition,
                        field: 0,
                    };
                    if heap.is_property_ref(condition) {
                        heap.write_host_property(property, condition, true)?;
                    } else {
                        auto_condition_validator(
                            &aside_vm::PropertyRead::current(heap),
                            self.auto_condition,
                            0,
                            condition,
                        )?;
                        let reference = heap.alloc_property_ref(property, true)?;
                        heap.unbind_property(reference)?;
                        heap.write_host_property(property, condition, true)?;
                    }
                }
                session.set_auto_reading(enabled, delay);
                session.set_auto_condition(self.condition(heap)?);
                self.reading
            }
            Command::SetSkip => {
                let enabled = args[1]
                    .as_bool()
                    .ok_or(AdapterError::Input("skip requires bool"))?;
                let unread = args[2]
                    .as_bool()
                    .ok_or(AdapterError::Input("skip unread requires bool"))?;
                let after_choices = args[3]
                    .as_bool()
                    .ok_or(AdapterError::Input("skip after_choices requires bool"))?;
                session.set_skip_reading(enabled, unread, after_choices);
                self.reading
            }
            Command::Pause => {
                let paused = args[1]
                    .as_bool()
                    .ok_or(AdapterError::Input("reading pause requires bool"))?;
                session.pause_reading(paused);
                self.reading
            }
            Command::ClearDialogue => {
                session.clear_dialogue_advance_request();
                self.clear_display(heap)?;
                Value::NULL
            }
            Command::SelectChoice => {
                Value::bool(self.select_choice(session, owner, heap, args[1])?)
            }
        })
    }
}
