use crate::{
    aside::{AdapterError, HostTicket, NativeDispatch, SessionVm, media, scopes, text},
    audio::{AudioGroup, AudioRate, AudioRequest},
};
use arrayvec::ArrayVec;
use aside_vm::{
    Heap, ObjectKind, Value, ValueTag,
    executor::{HostResponse, TaskId},
};
use std::time::Duration;

const TRACK_LIMIT: usize = 8;
pub(in crate::aside) type VoiceRequests = ArrayVec<AudioRequest, TRACK_LIMIT>;

pub(in crate::aside) fn voice_input(
    heap: &Heap,
    voice: Value,
    gain: Value,
    chunk: usize,
) -> Result<VoiceRequests, AdapterError> {
    let mut requests = VoiceRequests::new();
    if voice.tag() == ValueTag::Null {
        return Ok(requests);
    }
    if heap.info(voice)?.kind == ObjectKind::Array {
        let len = heap.sequence_len(voice)?;
        if len as usize > TRACK_LIMIT {
            return Err(AdapterError::Input(
                "dialogue accepts at most eight voice tracks",
            ));
        }
        for index in 0..len {
            let track = heap.sequence_get(voice, index)?;
            requests.push(track_input(heap, track, gain, chunk)?);
        }
    } else {
        requests.push(track_input(heap, voice, gain, chunk)?);
    }
    Ok(requests)
}

fn track_input(
    heap: &Heap,
    track: Value,
    default_gain: Value,
    chunk: usize,
) -> Result<AudioRequest, AdapterError> {
    let mut path = track;
    let mut gain = default_gain;
    if heap.info(track)?.kind == ObjectKind::Table {
        path = Value::NULL;
        let count = heap.table_len(track)?;
        if count > 2 {
            return Err(AdapterError::Input(
                "voice track fields are source and volume",
            ));
        }
        for index in 0..count {
            let (key, value) = heap.table_entry(track, index)?;
            match text::read_string(heap, key, chunk)?.as_str() {
                "source" => path = value,
                "volume" => gain = value,
                _ => {
                    return Err(AdapterError::Input(
                        "voice track fields are source and volume",
                    ));
                }
            }
        }
    }
    let source = text::read_string(heap, path, chunk)?;
    if source.is_empty() {
        return Err(AdapterError::Input("voice source must not be empty"));
    }
    Ok(AudioRequest {
        source,
        loop_region: None,
        volume: media::volume(gain)?,
        rate: AudioRate::default(),
        group: AudioGroup::Voice,
        pan: 0.,
        fade_in: Duration::ZERO,
        start_position: Duration::ZERO,
        end_position: None,
    })
}

impl SessionVm {
    pub(in crate::aside) fn replay_dialogue_voice(
        &mut self,
        ticket: HostTicket,
    ) -> Result<NativeDispatch, AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let requests = voice_input(self.vm.heap(), args[0], Value::int(1), self.read_limit)?;
        let owner = if args[1].tag() == ValueTag::Null {
            self.default_activity_owner(ticket.task)?
        } else {
            args[1]
        };
        scopes::validate_owner(self.vm.heap(), &self.stage, owner)?;
        let work = 1 + requests.len() as u32;
        self.set_dialogue_voices(ticket.task, owner, requests)?;
        self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?;
        self.issued = None;
        Ok(NativeDispatch::Ready { work })
    }

    pub(in crate::aside) fn set_dialogue_voices(
        &mut self,
        task: TaskId,
        owner: Value,
        requests: VoiceRequests,
    ) -> Result<(), AdapterError> {
        let previous = self.dialogue_voices()?;
        let count = if previous.tag() == ValueTag::Null {
            0
        } else {
            self.vm.heap().sequence_len(previous)?
        };
        if requests.is_empty() && count == 0 {
            return Ok(());
        }
        for index in 0..count {
            self.stop_dialogue_voice(self.vm.heap().sequence_get(previous, index)?)?;
        }
        let mut handles = ArrayVec::<_, TRACK_LIMIT>::new();
        let result = (|| {
            for request in requests {
                handles.push(self.start_dialogue_voice(task, owner, request)?);
            }
            self.publish_dialogue_voices(&handles)
        })();
        if result.is_err() {
            for handle in handles {
                let _ = self.stop_dialogue_voice(handle);
            }
        }
        result
    }
}
