//! Sprite emission producers reuse the common stage clock and result protocol.
use super::queue::ChargedQueue;
use super::{AdapterError, HostTicket, Session, activity::Command, results, stage, text};

use aside_vm::{Heap, HeapError, RootKind, RootToken, Value, ValueTag};
use reel_ui::stage::{
    NodeId, NodeKind,
    particles::{
        ParticleBatches, ParticleConfig, ParticleCurve, ParticleEmission, ParticleFrame,
        ParticleNode,
    },
};

#[derive(aside_host::Properties)]
#[expect(
    dead_code,
    reason = "The enum variants declare the generated ordered constructor schema."
)]
pub(super) enum ParticleField {
    /// Image asset used for each emitted sprite.
    #[aside(name="source",ty=String,readonly)]
    Source,
    /// Deterministic random seed for this node's emissions.
    #[aside(name="seed",ty=Int,default=0,readonly)]
    Seed,
    /// Finite nonnegative size multiplier for every living and future sprite.
    /// Defaults to 1; changing it preserves positions, motion and emission clocks.
    #[aside(name="size_scale",ty=Any,doc_type=aside_host::source::number(),default=1,validate=validate_size_scale,animatable)]
    SizeScale,
}
pub(super) const PREFIX: &[&str] = <ParticleField as aside_host::PropertySchema>::NAMES;

pub(super) fn emission_parameters() -> Vec<aside_host::NativeParameter> {
    use super::registry::{nullable, optional, required};
    use aside_vm::bytecode::Const;
    let number = |name: &str, value: f64| optional(name, Const::FloatBits(value.to_bits()));
    vec![
        required("node"),
        optional("burst", Const::Int(1)),
        number("rate", 0.),
        nullable("duration"),
        number("lifetime", 5.),
        number("lifetime_spread", 0.),
        number("velocity_x", 0.),
        number("velocity_y", 80.),
        number("spread_x", 20.),
        number("spread_y", 20.),
        number("acceleration_x", 0.),
        number("acceleration_y", 0.),
        number("size", 12.),
        number("size_spread", 4.),
        nullable("size_end"),
        number("opacity_start", 1.),
        number("opacity_end", 0.),
        number("spin", 0.),
        number("spin_spread", 30.),
        number("x", 0.),
        number("y", 0.),
        nullable("owner"),
        nullable("size_curve"),
        number("angle", 0.),
        number("angle_spread", 0.),
        number("radial_speed", 0.),
        number("radial_spread", 0.),
        number("direction", 0.),
        number("direction_spread", 180.),
        number("damping", 0.),
        number("prewarm", 0.),
        nullable("opacity_curve"),
    ]
}
pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{named, nullable, number};
    let contract = super::source::contract("reel::emit").expect("emit is registered");
    let hints = contract
        .parameters
        .iter()
        .map(|parameter| {
            (
                parameter.name.as_str(),
                match parameter.name.as_str() {
                    "node" => named("reel::types::ParticlesNode"),
                    "owner" => super::scopes::owner_type(),
                    "burst" => TypeHint::Int,
                    "size_curve" | "opacity_curve" => nullable(named("std::math::Curve")),
                    "duration" | "size_end" => nullable(number()),
                    _ => number(),
                },
            )
        })
        .collect::<Vec<_>>();
    api.refine("reel::emit", named("reel::types::ParticleActivity"), &hints);
}
pub(super) fn kind(
    heap: &Heap,
    args: &[Value],
    origin: Option<std::sync::Arc<str>>,
) -> Result<NodeKind, AdapterError> {
    let source = text::read_string(heap, args[0])?;
    if source.is_empty() {
        return Err(AdapterError::Input("particle source must not be empty"));
    }
    let seed = args[1]
        .as_int()
        .ok_or(AdapterError::Input("particle seed must be int"))? as u64;
    Ok(NodeKind::Particles(ParticleNode {
        source,
        origin,
        seed,
        size_scale: stage::nonnegative(heap, args[2])?,
        batches: Default::default(),
        time: 0.,
    }))
}
fn configuration(args: &[Value], seed: u64) -> Result<ParticleConfig, AdapterError> {
    let n = |i: usize| {
        args[i]
            .as_int()
            .map(|v| v as f64)
            .or_else(|| args[i].as_float())
            .ok_or(AdapterError::Input("particle parameter must be a number"))
    };
    let config = ParticleConfig {
        rate: n(2)?,
        burst: args[1]
            .as_int()
            .filter(|count| *count >= 0)
            .ok_or(AdapterError::Input(
                "particle burst must be a nonnegative int",
            ))? as u64,
        lifetime: n(4)?,
        lifetime_spread: n(5)?,
        seed,
        velocity: [n(6)?, n(7)?],
        spread: [n(8)?, n(9)?],
        acceleration: [n(10)?, n(11)?],
        size: n(12)?,
        size_spread: n(13)?,
        size_end: if args[14].tag() == ValueTag::Null {
            None
        } else {
            Some(n(14)?)
        },
        opacity: [n(15)?, n(16)?],
        spin: n(17)?,
        spin_spread: n(18)?,
        size_curve: None,
        opacity_curve: None,
        angle: n(23)?,
        angle_spread: n(24)?,
        radial_speed: n(25)?,
        radial_spread: n(26)?,
        direction: n(27)?,
        direction_spread: n(28)?,
        damping: n(29)?,
    };
    validate_configuration(&config)?;
    Ok(config)
}
fn validate_configuration(config: &ParticleConfig) -> Result<(), AdapterError> {
    let numbers = [
        config.rate,
        config.lifetime,
        config.lifetime_spread,
        config.size,
        config.size_spread,
        config.spin,
        config.spin_spread,
        config.angle,
        config.angle_spread,
        config.radial_speed,
        config.radial_spread,
        config.direction,
        config.direction_spread,
        config.damping,
    ]
    .into_iter()
    .chain(config.velocity)
    .chain(config.spread)
    .chain(config.acceleration)
    .chain(config.opacity)
    .chain(config.size_end);
    if numbers.into_iter().any(|value| !value.is_finite())
        || config.burst > i64::MAX as u64
        || config.rate < 0.
        || config.lifetime <= 0.
        || config.lifetime_spread < 0.
        || config.lifetime_spread > config.lifetime
        || !config.max_lifetime().is_finite()
        || config.spread.iter().any(|v| *v < 0.)
        || config.size < 0.
        || config.size_spread < 0.
        || config.size_spread > config.size
        || config.size_end.is_some_and(|size| size < 0.)
        || config.spin_spread < 0.
        || config.angle_spread < 0.
        || config.radial_speed < 0.
        || config.radial_spread < 0.
        || config.radial_spread > config.radial_speed
        || config.direction_spread < 0.
        || config.damping < 0.
        || config.opacity.iter().any(|v| !(0. ..=1.).contains(v))
        || !(config.rate * config.max_lifetime()).is_finite()
        || config.rate * config.max_lifetime() + config.burst as f64 >= u64::MAX as f64
    {
        return Err(AdapterError::Input(
            "invalid particle rate, lifetime, spread, size or opacity",
        ));
    }
    Ok(())
}
pub(super) fn validate(heap: &Heap, _: Value, index: u32, value: Value) -> Result<(), HeapError> {
    if index < 2 {
        return Err(HeapError::ReadOnly);
    }
    if index == ParticleField::SizeScale.index() as u32 {
        return validate_size_scale(heap, value);
    }
    stage::validate_layout_property(heap, index - PREFIX.len() as u32, value)
}
fn validate_size_scale(heap: &Heap, value: Value) -> Result<(), HeapError> {
    stage::nonnegative(heap, value)
        .map(|_| ())
        .map_err(|_| HeapError::TypeMismatch)
}

/// Exact finite end time, found backwards without retaining individual particles.
/// Earlier births cannot improve `end` once even their maximum lifetime ends before it.
struct Completion {
    end: f64,
    next: u64,
}
impl Completion {
    fn new(config: &ParticleConfig, duration: f64) -> Self {
        let last = config.last_index(duration);
        if last == 0 {
            Self { end: 0., next: 0 }
        } else if config.lifetime_spread == 0. {
            Self {
                end: config.birth_time(last) + config.lifetime,
                next: 0,
            }
        } else {
            Self {
                end: 0.,
                next: last,
            }
        }
    }
    fn advance(&mut self, config: &ParticleConfig, budget: u32) -> u32 {
        let mut work = 0;
        while self.next != 0 && work < budget {
            work += 1;
            let birth = config.birth_time(self.next);
            if birth + config.max_lifetime() <= self.end {
                self.next = 0;
                break;
            }
            self.end = self.end.max(birth + config.lifetime_at(self.next));
            self.next -= 1;
        }
        work
    }
}

struct Live {
    root: RootToken,
    target: NodeId,
    sequence: u64,
    config: ParticleConfig,
    frame: ParticleFrame,
    deferred_prewarm: f64,
    started: f64,
    paused: bool,
    completion: Option<Completion>,
}
impl Live {
    fn projection(&self) -> ParticleEmission {
        ParticleEmission {
            sequence: self.sequence,
            config: self.config.clone(),
            frame: self.frame,
            started: self.started,
            paused: self.paused,
        }
    }
}
#[derive(Default)]
pub(super) struct Particles {
    live: ChargedQueue<Live>,
    time: f64,
    remaining: usize,
    // Last node-retirement version checked; ordinary property changes keep this pass valid.
    revision: u64,
    pub(super) woke: bool,
}
pub(super) struct ParticlesSnapshot {
    time: f64,
    revision: u64,
}

impl Particles {
    pub(super) fn snapshot_if_clean(&self) -> Option<ParticlesSnapshot> {
        if !self.live.is_empty() {
            return None;
        }
        Some(ParticlesSnapshot {
            time: self.time,
            revision: self.revision,
        })
    }

    pub(super) fn restore_snapshot(snapshot: &ParticlesSnapshot) -> Self {
        Self {
            time: snapshot.time,
            revision: snapshot.revision,
            ..Self::default()
        }
    }

    pub(super) fn owners_changed(&mut self) {
        self.remaining = self.live.len();
    }
    /// Splice a replacement into the ordered list shared by successive views.
    fn project(
        stage: &stage::StageBinding,
        target: NodeId,
        sequence: u64,
        replacement: Option<ParticleEmission>,
    ) -> ParticleBatches {
        let NodeKind::Particles(node) = &stage.scene.node(target).unwrap().kind else {
            unreachable!()
        };
        // Maintenance rotates its queue; saved records therefore need not
        // arrive in paint order. Sequence remains the single ordering source.
        let at = node
            .batches
            .partition_point(|batch| batch.sequence < sequence);
        let replacing = node
            .batches
            .get(at)
            .is_some_and(|batch| batch.sequence == sequence);
        node.batches[..at]
            .iter()
            .cloned()
            .chain(replacement)
            .chain(node.batches[at + usize::from(replacing)..].iter().cloned())
            .collect()
    }
    pub fn has_active(&self) -> bool {
        !self.live.is_empty()
    }
    pub fn take_wake(&mut self) -> bool {
        std::mem::take(&mut self.woke)
    }
    pub fn needs_time(&self) -> bool {
        self.live.iter().any(|live| !live.paused)
    }
    pub fn needs_work(&self, retirement_revision: u64) -> bool {
        self.remaining != 0 || (!self.live.is_empty() && self.revision != retirement_revision)
    }
    pub fn begin(&mut self, time: f64) -> Result<(), AdapterError> {
        if !time.is_finite() || time < self.time {
            return Err(AdapterError::Input(
                "activity clock must be finite and monotonic",
            ));
        }
        if self.remaining == 0 && time != self.time {
            self.time = time;
            self.remaining = self.live.len();
        }
        Ok(())
    }
    pub fn clear(&mut self) {
        // Only session retirement discards a pending wake along with the roots.
        self.live = Default::default();
        self.remaining = 0;
        self.woke = false;
    }

    /// Apply any prewarm deferred during past replay to surviving emissions.
    pub(super) fn materialize_deferred_prewarm(
        &mut self,
        stage: &mut stage::StageBinding,
    ) -> Result<(), AdapterError> {
        let mut materialized = false;
        for live in self.live.iter_mut() {
            if live.deferred_prewarm <= 0. {
                continue;
            }
            live.frame.elapsed += live.deferred_prewarm;
            live.deferred_prewarm = 0.;
            if stage.scene.node(live.target).is_some() {
                let batches = Self::project(stage, live.target, live.sequence, Some(live.projection()));
                stage.scene.set_particle_batches(live.target, batches)?;
            }
            materialized = true;
        }
        if materialized {
            self.remaining = self.live.len();
        }
        Ok(())
    }
}

impl Session {
    pub(super) fn maintain_particles(&mut self, budget: u32) -> Result<u32, AdapterError> {
        if !self.fg.particles.needs_work(self.fg.stage.retirement_revision) {
            return Ok(0);
        }
        if self.fg.particles.remaining == 0 {
            self.fg.particles.remaining = self.fg.particles.live.len();
        }
        let replaying_past = self.fg.story.replaying_past(self.jumping());
        let mut work = 0;
        while work < budget && self.fg.particles.remaining != 0 {
            let live = &mut self.fg.particles.live[0];
            let result = self.vm.heap().root_value(live.root)?;
            let node = self.fg.stage.scene.node(live.target);
            let cancelled = node.is_none()
                || !super::scopes::owner_live(
                    self.vm.heap(),
                    results::owner(self.vm.heap(), result)?,
                );
            let mut terminal = cancelled.then_some(results::TaskResult::Cancelled);
            let mut pending_completion = false;
            if !cancelled {
                // Keep the clock origin unchanged between controls so a
                // snapshot does not introduce a different floating-point sum.
                let elapsed = live.frame.elapsed
                    + if live.paused {
                        0.
                    } else {
                        self.fg.particles.time - live.started
                    };
                if let Some(completion) = &mut live.completion {
                    if replaying_past {
                        work += 1;
                    } else {
                        work += completion.advance(&live.config, budget - work).max(1);
                        pending_completion = completion.next != 0;
                        if !pending_completion && elapsed >= completion.end {
                            terminal = Some(results::TaskResult::Returned(
                                self.vm.heap_mut().alloc_string("Completed")?,
                            ));
                        }
                    }
                } else {
                    work += 1;
                    if elapsed * live.config.rate + live.config.burst as f64 >= u64::MAX as f64 {
                        terminal = Some(results::TaskResult::Rejected(
                            self.vm
                                .heap_mut()
                                .alloc_string("particle birth index exceeds representable range")?,
                        ));
                    }
                }
            } else {
                work += 1;
            }
            let target = live.target;
            let sequence = live.sequence;
            if let Some(terminal) = terminal {
                if self.fg.stage.scene.node(target).is_some() {
                    let batches = Particles::project(&self.fg.stage, target, sequence, None);
                    self.fg.stage.scene.set_particle_batches(target, batches)?;
                }
                results::finish_task(self.vm.heap_mut(), result, terminal)?;
                self.vm
                    .heap_mut()
                    .release_root(self.fg.particles.live[0].root)?;
                self.fg.results.changed();
                self.fg.particles.woke = true;
                self.fg.particles.live.pop_front();
            } else {
                self.fg.stage
                    .scene
                    .set_particle_time(target, self.fg.particles.time)?;
                if pending_completion {
                    break;
                }
                self.fg.particles.live.rotate_front();
            }
            self.fg.particles.remaining -= 1;
        }
        if self.fg.particles.remaining == 0 {
            self.fg.particles.revision = self.fg.stage.retirement_revision;
        }
        self.fg.particles.live.release_if_empty();
        Ok(work)
    }

    pub(super) fn dispatch_emit(
        &mut self,
        ticket: HostTicket,
        budget: super::NativeBudget,
    ) -> Result<super::NativeDispatch, AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        // Admit both curves before allocating either one or consuming a sequence number.
        let mut curves = [(args[22], 0_u32), (args[31], 0_u32)];
        let mut required_work = 1_u32;
        for (curve, count) in &mut curves {
            if curve.tag() != ValueTag::Null {
                *count = aside_std::curve_key_count(self.vm.heap(), *curve)?;
                let work = count.saturating_mul((*count).max(1).ilog2() + 2);
                required_work = required_work.saturating_add(work);
            }
        }
        if budget.with_minimum(required_work) < required_work {
            return Ok(super::NativeDispatch::BudgetYield {
                work: 0,
                required_work,
            });
        }
        let prewarm = stage::number(self.vm.heap(), args[30])?;
        if !prewarm.is_finite() || prewarm < 0. {
            return Err(AdapterError::Input(
                "particle prewarm must be finite and nonnegative",
            ));
        }
        let target = args[0];
        let id = self.fg.stage.id(self.vm.heap(), target)?;
        let duration = if args[3].tag() == ValueTag::Null {
            None
        } else {
            let duration = stage::number(self.vm.heap(), args[3])?;
            if duration < 0. {
                return Err(AdapterError::Input("emission duration must be nonnegative"));
            }
            Some(duration)
        };
        let owner = self.activity_owner(ticket.task, args[21])?;
        let node = self.fg.stage.scene.node(id).unwrap();
        let NodeKind::Particles(batch) = &node.kind else {
            return Err(AdapterError::Input("emit requires a particles node"));
        };
        let sequence = (self
            .vm
            .heap()
            .host_payload(target, stage::node_payload::COUNTER)?
            .as_int()
            .unwrap() as u64)
            .checked_add(1)
            .ok_or(AdapterError::Input("particle emission sequence exhausted"))?;
        let seed = batch
            .seed
            .wrapping_add(sequence.wrapping_mul(0xa0761d6478bd642f));
        let mut config = configuration(args, seed)?;
        let origin = [
            stage::number(self.vm.heap(), args[19])?,
            stage::number(self.vm.heap(), args[20])?,
        ];
        let duration = if config.rate == 0. {
            Some(0.)
        } else {
            duration.map(|duration| duration + prewarm)
        };
        if !((prewarm + config.max_lifetime()).is_finite())
            || prewarm * config.rate + config.burst as f64 >= u64::MAX as f64
        {
            return Err(AdapterError::Input(
                "particle prewarm exceeds representable range",
            ));
        }
        if duration.is_some_and(|d| {
            !(d + config.max_lifetime()).is_finite()
                || d * config.rate + config.burst as f64 >= u64::MAX as f64
        }) {
            return Err(AdapterError::Input(
                "emission duration exceeds representable range",
            ));
        }
        for ((curve, count), destination) in curves
            .into_iter()
            .zip([&mut config.size_curve, &mut config.opacity_curve])
        {
            if count == 0 {
                continue;
            }
            let mut keys = Vec::with_capacity(count as usize);
            for index in 0..count {
                keys.push(aside_std::curve_key(self.vm.heap(), curve, index)?);
            }
            *destination = Some(ParticleCurve::new(keys));
        }
        let completion = duration.map(|duration| Completion::new(&config, duration));
        // Capture current effective dimensions, including scope overrides and
        // writes since the last stage projection.
        let dimension = |field: stage::NodeProperty| -> Result<f64, AdapterError> {
            let value = self
                .fg.stage
                .effective_property(self.vm.heap(), target, field)?;
            if value.tag() == ValueTag::Null {
                Ok(0.)
            } else {
                stage::number(self.vm.heap(), value)
            }
        };
        let extent = [
            dimension(stage::NodeProperty::Width)?,
            dimension(stage::NodeProperty::Height)?,
        ];
        self.fg.particles.live.reserve_one(self.vm.heap())?;
        let completed = if completion
            .as_ref()
            .is_some_and(|end| end.next == 0 && end.end <= prewarm)
        {
            Some(self.vm.heap_mut().alloc_string("Completed")?)
        } else {
            None
        };
        let defer_prewarm = self.fg.story.replaying_past(self.jumping()) && prewarm > 0.;
        let frame = ParticleFrame {
            origin,
            elapsed: if defer_prewarm { 0. } else { prewarm },
            duration,
            extent,
        };
        let projection = ParticleEmission {
            sequence,
            config: config.clone(),
            frame,
            started: self.fg.particles.time,
            paused: false,
        };
        let batches = if completed.is_none() {
            Some(Particles::project(
                &self.fg.stage,
                id,
                sequence,
                Some(projection),
            ))
        } else {
            None
        };
        let result = self.fg.results.create_particle(&mut self.vm, owner, target)?;
        let root = self
            .vm
            .heap_mut()
            .add_root(self.fg.root_owner, RootKind::Host, result)?;
        self.vm.heap_mut().set_host_payload(
            target,
            stage::node_payload::COUNTER,
            Value::int(sequence as i64),
        )?;
        if let Some(value) = completed {
            results::finish_task(
                self.vm.heap_mut(),
                result,
                results::TaskResult::Returned(value),
            )?;
            self.vm.heap_mut().release_root(root)?;
        } else {
            self.fg.stage
                .scene
                .set_particle_batches(id, batches.unwrap())?;
            self.fg.stage
                .scene
                .set_particle_time(id, self.fg.particles.time)?;
            self.fg.particles.live.push_reserved(Live {
                root,
                target: id,
                sequence,
                config,
                frame,
                deferred_prewarm: if defer_prewarm { prewarm } else { 0. },
                started: self.fg.particles.time,
                paused: false,
                completion,
            });
        }
        self.fg.particles.live.release_if_empty();
        self.respond_ready(ticket, result)?;
        Ok(super::NativeDispatch::Ready {
            work: required_work,
        })
    }
    fn end_emission(&mut self, index: usize, status: &str) -> Result<(), AdapterError> {
        let live = &self.fg.particles.live[index];
        let result = self.vm.heap().root_value(live.root)?;
        let value = self.vm.heap_mut().alloc_string(status)?;
        let target = live.target;
        let sequence = live.sequence;
        let batches = if self.fg.stage.scene.node(target).is_some() {
            Some(Particles::project(&self.fg.stage, target, sequence, None))
        } else {
            None
        };
        results::finish_task(
            self.vm.heap_mut(),
            result,
            results::TaskResult::Returned(value),
        )?;
        let live = self.fg.particles.live.remove(index).unwrap();
        // A sliced clock pass keeps unprocessed producers at the front and
        // rotates survivors behind them. Controls may arrive between slices.
        if index < self.fg.particles.remaining {
            self.fg.particles.remaining -= 1;
        }
        self.vm.heap_mut().release_root(live.root)?;
        if let Some(batches) = batches {
            self.fg.stage.scene.set_particle_batches(target, batches)?;
        }
        self.fg.results.changed();
        Ok(())
    }
    pub(super) fn control_particles(
        &mut self,
        ticket: HostTicket,
        result: Value,
        command: Command,
    ) -> Result<(), AdapterError> {
        if let Some(index) = self.fg.particles.live.iter().position(|live| {
            self.vm
                .heap()
                .root_value(live.root)
                .is_ok_and(|v| v.same_bits(result))
        }) {
            match command {
                Command::Pause | Command::Resume => {
                    let live = &self.fg.particles.live[index];
                    let paused = command == Command::Pause;
                    let mut projection = live.projection();
                    projection.frame = projection.frame_at(self.fg.particles.time);
                    projection.started = self.fg.particles.time;
                    projection.paused = paused;
                    let target = live.target;
                    let sequence = live.sequence;
                    let batches =
                        Particles::project(&self.fg.stage, target, sequence, Some(projection.clone()));
                    let live = &mut self.fg.particles.live[index];
                    live.frame = projection.frame;
                    live.started = projection.started;
                    live.paused = paused;
                    self.fg.stage.scene.set_particle_batches(target, batches)?;
                }
                Command::Stop => self.end_emission(index, "Stopped")?,
                Command::Finish => {
                    if self.fg.particles.live[index].frame.duration.is_none() {
                        return Err(AdapterError::Input(
                            "continuous emission has no final value; use stop",
                        ));
                    }
                    self.end_emission(index, "Completed")?;
                }
                Command::Await => unreachable!("particles await through the completion adapter"),
            }
        }
        self.fg.particles.live.release_if_empty();
        self.respond_ready(ticket, result)
    }
}
