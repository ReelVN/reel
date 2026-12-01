//! Unique slot-0 discriminant tags for Aside-managed host objects.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub(in crate::aside) enum HostTag {
    Action = -1001,
    Activity = -1002,
    Progress = -1003,
    Media = -1004,
    MediaCue = -1005,
    MediaStartCue = -1006,
    RichText = -1100,
    ResultCompletion = -1101,
    ResultTask = -1102,
    ResultPresentation = -1103,
    ResultParticle = -1104,
    ResultOperation = -1105,
    ResultCapture = -1106,
    ResultWindow = -1107,
    ResultCondition = -1108,
    ResultAssetRead = -1109,
    Gradient = -1110,
    Effect = -1111,
    EffectTexture = -1112,
    ImageSkin = -1113,
    InteractionAppearance = -1114,
    Mask = -1115,
    Override = -1116,
    Scope = -1117,
    Speech = -1118,
    Character = -1119,
    Page = -1501,
    Tab = -1502,
}

#[cfg(test)]
mod tests {
    use super::HostTag;
    use crate::aside::{SessionVm, VmLimits, masks, media, results, scopes, source, stage};
    use crate::{Epoch, Session, SessionId};
    use aside_vm::Value;

    fn dummy_host(vm: &mut SessionVm, tag: HostTag) -> Value {
        let heap = vm.vm.heap_mut();
        let fields = heap.alloc_table().unwrap();
        heap.alloc_host(fields, &[Value::int(tag as i64)], None)
            .unwrap()
    }

    #[test]
    fn previously_colliding_host_tags_reject_cross_module_validators() {
        let session = Session::new(SessionId(1), Epoch(1)).unwrap();
        let story = source::compile_story("pub fn opening() {}", "tag", 1, "opening").unwrap();
        let mut vm = SessionVm::load(&session, story.program, VmLimits::default()).unwrap();

        let character = dummy_host(&mut vm, HostTag::Character);
        let speech = dummy_host(&mut vm, HostTag::Speech);
        let condition = dummy_host(&mut vm, HostTag::ResultCondition);
        let mask = dummy_host(&mut vm, HostTag::Mask);
        let override_token = dummy_host(&mut vm, HostTag::Override);
        let texture = dummy_host(&mut vm, HostTag::EffectTexture);
        let progress = dummy_host(&mut vm, HostTag::Progress);

        let heap = vm.vm.heap();
        assert!(results::kind(heap, character).is_err());
        assert!(results::kind(heap, speech).is_err());
        assert!(!scopes::is_scope(heap, condition));
        assert!(!stage::overrides::is_token(heap, mask));
        assert!(results::kind(heap, mask).is_err());
        assert!(masks::validate(heap, override_token).is_err());
        assert!(results::kind(heap, override_token).is_err());
        assert!(stage::interaction_appearance::validate(heap, texture).is_err());
        assert!(!media::is_media(heap, progress));
    }
}
