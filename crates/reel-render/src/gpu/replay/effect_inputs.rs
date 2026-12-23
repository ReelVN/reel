//! Resolve one frozen effect-input plan, then adopt only the selected owners.
use super::*;
use crate::common::{effect_inputs, target_plan};

#[derive(Default)]
pub(in crate::gpu) struct Inputs {
    plan: effect_inputs::Plan,
    views: Vec<(crate::common::effect_result::Token, Target)>,
    tickets: Vec<Reservation>,
}

impl Context<'_> {
    #[expect(
        clippy::too_many_arguments,
        reason = "one frozen schedule and its backend cache/metadata owners"
    )]
    pub(in crate::gpu) fn collect_effect_inputs(
        input: &target_plan::Input<'_>,
        ordinary_bytes: u64,
        scratch_capacity: u64,
        cache: Option<&crate::common::effect_result::Cache<Target>>,
        quality: Quality,
        budgets: &Budgets,
        local: &Budgets,
        transient_limit: u64,
    ) -> Result<(u64, Inputs), GpuError> {
        let Some(cache) = cache.filter(|cache| !input.capture && cache.has_outputs()) else {
            return Ok((ordinary_bytes, Inputs::default()));
        };
        let Some(key) = quality.raster_key() else {
            return Ok((ordinary_bytes, Inputs::default()));
        };
        let mut views: Vec<(crate::common::effect_result::Token, Target)> = Vec::new();
        let mut view_tickets = Vec::new();
        let mut plan_tickets = Vec::new();
        let mut metadata_failed = false;
        let mut lookup = |proof: crate::common::effect_result::chain::SourceProof<'_>| {
            let probe = proof.resolve(cache)?;
            let (token, output) = cache.lookup(&probe)?;
            let owner = views
                .iter()
                .position(|(_, held)| held.same_allocation(&output))
                .unwrap_or(views.len());
            let bytes = (input.cost)(output.storage_size()).ok()?;
            let stored = push_stack(
                &mut views,
                (token, output),
                budgets.transient_reservations(local, transient_limit, &mut view_tickets),
            );
            if stored.is_err() {
                metadata_failed = true;
                return None;
            }
            Some(effect_inputs::Hit {
                token,
                owner,
                bytes,
            })
        };
        let result = input.collect_effect_inputs(
            key,
            scratch_capacity,
            &budgets.transient,
            &mut lookup,
            budgets.transient_reservations(local, transient_limit, &mut plan_tickets),
        );
        let plan = match result {
            Ok(plan) if !metadata_failed => plan,
            Ok(_)
            | Err(GpuError::Budget {
                domain: "transient",
                ..
            }) => {
                return Ok((ordinary_bytes, Inputs::default()));
            }
            Err(error) => return Err(error),
        };
        if plan.is_empty() {
            return Ok((ordinary_bytes, Inputs::default()));
        }
        view_tickets.extend(plan_tickets);
        Ok((
            plan.bytes(),
            Inputs {
                plan,
                views,
                tickets: view_tickets,
            },
        ))
    }

    pub(in crate::gpu) fn adopt_effect_inputs(&mut self, inputs: Inputs) -> Result<(), GpuError> {
        let Inputs {
            plan,
            mut views,
            mut tickets,
        } = inputs;
        let local = &self.budget_scope;
        let budgets = self.budgets;
        let limit = self.gpu.limits.transient_bytes;
        let mut pins = Vec::new();
        for &owner in plan.owners() {
            let output = &views[owner].1;
            let bytes = target_bytes(output.storage_size(), self.quality)?;
            tickets.push(local.borrow_target(bytes, self.gpu.limits.target_bytes)?);
            push_stack(
                &mut pins,
                output.clone(),
                budgets.transient_reservations(local, limit, &mut tickets),
            )?;
        }
        views.retain(|(token, _)| plan.entries().iter().any(|entry| entry.token == *token));
        self.effect_inputs = views;
        self.frame_effects.adopt_inputs(pins);
        self.tickets.extend(tickets);
        self.offscreen.set_effect_inputs(plan);
        self.effect_results.release_tail_outputs(|token| {
            self.effect_inputs.iter().any(|(kept, _)| *kept == token)
        });
        Ok(())
    }

    pub(super) fn effect_input(&self, entry: &effect_inputs::Entry) -> Target {
        #[cfg(feature = "profiling")]
        crate::profiling::record_effect_input_event(
            crate::profiling::EffectInputEvent::InputInstalls,
            1,
        );
        let output = &self
            .effect_inputs
            .iter()
            .find(|(token, _)| *token == entry.token)
            .expect("selected source owner")
            .1;
        debug_assert_eq!(output.size, entry.grid.output_size);
        debug_assert_eq!(
            output
                .source_crop
                .map_or(output.storage_size(), |crop| { crop.canonical_storage() }),
            entry.grid.output_storage
        );
        output.clone()
    }
}
