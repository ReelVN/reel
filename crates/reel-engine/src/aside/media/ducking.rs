use super::{
    AdapterError, HostTicket, Media, MediaId, Session, Slot, Transport, active_audio, duration,
    volume,
};
use crate::media::MediaOutput;
use aside_vm::{Heap, ValueTag};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Duck {
    voice: MediaId,
    target: MediaId,
    gain: f64,
    release: Duration,
}

impl Duck {
    pub(super) fn target(&self) -> MediaId {
        self.target
    }
    pub(super) fn transfer(&mut self, held: MediaId, continuing: MediaId) {
        if self.target == held {
            self.target = continuing;
        }
        if self.voice == held {
            self.voice = continuing;
        }
    }
}

impl Session {
    pub(in crate::aside) fn duck_audio(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let heap = self.vm.heap();
        let gain = volume(heap, args[2])?;
        let attack = duration(heap, args[3])?;
        let release = duration(heap, args[4])?;
        if args[0].same_bits(args[1]) || gain > 1. {
            return Err(AdapterError::Input(
                "audio duck requires distinct playbacks and gain in 0..1",
            ));
        }
        let target = active_audio(&self.fg.media.live, &self.fg.media.virtual_live, heap, args[0])?;
        let voice = active_audio(&self.fg.media.live, &self.fg.media.virtual_live, heap, args[1])?;
        if heap.host_payload(args[0], Slot::Started as u32)?.tag() == ValueTag::Null
            || heap.host_payload(args[1], Slot::Started as u32)?.tag() == ValueTag::Null
        {
            return self.media_error(ticket, "audio duck requires two audio playbacks");
        }
        // A skipped voice or a just-ended effect has no remaining gain to change.
        if let (Some(voice), Some(target)) = (voice, target) {
            let layer = Duck {
                voice,
                target,
                gain,
                release,
            };
            self.fg.media.apply_duck(devices, heap, layer, attack)?;
        }
        self.respond_ready(ticket, args[0])
    }
}

impl Media {
    fn apply_duck(
        &mut self,
        devices: &mut MediaOutput,
        heap: &Heap,
        next: Duck,
        attack: Duration,
    ) -> Result<(), AdapterError> {
        let current = self
            .ducks
            .iter()
            .position(|d| d.voice == next.voice && d.target == next.target);
        if current.is_none() {
            self.ducks.reserve_one(heap)?;
        }
        self.target_duck(devices, next.target, Some(next.voice), next.gain, attack)?;
        if let Some(index) = current {
            self.ducks[index] = next;
        } else {
            self.ducks.push_reserved(next);
        }
        Ok(())
    }

    pub(super) fn retire_ducks(&mut self, devices: &mut MediaOutput) -> Result<(), AdapterError> {
        let mut index = 0;
        while let Some(layer) = self.ducks.items().get(index).copied() {
            let target_live = self.duck_target_live(layer.target);
            if target_live && self.duck_target_live(layer.voice) {
                index += 1;
                continue;
            }
            self.ducks.remove(index);
            if target_live {
                self.target_duck(devices, layer.target, None, 1., layer.release)?;
            }
        }
        Ok(())
    }

    pub(super) fn duck_target_live(&self, id: MediaId) -> bool {
        if super::virtualize::is_virtual(id) {
            self.virtual_live.has_live_audio(id)
        } else {
            self.live
                .iter()
                .any(|live| live.id == id && matches!(live.transport, Transport::Audio { .. }))
        }
    }

    pub(super) fn reapply_duck_target(
        &mut self,
        devices: &mut MediaOutput,
        target: MediaId,
    ) -> Result<(), AdapterError> {
        self.target_duck(devices, target, None, 1., Duration::ZERO)
    }

    fn target_duck(
        &mut self,
        devices: &mut MediaOutput,
        target: MediaId,
        except: Option<MediaId>,
        gain: f64,
        duration: Duration,
    ) -> Result<(), AdapterError> {
        if super::virtualize::is_virtual(target) {
            return Ok(());
        }
        let volume = self
            .ducks
            .iter()
            .filter(|layer| layer.target == target && Some(layer.voice) != except)
            .fold(gain, |gain, layer| gain * layer.gain);
        devices
            .as_deref_mut()
            .expect("live duck target has a media backend")
            .duck_audio(target, volume, duration)
            .map_err(AdapterError::Asset)
    }
}
