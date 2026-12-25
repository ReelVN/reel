//! Source-based unit fixtures use the same compiled admission as real hosts.
use super::*;

impl Game {
    /// Tests with a manually supplied Stage still use the asset service turn.
    pub(crate) fn sync_view(
        &mut self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<(), Error> {
        self.assets().run_turn(|| self.project(bridge, root))
    }

    pub(crate) fn empty(reading: Reading, assets: crate::assets::Assets) -> Result<Self, Error> {
        let story = source::compile_story("fn main() {}", "scene", 1, "main")?;
        Self::from_compiled(
            reading,
            story,
            "en",
            VmLimits::default(),
            assets,
            Default::default(),
        )
    }
    pub(crate) fn from_source(
        session: Reading,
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
