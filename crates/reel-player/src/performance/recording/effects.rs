//! Log frame completion and serial pass totals without per-draw events.
pub(super) fn print(elapsed_ms: u128) {
    if let Some((frame, dropped)) = reel_render::profiling::drain_frame_completion()
        && (frame.completed != 0 || frame.timeouts != 0 || frame.errors != 0 || dropped != 0)
    {
        eprintln!(
            "[reel-frame-completion] t_ms={elapsed_ms} completed={} timeouts={} errors={} prepare_to_completion_wall_us={} submit_tail_wait_wall_us={} max_prepare_to_completion_wall_us={} max_submit_tail_wait_wall_us={} failed_prepare_to_observation_wall_us={} failed_submit_tail_wait_wall_us={} dropped={dropped} gpu_timestamp=false",
            frame.completed,
            frame.timeouts,
            frame.errors,
            frame.prepare_to_completion_wall_us,
            frame.submit_tail_wait_wall_us,
            frame.max_prepare_to_completion_wall_us,
            frame.max_submit_tail_wait_wall_us,
            frame.failed_prepare_to_observation_wall_us,
            frame.failed_submit_tail_wait_wall_us,
        );
    }
    if let Some((passes, dropped)) = reel_render::profiling::drain_serial_passes() {
        for pass in passes {
            if pass.calls != 0 {
                eprintln!(
                    "[reel-pass] t_ms={elapsed_ms} kind={} calls={} viewport_pixels={} storage_pixels={} scissor_pixels={} geometry_references={} prior_drain_us={} submit_wall_us={} completion_drain_us={} max_completion_drain_us={}",
                    pass.label,
                    pass.calls,
                    pass.viewport_pixels,
                    pass.storage_pixels,
                    pass.scissor_pixels,
                    pass.geometry_references,
                    pass.prior_drain_us,
                    pass.submit_wall_us,
                    pass.completion_drain_us,
                    pass.max_completion_drain_us
                );
            }
        }
        if dropped != 0 {
            eprintln!("[reel-pass-loss] t_ms={elapsed_ms} dropped={dropped}");
        }
    }
}
