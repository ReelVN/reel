//! Unique slot-0 discriminant tags for Aside-managed host objects.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub(in crate::aside) enum HostTag {
    Action = -1001,
    Activity = -1002,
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
    BoxShadow = -1120,
    Page = -1501,
    Tab = -1502,
}
