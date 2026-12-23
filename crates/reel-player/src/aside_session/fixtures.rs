//! Source-based unit fixtures use the same compiled admission as real hosts.
use super::*;

impl AsideSessionUi {
    pub(crate) fn from_source(
        session: Session,
        text: &str,
        module: &str,
        version: u64,
        entry_name: &str,
        locale: &str,
        limits: VmLimits,
    ) -> Result<Self, Error> {
        let story = source::compile_story(text, module, version, entry_name)?;
        Self::from_compiled(
            session,
            story,
            locale,
            limits,
            crate::assets::tests::cwd_assets(Default::default()),
            Default::default(),
        )
    }
}
