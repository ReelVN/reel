//! Retain accepted drawings and resolve transition masks for every story host.
use crate::{
    assets::Assets,
    player::{DRAWING_LIMITS, DRAWING_STEP},
};
use reel_engine::aside::{
    SessionVm,
    transitions::{TransitionAcceptance, TransitionId, TransitionMask, TransitionReceipt},
};
use reel_ui::{
    bridge::{PresentationBridge, RecordedSource},
    core::{PaintImageMask, WidgetId},
    frame::{FrameTransition, RenderFrame, RetainBuild, StepBudget},
    resources::ResourceLease,
    stage::MaskProgram,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};

type Error = Box<dyn std::error::Error>;

struct Retaining {
    id: TransitionId,
    build: RetainBuild,
    budget: StepBudget,
}
#[derive(Default, Debug)]
pub(crate) struct RecordedTransitions(Vec<(TransitionReceipt, WidgetId)>);

impl RecordedTransitions {
    pub fn needs_drawing(&self) -> bool {
        !self.0.is_empty()
    }
}

// Only programs that sample images need an image loader. A pending replacement
// has no publishable leases. Previously accepted frames retain their own snapshot.
struct MaskImages {
    // The transition and its drawings own the program. Demand only tracks identity.
    programs: Vec<Weak<MaskProgram>>,
    images: crate::images::Images,
    ready: Option<Vec<ResourceLease>>,
}

impl MaskImages {
    fn texture(&self, source: &str) -> Result<ResourceLease, Error> {
        self.images.loaded.get(source).cloned().ok_or_else(|| {
            format!("stage.transition: mask {source:?} requires a single image texture").into()
        })
    }

    fn sync(&mut self) -> Result<bool, Error> {
        if self.ready.is_some() {
            return Ok(true);
        }
        if !self.images.sync()? {
            return Ok(false);
        }
        let resources = self
            .images
            .requested_paths()
            .map(|source| self.texture(source))
            .collect::<Result<_, _>>()?;
        self.images.commit();
        self.ready = Some(resources);
        Ok(true)
    }
}

#[derive(Default)]
pub(crate) struct Transitions {
    retaining: Vec<Retaining>,
    masks: Option<MaskImages>,
    gate_stamp: Option<(u64, crate::session::ProjectionStamp, WidgetId)>,
    #[cfg(test)]
    mask_rebuilds: usize,
    #[cfg(test)]
    gate_refreshes: usize,
    gates: Vec<WidgetId>,
    revision: u64,
}
impl Transitions {
    pub fn pending(&self, vm: &SessionVm) -> bool {
        vm.transition_frame_pending() || !self.retaining.is_empty() || !self.ready()
    }
    pub fn ready(&self) -> bool {
        self.masks
            .as_ref()
            .is_none_or(|masks| masks.ready.is_some())
    }
    pub fn resources(&self) -> &[ResourceLease] {
        self.masks
            .as_ref()
            .and_then(|masks| masks.ready.as_deref())
            .unwrap_or_default()
    }
    #[cfg(feature = "window")]
    pub fn release_idle_images(&mut self) {
        if let Some(masks) = &mut self.masks {
            masks.images.release_idle();
        }
    }
    pub fn revision_changed(&mut self, vm: &SessionVm) -> bool {
        let revision = vm.transition_revision();
        let changed = self.revision != revision;
        self.revision = revision;
        changed
    }
    pub fn maintain(&mut self, vm: &mut SessionVm, assets: &Assets) -> Result<(), Error> {
        let mut index = 0;
        while index < self.retaining.len() {
            if !vm.transition_request_pending(self.retaining[index].id)? {
                self.retaining.remove(index);
                continue;
            }
            let work = &mut self.retaining[index];
            let step = work.build.step(work.budget);
            match step {
                Ok(progress) if !progress.complete => {
                    work.budget.max_units = work.budget.max_units.max(progress.minimum_units);
                    work.budget.max_bytes = work.budget.max_bytes.max(progress.minimum_bytes);
                    index += 1;
                }
                result => {
                    let work = self.retaining.remove(index);
                    let retained = result
                        .and_then(|_| work.build.finish())
                        .map(Arc::new)
                        .map_err(|error| format!("retaining transition drawing: {error:?}"));
                    vm.complete_transition_request(work.id, retained)?;
                }
            }
        }
        self.request_masks(
            vm.transition_views()
                .filter_map(|view| view.mask.map(|mask| &mask.program)),
            assets,
        );
        if let Some(masks) = &mut self.masks {
            masks.sync()?;
        }
        Ok(())
    }

    fn request_masks<'a>(
        &mut self,
        programs: impl Iterator<Item = &'a Arc<MaskProgram>> + Clone,
        assets: &Assets,
    ) -> bool {
        let mut programs = programs
            .filter(|program| !program.sources().is_empty())
            .peekable();
        if programs.peek().is_none() {
            let Some(mut masks) = self.masks.take() else {
                return false;
            };
            // Cancel pending reads and hand the last used textures to the recent cache.
            masks.images.request(BTreeMap::new());
            masks.images.commit();
            return true;
        }
        let masks = self.masks.get_or_insert_with(|| MaskImages {
            programs: Vec::new(),
            images: crate::images::Images::new(assets.clone()),
            ready: None,
        });
        if programs
            .clone()
            .map(Arc::as_ptr)
            .eq(masks.programs.iter().map(Weak::as_ptr))
        {
            return false;
        }
        #[cfg(test)]
        {
            self.mask_rebuilds += 1;
        }
        masks.programs.clear();
        let mut wanted = BTreeMap::new();
        for program in programs {
            masks.programs.push(Arc::downgrade(program));
            for source in program.sources() {
                wanted.insert(source.to_string(), Some("stage.transition".into()));
            }
        }
        let changed = masks.images.request(wanted);
        if changed {
            masks.ready = None;
        }
        changed
    }

    fn paint_mask(
        &self,
        mask: &TransitionMask,
        progress: f32,
        source: &RecordedSource,
        widget: WidgetId,
    ) -> Result<PaintImageMask, Error> {
        let images = mask
            .program
            .sources()
            .iter()
            .map(|source| {
                self.masks
                    .as_ref()
                    .ok_or("transition mask images are not ready")?
                    .texture(source)
            })
            .collect::<Result<_, _>>()?;
        let geometry = source
            .geometry()
            .get(widget)
            .ok_or("transition target has no recorded geometry")?;
        Ok(PaintImageMask {
            program: mask.program.clone(),
            images,
            bounds: geometry.size.to_rect(),
            parameters: [
                progress,
                mask.softness,
                mask.offset[0],
                mask.offset[1],
                f32::from(mask.invert),
            ],
        })
    }

    pub fn gate(
        &mut self,
        vm: &SessionVm,
        bridge: &mut PresentationBridge,
        root: WidgetId,
        projection: crate::session::ProjectionStamp,
    ) -> Result<(), Error> {
        let stamp = (vm.transition_revision(), projection, root);
        if self.gate_stamp == Some(stamp) {
            return Ok(());
        }
        #[cfg(test)]
        {
            self.gate_refreshes += 1;
        }
        for view in vm.transition_views() {
            if let Some(widget) =
                crate::session::SessionUi::transition_target(bridge, root, view.target)
                && !self.gates.contains(&widget)
            {
                self.gates.push(widget);
            }
        }
        bridge.set_input_gates(&self.gates)?;
        self.gate_stamp = Some(stamp);
        Ok(())
    }
    pub fn record(
        &self,
        vm: &SessionVm,
        bridge: &PresentationBridge,
        root: WidgetId,
        source: &RecordedSource,
        presentation_request: u64,
    ) -> Result<(RecordedTransitions, Vec<FrameTransition>), Error> {
        let mut receipt = RecordedTransitions::default();
        let mut frames = Vec::new();
        for view in vm.transition_views() {
            let Some(widget) =
                crate::session::SessionUi::transition_target(bridge, root, view.target)
            else {
                continue;
            };
            receipt.0.push((view.receipt(presentation_request), widget));
            let Some(previous) = view.previous else {
                continue;
            };
            let progress = view.progress() as f32;
            let mask = view
                .mask
                .map(|mask| self.paint_mask(mask, progress, source, widget))
                .transpose()?;
            frames.push(FrameTransition {
                root: Some(widget),
                previous: previous.clone(),
                progress,
                mask,
            });
        }
        Ok((receipt, frames))
    }
    pub fn clear_gates(&mut self) {
        self.gates.clear();
        self.gate_stamp = None;
    }

    pub fn accepted(
        &mut self,
        vm: &mut SessionVm,
        receipt: &RecordedTransitions,
        frame: &RenderFrame,
        assets: &Assets,
        accepted_time: f64,
    ) -> Result<(), Error> {
        let mut gates = Vec::with_capacity(receipt.0.len());
        for &(recorded, widget) in &receipt.0 {
            let accepted = vm.accept_transition(recorded, accepted_time)?;
            if accepted == TransitionAcceptance::Finished {
                continue;
            }
            // Even a stale transition receipt describes the picture now on screen.
            gates.push(widget);
            let TransitionAcceptance::Retain(id) = accepted else {
                continue;
            };
            match RetainBuild::new(frame, Some(widget), DRAWING_LIMITS, &assets.output_pool()) {
                Ok(build) => self.retaining.push(Retaining {
                    id,
                    build,
                    budget: DRAWING_STEP,
                }),
                Err(error) => {
                    vm.complete_transition_request(
                        id,
                        Err(format!("retaining transition drawing: {error:?}")),
                    )?;
                }
            }
        }
        self.gates = gates;
        self.gate_stamp = None;
        Ok(())
    }
    pub fn close(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_engine::aside::transitions::TransitionPhase;

    #[test]
    fn unchanged_transition_masks_reuse_resource_demand() {
        let assets = crate::assets::tests::cwd_assets(Default::default());
        let mut transitions = Transitions::default();
        let first = reel_ui::stage::MaskProgram::image("first.png".into());
        assert!(transitions.request_masks([&first].into_iter(), &assets));
        for _ in 0..4096 {
            assert!(!transitions.request_masks([&first].into_iter(), &assets));
        }
        assert_eq!(transitions.mask_rebuilds, 1);
        println!(
            "transition_masks refreshes=4097 demand_rebuilds={}",
            transitions.mask_rebuilds
        );
        assert!(
            transitions
                .masks
                .as_ref()
                .unwrap()
                .images
                .is_required("first.png")
        );
        let second = reel_ui::stage::MaskProgram::image("second.png".into());
        assert!(transitions.request_masks([&second].into_iter(), &assets));
        let images = &transitions.masks.as_ref().unwrap().images;
        assert!(images.requested_paths().eq(["second.png"]));
        assert!(transitions.request_masks(std::iter::empty(), &assets));
        assert!(transitions.masks.is_none());
    }

    #[test]
    fn cancelled_transition_does_not_read_a_mask_before_retaining_the_old_drawing() {
        use crate::images::tests::ControlledIo;
        use reel_core::{budget::QueueLimits, identity::FrameId, test_support::MemoryAssetIo};
        use std::{cell::RefCell, rc::Rc};

        let mut controlled_io = None;
        let assets = crate::assets::tests::with_reader(Default::default(), |wake| {
            let limits = QueueLimits {
                max_requests: 8,
                max_bytes: 1 << 20,
            };
            let io = Rc::new(RefCell::new(MemoryAssetIo::new(
                limits,
                limits,
                wake.clone(),
            )));
            controlled_io = Some(io.clone());
            Box::new(ControlledIo(io))
        });
        let io = controlled_io.unwrap();
        let mut driver = crate::aside_session::AsideSessionUi::from_compiled(
            crate::session::tests::session(),
            reel_engine::aside::source::compile_story(
                r##"fn main() {
                let view = stack(width: 64, height: 64, background: "#ff0000");
                stage.replace(view);
                stage.transition(target: view, duration: 1, mask: "held.png", change: || {
                    view.background = "#0000ff";
                });
            }"##,
                "mask_preparation",
                1,
                "main",
            )
            .unwrap(),
            "en",
            Default::default(),
            assets.clone(),
            Default::default(),
        )
        .unwrap();
        for _ in 0..1000 {
            driver.tick(Default::default(), 256, || 0).unwrap();
            if driver.adapter().stage_ready() && !driver.has_runnable_tasks() {
                break;
            }
        }
        let view = driver.adapter().transition_views().next().unwrap();
        assert_eq!(view.phase(), TransitionPhase::OldPending);
        assert!(view.previous.is_none());
        let (mut bridge, root) = crate::session::tests::mount(driver.ui());
        driver.sync(&mut bridge, root).unwrap();
        assert_eq!(io.borrow().read_usage().requests, 0);
        assert!(driver.transition_resources().is_empty());
        let (_, receipt) = driver
            .record(&mut bridge, root, FrameId(1))
            .unwrap()
            .expect("recording the old drawing requires no mask");
        assert!(receipt.needs_transition_drawing());

        driver.cancel().unwrap();
        assets.maintain();
        assert_eq!(io.borrow().read_usage().requests, 0);
        assert!(!io.borrow_mut().complete_next_read());
    }

    #[test]
    fn active_transitions_share_a_mask_and_release_it_after_the_last_use() {
        use std::{sync::mpsc, time::Duration};

        let assets = crate::assets::tests::memory_assets();
        let (send, receive) = mpsc::channel();
        assets.set_waker(Arc::new(move || {
            let _ = send.send(());
        }));
        let mut transitions = Transitions::default();
        let mask = reel_ui::stage::MaskProgram::image("assets/panels.png".into());
        assert!(transitions.request_masks([&mask, &mask].into_iter(), &assets));
        assert!(!transitions.ready());
        while !assets
            .run_turn(|| transitions.masks.as_mut().unwrap().sync())
            .unwrap()
        {
            receive.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert!(transitions.ready());
        assert_eq!(transitions.resources().len(), 1);
        let drawn = transitions.resources()[0].clone();
        assert!(!transitions.request_masks([&mask].into_iter(), &assets));
        assert_eq!(transitions.masks.as_ref().unwrap().images.loads, 1);
        assert!(transitions.request_masks(std::iter::empty(), &assets));
        assert!(transitions.ready() && transitions.resources().is_empty());
        assert!(!drawn.is_retired());
    }

    #[test]
    fn transition_gates_reuse_stable_projections_and_apply_accepted_releases() {
        let mut driver = crate::aside_session::AsideSessionUi::from_source(
            reel_engine::Session::new(reel_engine::SessionId(881), reel_engine::Epoch(1)).unwrap(),
            "fn main(){stage.replace(stack()); await completion();}",
            "gate",
            1,
            "main",
            "en",
            reel_engine::aside::VmLimits::default(),
        )
        .unwrap();
        for _ in 0..1000 {
            driver
                .tick(reel_engine::aside::SliceBudget::default(), 256, || 0)
                .unwrap();
            if driver.adapter().stage_ready() && !driver.has_runnable_tasks() {
                break;
            }
        }
        let (mut bridge, root) = crate::session::tests::mount(driver.ui());
        driver.sync(&mut bridge, root).unwrap();
        let mut transitions = Transitions::default();
        let stamp = driver.ui().projection_stamp();
        for _ in 0..4096 {
            transitions
                .gate(driver.adapter(), &mut bridge, root, stamp)
                .unwrap();
        }
        assert_eq!(transitions.gate_refreshes, 1);
        println!(
            "transition_gates refreshes=4096 widget_search_rounds={}",
            transitions.gate_refreshes
        );
        transitions.clear_gates();
        transitions
            .gate(driver.adapter(), &mut bridge, root, stamp)
            .unwrap();
        assert_eq!(transitions.gate_refreshes, 2);
        transitions
            .gate(driver.adapter(), &mut bridge, root, stamp)
            .unwrap();
        assert_eq!(transitions.gate_refreshes, 2);
    }
}
