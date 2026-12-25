pub mod checks;
pub mod fixture;
pub fn limits() -> reel_ui::app::GeometryLimits {
    reel_ui::app::GeometryLimits {
        max_bytes: 4 * 1024 * 1024,
    }
}
pub mod raw_probe;
