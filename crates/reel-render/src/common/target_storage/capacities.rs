//! Stable scratch capacity classes for continuous changes of logical bounds.
use super::*;
use crate::common::target_plan::Requirements;

#[derive(Clone, Copy)]
pub(crate) struct Padding {
    min_alignment: u32,
    alignment_divisor: u32,
    extra_divisor: u64,
    borrow_viewport: bool,
}

impl Padding {
    pub(crate) fn for_samples(samples: u32) -> Self {
        if samples > 1 {
            Self {
                min_alignment: 64,
                alignment_divisor: 16,
                extra_divisor: 4,
                borrow_viewport: false,
            }
        } else {
            Self {
                min_alignment: 32,
                alignment_divisor: 32,
                extra_divisor: 8,
                borrow_viewport: false,
            }
        }
    }

    pub(crate) fn desktop_multisample() -> Self {
        Self {
            alignment_divisor: 8,
            borrow_viewport: true,
            ..Self::for_samples(4)
        }
    }
}

impl Plan {
    /// Stabilize the physical classes produced by lifetime sharing. The logical
    /// map is composed with the padded classes, preserving every source grid and
    /// the already established simultaneous-use multiplicity.
    #[expect(
        clippy::too_many_arguments,
        reason = "scratch capacity and backend accounting"
    )]
    pub(crate) fn padded_capacities(
        &self,
        root: [u32; 2],
        max_dimension: u32,
        byte_limit: u64,
        cost: &dyn Fn([u32; 2]) -> Result<u64, GpuError>,
        resident: &Requirements,
        padding: Padding,
    ) -> Result<Option<Self>, GpuError> {
        let Some(padding) = Self::capacities(
            &self.requirements,
            root,
            max_dimension,
            byte_limit,
            cost,
            resident,
            padding,
        )?
        else {
            return Ok(None);
        };
        let mut mappings = Vec::new();
        for mapping in &self.mappings {
            mappings.push(Mapping {
                logical: mapping.logical,
                storage: padding.storage_size(mapping.storage),
            });
        }
        for mapping in &padding.mappings {
            if self
                .mappings
                .binary_search_by_key(&mapping.logical, |entry| entry.logical)
                .is_err()
            {
                mappings.push(Mapping {
                    logical: mapping.logical,
                    storage: mapping.storage,
                });
            }
        }
        mappings.sort_unstable_by_key(|mapping| mapping.logical);
        Ok(Some(Self {
            mappings,
            ..padding
        }))
    }

    /// Keep output exact. Limit padding by the backend's byte cost and by the
    /// physical peak of the entire frame.
    #[expect(
        clippy::too_many_arguments,
        reason = "scratch capacity and backend accounting"
    )]
    pub(crate) fn capacities(
        required: &Requirements,
        root: [u32; 2],
        max_dimension: u32,
        byte_limit: u64,
        cost: &dyn Fn([u32; 2]) -> Result<u64, GpuError>,
        resident: &Requirements,
        padding: Padding,
    ) -> Result<Option<Self>, GpuError> {
        let mut baseline = 0u64;
        for (size, count) in required.iter() {
            baseline = baseline
                .checked_add(
                    cost(size)?
                        .checked_mul(count)
                        .ok_or(GpuError::InvalidSize)?,
                )
                .ok_or(GpuError::InvalidSize)?;
        }
        let mut spare = byte_limit.saturating_sub(baseline);
        if baseline > byte_limit {
            return Ok(None);
        }
        let mut plan = Self {
            bytes: baseline,
            ..Default::default()
        };
        for (size, count) in required
            .iter()
            .filter(|(size, _)| *size != root && !required.exact().contains(size))
        {
            let Some((storage, total_extra)) =
                padded_size(size, root, count, max_dimension, spare, cost, padding)?
            else {
                continue;
            };
            spare -= total_extra;
            plan.bytes += total_extra;
            plan.mappings.push(Mapping {
                logical: size,
                storage,
            });
        }
        plan.requirements = Requirements::collect(
            required
                .iter()
                .map(|(size, count)| (plan.storage_size(size), count)),
        )?
        .with_exact(required.exact());
        resident_capacities(
            &mut plan,
            required,
            resident,
            root,
            max_dimension,
            byte_limit,
            cost,
            padding,
        )?;
        if plan.mappings.is_empty() {
            return Ok(None);
        }
        Ok(Some(plan))
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "one complete scratch capacity selection"
)]
fn resident_capacities(
    plan: &mut Plan,
    required: &Requirements,
    resident: &Requirements,
    root: [u32; 2],
    max_dimension: u32,
    byte_limit: u64,
    cost: &dyn Fn([u32; 2]) -> Result<u64, GpuError>,
    padding: Padding,
) -> Result<(), GpuError> {
    for (logical, count) in required
        .iter()
        .filter(|(size, _)| *size != root && !required.exact().contains(size))
    {
        let previous = plan.storage_size(logical);
        let original_bytes = cost(logical)?;
        let previous_bytes = cost(previous)?;
        let available = resident
            .count(previous)
            .saturating_sub(plan.requirements.count(previous) - count);
        // Compare the incremental allocations for this class, after preserving
        // every other logical class's multiplicity. A partially resident pool
        // still avoids native texture and scheduling-owner construction.
        let mut selected = (
            previous_bytes
                .checked_mul(count.saturating_sub(available))
                .ok_or(GpuError::InvalidSize)?,
            previous_bytes,
            previous,
        );
        for (capacity, available) in resident.iter() {
            if capacity == previous
                || (0..2)
                    .any(|axis| capacity[axis] < logical[axis] || capacity[axis] > max_dimension)
            {
                continue;
            }
            let available = available.saturating_sub(plan.requirements.count(capacity));
            if available == 0 {
                continue;
            }
            let bytes = cost(capacity)?;
            let extra = bytes.saturating_sub(original_bytes);
            let larger_viewport = padding.borrow_viewport
                && capacity == root
                && available >= count
                && extra <= original_bytes;
            if !larger_viewport && extra > original_bytes / padding.extra_divisor {
                continue;
            }
            let total = plan.bytes - previous_bytes * count;
            let Some(total) = bytes
                .checked_mul(count)
                .and_then(|extra| total.checked_add(extra))
            else {
                continue;
            };
            let missing = bytes
                .checked_mul(count.saturating_sub(available))
                .ok_or(GpuError::InvalidSize)?;
            if total <= byte_limit && (missing, bytes, capacity) < selected {
                selected = (missing, bytes, capacity);
            }
        }
        let (_, bytes, capacity) = selected;
        if capacity == previous {
            continue;
        }
        plan.bytes = plan.bytes - previous_bytes * count + bytes * count;
        plan.requirements.relocate(previous, capacity, count);
        match plan
            .mappings
            .binary_search_by_key(&logical, |entry| entry.logical)
        {
            Ok(index) if logical == capacity => {
                plan.mappings.remove(index);
            }
            Ok(index) => plan.mappings[index].storage = capacity,
            Err(_) => {
                plan.mappings.push(Mapping {
                    logical,
                    storage: capacity,
                });
                plan.mappings.sort_unstable_by_key(|entry| entry.logical);
            }
        }
    }
    Ok(())
}

/// Keep an already affordable square bucket. A rejected thin/small source tries
/// axis-sized buckets, reducing the more inflated axis until the same byte cap
/// admits it. Exact sizing is the final candidate, with no changed quality tier.
fn padded_size(
    size: [u32; 2],
    root: [u32; 2],
    count: u64,
    max_dimension: u32,
    spare: u64,
    cost: &dyn Fn([u32; 2]) -> Result<u64, GpuError>,
    padding: Padding,
) -> Result<Option<([u32; 2], u64)>, GpuError> {
    let before = cost(size)?;
    let bucket = |value: u32, divisor: u32| {
        value
            .checked_next_power_of_two()
            .map(|power| (power / divisor).max(1))
            .ok_or(GpuError::InvalidSize)
    };
    let square =
        bucket(size[0].max(size[1]), padding.alignment_divisor)?.max(padding.min_alignment);
    let mut quantum = [square; 2];
    let mut square_candidate = true;
    loop {
        let round = |axis: usize| -> Result<u32, GpuError> {
            let extent = size[axis]
                .div_ceil(quantum[axis])
                .checked_mul(quantum[axis])
                .ok_or(GpuError::InvalidSize)?;
            // Do not add pixels outside a viewport already containing this axis.
            Ok(if padding.borrow_viewport && size[axis] <= root[axis] {
                extent.min(root[axis])
            } else {
                extent
            })
        };
        let storage = [round(0)?, round(1)?];
        if storage == size {
            return Ok(None);
        }
        if storage.iter().all(|&extent| extent <= max_dimension) {
            let extra = cost(storage)?
                .checked_sub(before)
                .ok_or(GpuError::InvalidSize)?;
            let total = extra.checked_mul(count).ok_or(GpuError::InvalidSize)?;
            if extra <= before / padding.extra_divisor && total <= spare {
                return Ok(Some((storage, total)));
            }
        }
        if square_candidate {
            quantum = [bucket(size[0], 32)?, bucket(size[1], 32)?];
            square_candidate = false;
        } else {
            let inflation = [
                u64::from(storage[0] - size[0]) * u64::from(size[1]),
                u64::from(storage[1] - size[1]) * u64::from(size[0]),
            ];
            let axis = usize::from(inflation[1] > inflation[0]);
            let axis = if quantum[axis] > 1 { axis } else { 1 - axis };
            quantum[axis] = (quantum[axis] / 2).max(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn required(values: &[([u32; 2], u64)]) -> Requirements {
        Requirements::collect(values.iter().copied()).unwrap()
    }
    fn cost(size: [u32; 2]) -> Result<u64, GpuError> {
        Ok(area(size) * 4)
    }

    #[test]
    fn viewport_reuse_borrows_only_existing_spare_capacity_inside_the_frame_budget() {
        let root = [1280, 720];
        let large = [704, 704];
        let small = [384, 320];
        let viewport_bytes = cost(root).unwrap();
        for (logical, warm, budget, borrowed) in [
            (large, 2, 2 * viewport_bytes, true),
            (large, 1, 2 * viewport_bytes, false),
            (large, 2, 2 * viewport_bytes - 1, false),
            (small, 2, 2 * viewport_bytes, false),
        ] {
            let inputs = required(&[(root, 1), (logical, 1)]);
            let resident = required(&[(root, warm)]);
            let plan = Plan::capacities(
                &inputs,
                root,
                4096,
                budget,
                &cost,
                &resident,
                Padding::desktop_multisample(),
            )
            .unwrap();
            assert_eq!(
                plan.as_ref()
                    .is_some_and(|plan| plan.storage_size(logical) == root),
                borrowed
            );
            if let Some(plan) = plan {
                assert_eq!(plan.storage_size(root), root);
                assert!(plan.bytes() <= budget);
            }
        }
    }

    #[test]
    fn partial_resident_classes_minimize_new_storage_within_the_same_byte_cap() {
        let root = [960, 544];
        let a = [481, 380];
        let b = [491, 380];
        let padded = [512, 384];
        let resident_size = [512, 400];
        let inputs = required(&[(root, 1), (a, 3)]);
        let resident = required(&[(root, 1), (resident_size, 2)]);
        let limit = cost(root).unwrap() + 3 * cost(resident_size).unwrap();
        let plan = Plan::capacities(
            &inputs,
            root,
            4096,
            limit,
            &cost,
            &resident,
            Padding::for_samples(1),
        )
        .unwrap()
        .unwrap();
        assert_eq!(plan.storage_size(a), resident_size);
        assert_eq!(plan.requirements.count(resident_size), 3);
        assert_eq!(plan.bytes, limit);
        assert_eq!(
            plan.requirements
                .iter()
                .map(|(size, count)| count.saturating_sub(resident.count(size)))
                .sum::<u64>(),
            1,
            "two existing owners satisfy the enlarged simultaneous-use class"
        );
        let competing = required(&[(padded, 2), (resident_size, 2)]);
        let preferred = Plan::capacities(
            &inputs,
            root,
            4096,
            limit,
            &cost,
            &competing,
            Padding::for_samples(1),
        )
        .unwrap()
        .unwrap();
        assert_eq!(preferred.storage_size(a), padded);

        let inputs = required(&[(root, 1), (a, 2), (b, 2)]);
        let resident = required(&[(root, 1), (resident_size, 3)]);
        let limit = cost(root).unwrap() + 4 * cost(resident_size).unwrap();
        let shared = Plan::capacities(
            &inputs,
            root,
            4096,
            limit,
            &cost,
            &resident,
            Padding::for_samples(1),
        )
        .unwrap()
        .unwrap();
        assert_eq!(shared.storage_size(a), resident_size);
        assert_eq!(shared.storage_size(b), resident_size);
        assert_eq!(shared.requirements.count(resident_size), 4);
        assert_eq!(shared.bytes, limit);
        assert!(cost(resident_size).unwrap() - cost(a).unwrap() <= cost(a).unwrap() / 8);
        let tight = cost(root).unwrap() + 4 * cost(padded).unwrap();
        let fallback = Plan::capacities(
            &inputs,
            root,
            4096,
            tight,
            &cost,
            &resident,
            Padding::for_samples(1),
        )
        .unwrap()
        .unwrap();
        assert_eq!(fallback.requirements.count(resident_size), 0);
        assert_eq!(fallback.bytes, tight);
    }

    #[test]
    fn padding_respects_full_frame_budget_and_backend_layout_cost() {
        let root = [960, 544];
        let size = [481, 384];
        let inputs = required(&[(root, 1), (size, 2)]);
        let exact = cost(root).unwrap() + 2 * cost(size).unwrap();
        assert!(
            Plan::capacities(
                &inputs,
                root,
                4096,
                exact,
                &cost,
                &Requirements::default(),
                Padding::for_samples(1)
            )
            .unwrap()
            .is_none()
        );
        let limited = Plan::capacities(
            &inputs,
            root,
            500,
            u64::MAX,
            &cost,
            &Requirements::default(),
            Padding::for_samples(1),
        )
        .unwrap()
        .unwrap();
        assert_eq!(limited.storage_size(size), [496, 384]);
        assert!(
            limited
                .storage_size(size)
                .iter()
                .all(|&extent| extent <= 500)
        );
        let small = required(&[([1, 1], 1)]);
        assert!(
            Plan::capacities(
                &small,
                root,
                4096,
                u64::MAX,
                &cost,
                &Requirements::default(),
                Padding::for_samples(1)
            )
            .unwrap()
            .is_none()
        );
        let padded =
            |size: [u32; 2]| Ok(u64::from(size[0].div_ceil(32) * 32) * u64::from(size[1]) * 4);
        let budget = padded(root).unwrap() + 2 * padded(size).unwrap();
        let plan = Plan::capacities(
            &inputs,
            root,
            4096,
            budget,
            &padded,
            &Requirements::default(),
            Padding::for_samples(1),
        )
        .unwrap()
        .unwrap();
        assert_eq!(plan.bytes(), budget);
        assert_eq!(plan.storage_size(size), [512, 384]);
        assert_eq!(plan.requirements().count(root), 1);
    }
}
