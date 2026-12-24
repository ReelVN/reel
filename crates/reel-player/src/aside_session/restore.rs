//! Rebuild a checkpoint and prepare its first stage before it becomes interactive.
use super::{AsideSessionUi, Error};
use reel_engine::{
    SessionIdentity,
    aside::{
        CollectionRetry, NativeBudget, RunOutcome, SessionBudget, SessionStep, SessionVm,
        SliceBudget,
        checkpoint::{CheckpointError, CheckpointLoad, CheckpointRecord},
    },
};
use reel_ui::{bridge::PresentationBridge, core::WidgetId};

impl AsideSessionUi {
    // These services can make progress without input, an accepted frame or
    // advancing the story clock. Storage reads are driven during Root setup.
    fn maintain_restore_services(&mut self) -> Result<(), Error> {
        self.vm.maintain_media()?;
        self.vm.maintain_localization()?;
        self.vm.maintain_asset_reads(64)?;
        Ok(())
    }

    fn load_checkpoint_step(
        &mut self,
        load: &mut CheckpointLoad,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool, Error> {
        self.maintain_restore_services()?;
        self.vm.maintain_save_results(256)?;
        let complete = loop {
            let complete = load.step(
                &mut self.vm,
                self.ui.session_mut(),
                &self.locale,
                NativeBudget::RetryMinimum(256),
                2048,
                budget,
                &mut *now,
            )?;
            if complete
                || budget.deadline_ns.is_none_or(|deadline| now() >= deadline)
                || !load.ready(&self.vm)
            {
                break complete;
            }
        };
        if let Some(request) = self.vm.take_window_request(false)? {
            self.vm.complete_window_request(
                request.id,
                Err("window commands require an active session".into()),
            )?;
        }
        if complete {
            self.entry = None;
        }
        Ok(complete)
    }

    /// Prepare layout without attaching a native window or publishing a frame.
    pub(crate) fn detached_presentation(&self) -> Result<(PresentationBridge, WidgetId), Error> {
        use reel_ui::{
            app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
            core::Widget,
            dpi::PhysicalSize,
        };
        let widget = self.widget().prepare();
        let root = widget.id();
        let [width, height] = self
            .adapter()
            .game_settings()
            .canvas_size
            .unwrap_or([1280, 720]);
        let tree = RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: std::sync::Arc::new(Default::default()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(width, height),
                scale_factor: 1.,
                default_font: None,
            },
        );
        let bridge = PresentationBridge::new(
            tree,
            reel_core::identity::SurfaceEpoch(1),
            reel_ui::bridge::BridgeLimits {
                geometry: reel_ui::app::GeometryLimits { max_bytes: 8 << 20 },
                max_candidates: 1,
                max_bridge_bytes: 1 << 20,
                max_snapshot_bytes: 8 << 20,
            },
        )
        .map_err(|error| format!("restored stage layout: {error:?}"))?;
        Ok((bridge, root))
    }
}

/// A candidate and its temporary layout stay isolated until the saved point
/// has been reconnected and the first stage is ready to present.
pub(crate) struct Restore {
    checkpoint: Option<CheckpointLoad>,
    driver: Box<AsideSessionUi>,
    bridge: PresentationBridge,
    root: WidgetId,
}

impl Restore {
    /// A rejected candidate still owns services that must be retired by the host.
    pub(crate) fn new(
        mut driver: Box<AsideSessionUi>,
        record: CheckpointRecord,
    ) -> Result<Self, (Box<AsideSessionUi>, Error)> {
        driver.suspend_media();
        let checkpoint = match CheckpointLoad::new(record, &driver.vm) {
            Ok(checkpoint) => checkpoint,
            Err(error) => return Err((driver, error.into())),
        };
        let (bridge, root) = match driver.detached_presentation() {
            Ok(view) => view,
            Err(error) => return Err((driver, error)),
        };
        Ok(Self {
            checkpoint: Some(checkpoint),
            driver,
            bridge,
            root,
        })
    }

    pub(crate) fn ready(&self) -> bool {
        self.checkpoint
            .as_ref()
            .is_some_and(|load| load.ready(&self.driver.vm))
    }

    /// Route host completions only to the session that requested them.
    pub(crate) fn adapter_for(&mut self, session: SessionIdentity) -> Option<&mut SessionVm> {
        (self.driver.ui.session().identity() == session).then_some(&mut self.driver.vm)
    }

    pub(crate) fn advance(
        &mut self,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
        service_requests: impl FnOnce(&mut SessionVm) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        if let Some(load) = &mut self.checkpoint {
            let complete = self.driver.load_checkpoint_step(load, budget, now)?;
            // The last script turn can still have submitted requests.
            service_requests(&mut self.driver.vm)?;
            if !complete {
                return Ok(false);
            }
            self.checkpoint = None;
        }
        self.advance_stage(budget, now)
    }

    /// Drop the detached layout before the live host takes over.
    pub(crate) fn into_driver(self) -> Box<AsideSessionUi> {
        self.driver
    }

    fn advance_stage(
        &mut self,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool, Error> {
        let driver = &mut self.driver;
        if driver.vm.vm().heap().phase() != aside_vm::GcPhase::Idle {
            driver.vm.gc_step(driver.vm.vm().heap().gc_budget())?;
            return Ok(false);
        }
        driver
            .transitions
            .maintain(&mut driver.vm, &driver.ui.assets())?;
        if !driver.transitions.ready() {
            return Ok(false);
        }
        driver.maintain_restore_services()?;
        if driver.vm.localization_pending() {
            return Ok(false);
        }
        if driver.vm.activities_pending()
            && driver
                .vm
                .advance_time(driver.ui.session(), driver.vm.logical_time(), 64)?
                .pending
        {
            return Ok(false);
        }
        loop {
            match driver.vm.step_reactive(
                driver.ui.session(),
                SessionBudget::RetryMinimum(budget),
                &mut *now,
            )? {
                Some(SessionStep::Vm(RunOutcome::HostCall(ticket))) => {
                    driver.vm.dispatch(
                        driver.ui.session_mut(),
                        ticket,
                        &driver.locale,
                        NativeBudget::RetryMinimum(64),
                    )?;
                }
                Some(SessionStep::Vm(RunOutcome::Fault(_))) => {
                    return Err("restored derived expression failed".into());
                }
                Some(SessionStep::Vm(RunOutcome::ResourceBlocked(blocked))) => {
                    return match driver.vm.begin_collection_for_block(blocked)? {
                        CollectionRetry::Collecting => Ok(false),
                        CollectionRetry::Exhausted => {
                            Err(CheckpointError::ResourceBlocked(blocked).into())
                        }
                    };
                }
                Some(SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))) => {
                    return Ok(false);
                }
                Some(_) => {}
                None => {
                    driver.vm.sync_stage(driver.ui.session())?;
                    driver.ui.set_stage(driver.vm.stage());
                    driver.sync_for_frame(&mut self.bridge, self.root)?;
                    return Ok(driver.vm.stage_ready() && !driver.ui.images_pending());
                }
            }
            if budget.deadline_ns.is_none_or(|deadline| now() >= deadline) {
                return Ok(false);
            }
        }
    }
}
