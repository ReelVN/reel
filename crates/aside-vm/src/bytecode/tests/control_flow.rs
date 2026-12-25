//! Exception region and cleanup verification.
use super::*;

#[test]
fn every_normal_handler_entry_and_cleanup_bypass_is_rejected() {
    for instruction in [
        Instruction::new(Opcode::Jump, 2, 0, 0),
        Instruction::new(Opcode::BranchBool, 0, 6, 0),
        Instruction::new(Opcode::Move, 0, 0, 0),
        Instruction::new(Opcode::Jump, 6, 0, 0),
    ] {
        let mut p = fixtures::exception_regions();
        p.functions[0].code[1] = instruction;
        bad(p, ErrorKind::ControlFlow);
    }
    for instruction in [
        Instruction::new(Opcode::Jump, 6, 0, 0),
        Instruction::new(Opcode::Move, 0, 0, 0),
    ] {
        let mut p = fixtures::exception_regions();
        p.functions[0].code[3] = instruction;
        bad(p, ErrorKind::ControlFlow);
    }
    let mut p = fixtures::exception_regions();
    p.functions[0].code[5].operands[0] = 1;
    bad(p, ErrorKind::Region);
    let mut p = fixtures::exception_regions();
    p.functions[0].code[4] = Instruction::new(Opcode::Return, 0, 0, 0);
    bad(p, ErrorKind::ControlFlow);
    let mut p = fixtures::exception_regions();
    p.functions[0].regions[0]
        .catch
        .as_mut()
        .unwrap()
        .range
        .start = Pc(1);
    bad(p, ErrorKind::Region);
    let mut p = fixtures::helper_native();
    p.functions[0].code.pop();
    bad(p, ErrorKind::ControlFlow);
    let mut p = fixtures::helper_native();
    p.functions[0].code[0] = Instruction::new(Opcode::Rethrow, 0, 0, 0);
    bad(p, ErrorKind::ControlFlow);
}
#[test]
fn nested_try_can_leave_inside_finally_but_cannot_escape_it() {
    let mut p = fixtures::exception_regions();
    let f = &mut p.functions[0];
    f.code = vec![
        Instruction::new(Opcode::LoadConst, 0, 0, 0),
        Instruction::new(Opcode::Leave, 6, 0, 0),
        Instruction::new(Opcode::LoadConst, 0, 1, 0),
        Instruction::new(Opcode::Leave, 5, 0, 0),
        Instruction::new(Opcode::Leave, 5, 0, 0),
        Instruction::new(Opcode::EndFinally, 0, 0, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    f.regions = vec![
        ExceptionRegion {
            protected: PcRange {
                start: Pc(0),
                end: Pc(2),
            },
            catch: None,
            finally: Some(PcRange {
                start: Pc(2),
                end: Pc(6),
            }),
        },
        ExceptionRegion {
            protected: PcRange {
                start: Pc(2),
                end: Pc(4),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(4),
                    end: Pc(5),
                },
                exception: Reg(1),
            }),
            finally: None,
        },
    ];
    let program = verify(p.clone(), limits()).unwrap();
    assert_eq!(
        program
            .cleanup_handler(FunctionId(0), Pc(3), CleanupDestination::Leave(Pc(5)), None)
            .unwrap(),
        None,
        "an inner Leave preserves the already active outer finally"
    );
    p.functions[0].code[3].operands[0] = 6;
    bad(p, ErrorKind::ControlFlow);
}
#[test]
fn protected_and_handler_blocks_cannot_have_different_lexical_parents() {
    let mut p = fixtures::exception_regions();
    let f = &mut p.functions[0];
    f.source_map.clear();
    f.code = vec![
        Instruction::new(Opcode::Jump, 2, 0, 0),
        Instruction::new(Opcode::Throw, 0, 0, 0),
        Instruction::new(Opcode::Leave, 4, 0, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
        Instruction::new(Opcode::LoadConst, 0, 0, 0),
        Instruction::new(Opcode::Throw, 0, 0, 0),
    ];
    f.regions = vec![
        ExceptionRegion {
            protected: PcRange {
                start: Pc(0),
                end: Pc(3),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(3),
                    end: Pc(4),
                },
                exception: Reg(1),
            }),
            finally: None,
        },
        ExceptionRegion {
            protected: PcRange {
                start: Pc(4),
                end: Pc(6),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(1),
                    end: Pc(2),
                },
                exception: Reg(1),
            }),
            finally: None,
        },
    ];
    bad(p, ErrorKind::Region);
}

#[test]
fn leave_cleanup_preserves_enclosing_catch_and_validates_destination() {
    let p = verify(cleanups_nested_in_catch(), limits()).unwrap();
    for (source, destination, region) in [(5, 9, 2), (9, 12, 1), (12, 16, 0)] {
        let exit = CleanupDestination::Leave(pc(&p, destination));
        assert_eq!(
            p.cleanup_handler(FunctionId(0), pc(&p, source), exit, None)
                .unwrap()
                .unwrap()
                .region,
            RegionId(region)
        );
        assert_eq!(
            p.cleanup_handler(FunctionId(0), pc(&p, source), exit, Some(RegionId(region)))
                .unwrap(),
            None
        );
    }
    assert_eq!(
        p.cleanup_handler(
            FunctionId(0),
            pc(&p, 12),
            CleanupDestination::Leave(pc(&p, 17)),
            None
        )
        .unwrap_err()
        .kind,
        ErrorKind::Index
    );
    assert_eq!(
        p.cleanup_handler(FunctionId(0), pc(&p, 17), CleanupDestination::Return, None)
            .unwrap_err()
            .kind,
        ErrorKind::Index
    );
    assert_eq!(
        p.cleanup_handler(FunctionId(1), pc(&p, 4), CleanupDestination::Return, None)
            .unwrap_err()
            .kind,
        ErrorKind::Index
    );
}
