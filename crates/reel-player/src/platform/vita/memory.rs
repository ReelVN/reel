pub(super) fn script_memory_limit(
    default_bytes: u64,
    requested_bytes: u64,
    minimum_bytes: u64,
    resident_program_bytes: u64,
    available_main_bytes: u64,
) -> u64 {
    // The current and replacement VMs can coexist during restore. Both account
    // for the same resident program, which is already deducted from free MAIN.
    let safe_limit = resident_program_bytes.saturating_add(available_main_bytes / 2);
    requested_bytes.clamp(minimum_bytes, default_bytes.max(safe_limit))
}

#[cfg(test)]
mod tests {
    use super::script_memory_limit;

    const MIB: u64 = 1 << 20;

    #[test]
    fn increase_leaves_space_for_the_replacement_vm() {
        let default = 80 * MIB;
        let requested = 96 * MIB;
        let minimum = 54 * MIB;
        let resident_program = 45 * MIB;
        assert_eq!(
            script_memory_limit(default, requested, minimum, resident_program, 120 * MIB),
            requested
        );
        assert_eq!(
            script_memory_limit(default, requested, minimum, resident_program, 90 * MIB),
            90 * MIB
        );
        assert_eq!(
            script_memory_limit(default, requested, minimum, resident_program, 0),
            default
        );
    }

    #[test]
    fn lower_limit_leaves_room_for_the_program_and_vm_startup() {
        let default = 80 * MIB;
        let minimum = 54 * MIB;
        assert_eq!(
            script_memory_limit(default, 16 * MIB, minimum, 0, 0),
            minimum
        );
        assert_eq!(
            script_memory_limit(default, 64 * MIB, minimum, 0, 0),
            64 * MIB
        );
    }
}
