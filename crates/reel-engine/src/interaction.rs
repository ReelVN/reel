//! Owned dialogue, choice, and history records published by a session.
use super::{ChoiceId, DialogueLineId, HistoryGroupId, InteractionId, reading, reveal};
use std::ops::Range;

/// Borrowed text; submission retains an immutable snapshot before committing.
#[derive(Clone, Copy, Debug)]
pub struct DialogueLineInput<'a> {
    pub speaker_id: Option<&'a str>,
    pub speaker_name: &'a str,
    pub content_id: &'a str,
    pub text: TextInput<'a>,
    pub history: HistoryInput<'a>,
}

/// History content is chosen at submission; display and read identity stay unchanged.
#[derive(Clone, Copy, Debug, Default)]
pub enum HistoryInput<'a> {
    #[default]
    Display,
    Omit,
    Text(TextInput<'a>),
}

#[derive(Clone, Copy, Debug)]
pub enum TextInput<'a> {
    Plain(&'a str),
    Styled(&'a reel_core::text::Text),
}
impl<'a> From<&'a str> for TextInput<'a> {
    fn from(text: &'a str) -> Self {
        Self::Plain(text)
    }
}
impl<'a> From<&'a String> for TextInput<'a> {
    fn from(text: &'a String) -> Self {
        Self::Plain(text)
    }
}
impl<'a> From<&'a reel_core::text::Text> for TextInput<'a> {
    fn from(text: &'a reel_core::text::Text) -> Self {
        Self::Styled(text)
    }
}
impl std::ops::Deref for TextInput<'_> {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            Self::Plain(text) => text,
            Self::Styled(text) => text,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ChoiceInput<'a> {
    pub key: &'a str,
    pub label: &'a str,
}

/// Submitted text preserves its content identity, styles and resolved locale snapshot.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TextContent {
    pub(super) id: String,
    pub(super) fallback: reel_core::text::Text,
}

impl TextContent {
    pub fn styled(&self) -> &reel_core::text::Text {
        &self.fallback
    }
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn fallback(&self) -> &str {
        &self.fallback
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reveal {
    pub revealed_count: usize,
    pub total_count: usize,
    /// UTF-8 range of the visible prefix in the fixed full text.
    pub visible_bytes: Range<usize>,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize, Clone)]
pub struct DialogueLine {
    pub(super) id: DialogueLineId,
    pub(super) previously_read: bool,
    pub(super) speaker_id: Option<String>,
    pub(super) speaker_name: String,
    pub(super) content: TextContent,
    /// Every grapheme endpoint, including the initial zero boundary.
    pub(super) grapheme_boundaries: std::sync::Arc<[usize]>,
    pub(super) revealed_count: usize,
    pub(super) advance_requested: bool,
    pub(super) timing: reveal::RevealTiming,
}

impl DialogueLine {
    /// Whether an accepted manual Advance requested completion of this segment.
    pub fn advance_requested(&self) -> bool {
        self.advance_requested
    }

    /// Whether this content was completed before this group was submitted.
    pub fn previously_read(&self) -> bool {
        self.previously_read
    }

    pub fn id(&self) -> DialogueLineId {
        self.id
    }

    pub fn speaker_id(&self) -> Option<&str> {
        self.speaker_id.as_deref()
    }

    pub fn speaker_name(&self) -> &str {
        &self.speaker_name
    }

    pub fn content(&self) -> &TextContent {
        &self.content
    }

    pub fn content_id(&self) -> &str {
        self.content.id()
    }

    pub fn fallback_text(&self) -> &str {
        self.content.fallback()
    }

    pub fn resolved_text(&self) -> &str {
        // Styling and timing retain the same immutable, already resolved body.
        self.content.fallback()
    }

    pub fn reveal(&self) -> Reveal {
        Reveal {
            revealed_count: self.revealed_count,
            total_count: self.grapheme_boundaries.len() - 1,
            visible_bytes: 0..self.grapheme_boundaries[self.revealed_count],
        }
    }

    pub fn grapheme_boundaries(&self) -> &[usize] {
        &self.grapheme_boundaries
    }

    pub fn visible_text(&self) -> &str {
        &self.resolved_text()[self.reveal().visible_bytes]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DialogueMode {
    Adv,
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize, Clone)]
pub struct DialogueInteraction {
    pub(super) previously_read: bool,
    pub(super) reveal_skippable: bool,
    pub(super) id: InteractionId,
    pub(super) mode: DialogueMode,
    pub(super) current_line_ids: Vec<DialogueLineId>,
    pub(super) lines: Vec<DialogueLine>,
    pub(super) page_locale: String,
    pub(super) open: bool,
    pub(super) awaiting_advance: bool,
    pub(super) revision: u64,
    pub(super) text_revision: u64,
    pub(super) pending_read_ids: Vec<String>,
}

impl DialogueInteraction {
    pub fn advance_requested(&self) -> bool {
        self.lines.iter().any(DialogueLine::advance_requested)
    }

    pub fn awaiting_advance(&self) -> bool {
        self.awaiting_advance
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    /// Whether advance may complete the group's text and timing immediately.
    pub fn reveal_skippable(&self) -> bool {
        self.reveal_skippable
    }

    /// All content IDs were completed before this group was submitted.
    pub fn previously_read(&self) -> bool {
        self.previously_read
    }

    pub fn id(&self) -> InteractionId {
        self.id
    }

    pub fn mode(&self) -> DialogueMode {
        self.mode
    }

    pub fn current_line_ids(&self) -> &[DialogueLineId] {
        &self.current_line_ids
    }

    pub fn lines(&self) -> &[DialogueLine] {
        &self.lines
    }

    pub fn page_locale(&self) -> &str {
        &self.page_locale
    }

    pub fn speaker_name(&self) -> &str {
        self.lines.first().map_or("", DialogueLine::speaker_name)
    }

    pub fn text(&self) -> &str {
        self.lines.first().map_or("", DialogueLine::resolved_text)
    }

    pub fn reveal(&self) -> Reveal {
        self.lines.first().map_or(
            Reveal {
                revealed_count: 0,
                total_count: 0,
                visible_bytes: 0..0,
            },
            DialogueLine::reveal,
        )
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, Clone)]
pub struct ChoiceOption {
    pub(super) id: ChoiceId,
    pub(super) label: String,
}

impl ChoiceOption {
    pub fn id(&self) -> &ChoiceId {
        &self.id
    }

    pub fn key(&self) -> &str {
        self.id.key()
    }

    pub fn label(&self) -> &str {
        &self.label
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, Clone)]
pub struct ChoiceInteraction {
    pub(super) id: InteractionId,
    pub(super) options: Vec<ChoiceOption>,
}

impl ChoiceInteraction {
    pub fn id(&self) -> InteractionId {
        self.id
    }

    pub fn options(&self) -> &[ChoiceOption] {
        &self.options
    }
}

/// History owns its submitted content independently of reveal and view lifetime.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize, Clone)]
pub struct HistoryLine {
    pub(super) id: DialogueLineId,
    pub(super) speaker_id: Option<String>,
    pub(super) speaker_name: String,
    pub(super) content: TextContent,
    #[serde(skip)]
    pub(super) media: Option<std::sync::Arc<reading::HistoryMedia>>,
}

impl HistoryLine {
    /// Original voice asset, even when fast-forward omitted its playback.
    pub fn voice(&self) -> Option<&str> {
        self.voices().first().map(String::as_str)
    }

    /// Voice assets in playback order, including tracks omitted by fast-forward.
    pub fn voices(&self) -> &[String] {
        self.media.as_ref().map_or(&[], |media| &media.voices)
    }

    pub fn id(&self) -> DialogueLineId {
        self.id
    }

    pub fn speaker_id(&self) -> Option<&str> {
        self.speaker_id.as_deref()
    }

    pub fn speaker_name(&self) -> &str {
        &self.speaker_name
    }

    pub fn content(&self) -> &TextContent {
        &self.content
    }

    pub fn resolved_text(&self) -> &str {
        self.content.fallback()
    }
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize, Clone)]
pub struct HistoryGroup {
    pub(super) group_id: HistoryGroupId,
    pub(super) interaction_id: InteractionId,
    pub(super) lines: Vec<HistoryLine>,
    pub(super) page_locale: String,
}

impl HistoryGroup {
    pub fn group_id(&self) -> HistoryGroupId {
        self.group_id
    }

    pub fn interaction_id(&self) -> InteractionId {
        self.interaction_id
    }

    pub fn lines(&self) -> &[HistoryLine] {
        &self.lines
    }

    pub fn page_locale(&self) -> &str {
        &self.page_locale
    }

    pub fn speaker_name(&self) -> &str {
        self.lines.first().map_or("", HistoryLine::speaker_name)
    }

    pub fn text(&self) -> &str {
        self.lines.first().map_or("", HistoryLine::resolved_text)
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize, Clone)]
pub(super) enum Interaction {
    Dialogue(DialogueInteraction),
    Choice(ChoiceInteraction),
}

impl Interaction {
    pub(super) fn id(&self) -> InteractionId {
        match self {
            Self::Dialogue(dialogue) => dialogue.id,
            Self::Choice(choice) => choice.id,
        }
    }
}

/// Prepared synchronously for the next session generation. Dropping a rejected
/// submission leaves the current interaction, history and reading mode intact.
pub(super) struct PreparedInteraction {
    pub(super) interaction: Interaction,
    pub(super) history: Option<HistoryGroup>,
}

impl PreparedInteraction {
    pub(super) fn id(&self) -> InteractionId {
        self.interaction.id()
    }

    pub(super) fn commit(self, session: &mut super::Session) -> InteractionId {
        let id = self.id();
        session.reading_data.active = Some(self.interaction);
        session.next_interaction = id.generation.checked_add(1);
        session.check_skip_boundary();
        if let Some(history) = self.history {
            session.reading_data.history.push(history);
            session
                .reading_data
                .history
                .enforce_limits(session.history_limits);
        }
        id
    }
}
