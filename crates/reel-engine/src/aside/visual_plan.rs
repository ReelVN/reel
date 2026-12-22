//! Compact build-time image lookahead hints for suspended calls and page factories.
use super::{
    dialogue::SpeechCommand,
    dispatch::{Kind, story_call},
};
use arrayvec::ArrayVec;
use aside_vm::{
    bytecode::{self as bc, InstructionSequence, Opcode},
    executor::HostCallSite,
};
use smallvec::SmallVec;
use std::collections::{BTreeSet, HashMap};

pub(super) const IMAGE_LIMIT: usize = 8;
const RESUME_LOOKUP_LIMIT: usize = 16;

const HEADER_BYTES: usize = 4;
const RECORD_BYTES: usize = 12;
const ID_BYTES: usize = 4;
const PATH_LIMIT: usize = 1024;
const COUNT_MASK: u32 = 0xF;
const START_SHIFT: u32 = 4;
const SITE_INSTRUCTION_LIMIT: usize = 256;
const SITE_DIALOGUE_LIMIT: usize = 2;
const MAX_NESTING: usize = 2;
const BUILD_WORK: usize = 4_000_000;
/// A word offset cannot reach this value in verified bytecode.
const PAGE_ENTRY: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Record {
    site: (u32, u32),
    start: u32,
    count: u32,
}

#[derive(Default)]
struct PlanBuilder {
    records: Vec<Record>,
    ids: Vec<u32>,
    groups: HashMap<ArrayVec<u32, IMAGE_LIMIT>, u32>,
}

impl PlanBuilder {
    fn push(
        &mut self,
        site: (u32, u32),
        group: ArrayVec<u32, IMAGE_LIMIT>,
        byte_limit: usize,
    ) -> bool {
        let count = group.len();
        let existing = self.groups.get(&group).copied();
        let new_ids = if existing.is_none() { count } else { 0 };
        let size = HEADER_BYTES
            + (self.records.len() + 1) * RECORD_BYTES
            + (self.ids.len() + new_ids) * ID_BYTES;
        if size > byte_limit || self.ids.len() > (u32::MAX >> START_SHIFT) as usize {
            return false;
        }
        let start = existing.unwrap_or_else(|| {
            let start = self.ids.len() as u32;
            self.ids.extend(group.iter().copied());
            self.groups.insert(group, start);
            start
        });
        self.records.push(Record {
            site,
            start,
            count: count as u32,
        });
        true
    }

    fn finish(mut self) -> Option<VisualPlan> {
        if self.ids.is_empty() {
            return None;
        }
        if !self.records.is_sorted_by_key(|record| record.site) {
            self.records.sort_unstable_by_key(|record| record.site);
        }
        let ids_start = HEADER_BYTES + self.records.len() * RECORD_BYTES;
        let mut bytes = Vec::with_capacity(ids_start + self.ids.len() * ID_BYTES);
        append_id(&mut bytes, self.records.len() as u32);
        for record in self.records {
            let group = (record.start << START_SHIFT) | record.count;
            for word in [record.site.0, record.site.1, group] {
                append_id(&mut bytes, word);
            }
        }
        for id in self.ids {
            append_id(&mut bytes, id);
        }
        Some(VisualPlan {
            bytes: bytes.into_boxed_slice(),
            ids_start,
        })
    }
}

/// Bounded lookahead hints for a verified bytecode program.
/// Hints may schedule low-priority preloads without affecting execution.
#[derive(Debug)]
pub struct VisualPlan {
    bytes: Box<[u8]>,
    ids_start: usize,
}

impl VisualPlan {
    /// Collect image-like string constants near resumable story waits and page factories.
    pub fn compile(program: &bc::VerifiedProgram, byte_limit: usize) -> Option<Self> {
        Self::compile_with_filter(program, byte_limit, |_| true)
    }

    /// Compile lookahead hints for image-like paths accepted by the supplied predicate.
    pub fn compile_with_filter(
        program: &bc::VerifiedProgram,
        byte_limit: usize,
        is_image: impl Fn(&str) -> bool,
    ) -> Option<Self> {
        let mut plan = PlanBuilder::default();
        let mut budget = BUILD_WORK;
        let transition = transition_site(program);
        let globals = static_globals(program, &mut budget);
        'functions: for (function_index, function) in program.package().functions.iter().enumerate()
        {
            if function.kind != bc::FunctionKind::Plain || function.context != bc::Context::Ordinary
            {
                continue;
            }
            for (range, instruction) in function.code.ranged_iter().flatten() {
                let Some(remaining) = budget.checked_sub(1) else {
                    break 'functions;
                };
                budget = remaining;
                if !may_resume_here(program, function, instruction) {
                    continue;
                }
                let mut scan = Scanner {
                    program,
                    is_image: &is_image,
                    transition,
                    globals: &globals,
                    remaining: budget.min(SITE_INSTRUCTION_LIMIT),
                    dialogue: SITE_DIALOGUE_LIMIT,
                    paths: ArrayVec::new(),
                };
                let before = scan.remaining;
                let returned = scan.walk(function, range.end, 0);
                budget = budget.saturating_sub(before - scan.remaining);
                if scan.paths.is_empty() && !returned {
                    continue;
                }
                if !plan.push(
                    (function_index as u32, range.start as u32),
                    scan.paths.into_iter().map(|id| id.0).collect(),
                    byte_limit,
                ) {
                    break 'functions;
                }
            }
        }
        let factories = page_factories(program, &globals, &mut budget);
        for factory in factories {
            let function = &program.package().functions[factory.index()];
            let mut scan = Scanner {
                program,
                is_image: &is_image,
                transition,
                globals: &globals,
                remaining: budget.min(SITE_INSTRUCTION_LIMIT),
                dialogue: 0,
                paths: ArrayVec::new(),
            };
            let before = scan.remaining;
            scan.walk(function, 0, 0);
            budget = budget.saturating_sub(before - scan.remaining);
            if !scan.paths.is_empty()
                && !plan.push(
                    (factory.0, PAGE_ENTRY),
                    scan.paths.into_iter().map(|id| id.0).collect(),
                    byte_limit,
                )
            {
                break;
            }
        }
        plan.finish()
    }

    /// The compact representation stored in the code package.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Validate ordered call positions and constant references before runtime lookup.
    pub fn decode(bytes: Box<[u8]>, program: &bc::VerifiedProgram) -> Option<Self> {
        let count = read_id(bytes.get(..HEADER_BYTES)?) as usize;
        let ids_start = count.checked_mul(RECORD_BYTES)?.checked_add(HEADER_BYTES)?;
        let ids = bytes.get(ids_start..)?;
        if count == 0 || !ids.len().is_multiple_of(ID_BYTES) {
            return None;
        }
        for id in ids.as_chunks::<ID_BYTES>().0 {
            const_path(program, bc::ConstId(u32::from_le_bytes(*id)))?;
        }
        let plan = Self { bytes, ids_start };
        let mut previous = None;
        for bytes in plan.records() {
            let record = read_record(bytes);
            let (function, pc) = record.site;
            let function = program.package().functions.get(function as usize)?;
            let valid_site = if pc == PAGE_ENTRY {
                record.count != 0 && is_page_factory(program, function)
            } else {
                (pc as usize) < function.code.end_pc() && function.code.is_boundary(pc as usize)
            };
            if previous.is_some_and(|previous| record.site <= previous)
                || !valid_site
                || record.count as usize > IMAGE_LIMIT
                || record.start.checked_add(record.count)? as usize > plan.id_count()
            {
                return None;
            }
            previous = Some(record.site);
        }
        Some(plan)
    }

    pub(super) fn next_images<'p>(
        &self,
        program: &'p bc::VerifiedProgram,
        sites: impl Iterator<Item = HostCallSite>,
    ) -> Option<ArrayVec<&'p str, IMAGE_LIMIT>> {
        for site in sites.take(RESUME_LOOKUP_LIMIT) {
            let record = self.record((site.code.function.0, site.pc.0))?;
            if record.count != 0 {
                return self.paths(program, record);
            }
        }
        None
    }

    pub(super) fn page_images<'p>(
        &self,
        program: &'p bc::VerifiedProgram,
        factory: bc::FunctionId,
    ) -> Option<ArrayVec<&'p str, IMAGE_LIMIT>> {
        self.paths(program, self.record((factory.0, PAGE_ENTRY))?)
    }

    fn record(&self, key: (u32, u32)) -> Option<Record> {
        let records = self.records();
        let index = records
            .binary_search_by_key(&key, |bytes| (read_id(&bytes[..4]), read_id(&bytes[4..8])))
            .ok()?;
        Some(read_record(&records[index]))
    }

    fn paths<'p>(
        &self,
        program: &'p bc::VerifiedProgram,
        record: Record,
    ) -> Option<ArrayVec<&'p str, IMAGE_LIMIT>> {
        (record.start..record.start + record.count)
            .map(|id| const_path(program, self.image_id(id as usize)))
            .collect()
    }

    fn records(&self) -> &[[u8; RECORD_BYTES]] {
        self.bytes[HEADER_BYTES..self.ids_start].as_chunks().0
    }

    fn id_count(&self) -> usize {
        (self.bytes.len() - self.ids_start) / ID_BYTES
    }

    fn image_id(&self, index: usize) -> bc::ConstId {
        let offset = self.ids_start + index * ID_BYTES;
        bc::ConstId(read_id(&self.bytes[offset..][..ID_BYTES]))
    }
}

struct Scanner<'a, 'p, F> {
    program: &'p bc::VerifiedProgram,
    is_image: &'a F,
    transition: Option<(bc::NativeId, bc::SymbolId)>,
    globals: &'a HashMap<(u32, u32), bc::FunctionId>,
    remaining: usize,
    dialogue: usize,
    paths: ArrayVec<bc::ConstId, IMAGE_LIMIT>,
}

impl<F: Fn(&str) -> bool> Scanner<'_, '_, F> {
    /// Returns `true` when the walk reaches an ordinary `Return` without hitting an input boundary.
    fn walk(&mut self, function: &bc::RuntimeFunction, mut pc: usize, nesting: usize) -> bool {
        if function.kind != bc::FunctionKind::Plain || nesting > MAX_NESTING {
            return false;
        }
        let mut closures = SmallVec::<[(u32, bc::FunctionId); 8]>::new();
        loop {
            let Some(remaining) = self.remaining.checked_sub(1) else {
                return false;
            };
            self.remaining = remaining;
            let Ok(Some(instruction)) = function.code.instruction(pc) else {
                return false;
            };
            let Ok(Some(next)) = function.code.next_pc(pc) else {
                return false;
            };
            let Some(spec) = bc::instruction_spec(instruction.opcode) else {
                return false;
            };
            let [a, b, c] = instruction.operands;
            match spec.opcode {
                Opcode::LoadConst => {
                    let id = bc::ConstId(b);
                    if const_path(self.program, id)
                        .is_some_and(|path| looks_like_image_path(path) && (self.is_image)(path))
                        && !self.paths.contains(&id)
                        && self.paths.try_push(id).is_err()
                    {
                        return false;
                    }
                }
                Opcode::MakeClosure => {
                    if let bc::Descriptor::Closure {
                        function: target, ..
                    } = &function.descriptors[b as usize]
                    {
                        set_closure(&mut closures, a, *target);
                    }
                }
                Opcode::GlobalRead => {
                    if let bc::Descriptor::Global { module, global } =
                        &function.descriptors[b as usize]
                        && let Some(&target) = self.globals.get(&(module.0, global.0))
                    {
                        set_closure(&mut closures, a, target);
                    }
                }
                Opcode::Move => {
                    if let Some(target) = find_closure(&closures, b) {
                        set_closure(&mut closures, a, target);
                    } else {
                        closures.retain(|(r, _)| *r != a);
                    }
                }
                Opcode::Jump | Opcode::Leave => {
                    closures.clear();
                    let target = a as usize;
                    if target <= pc {
                        return false;
                    }
                    pc = target;
                    continue;
                }
                Opcode::BranchBool | Opcode::BranchNull => {
                    if nesting >= MAX_NESTING {
                        return false;
                    }
                    let saved = self.dialogue;
                    let left = (b as usize > pc) && self.walk(function, b as usize, nesting + 1);
                    let left_dialogue = self.dialogue;
                    self.dialogue = saved;
                    let right = (c as usize > pc) && self.walk(function, c as usize, nesting + 1);
                    self.dialogue = self.dialogue.min(left_dialogue);
                    return left && right;
                }
                Opcode::Await => return false,
                Opcode::Call | Opcode::CallNoWait => {
                    let bc::Descriptor::Call(call) = &function.descriptors[b as usize] else {
                        return false;
                    };
                    if !self.visit_call(call, &closures, nesting) {
                        return false;
                    }
                }
                Opcode::Return => return true,
                _ => {}
            }
            pc = next;
        }
    }

    fn visit_call(
        &mut self,
        call: &bc::CallDesc,
        closures: &[(u32, bc::FunctionId)],
        nesting: usize,
    ) -> bool {
        let function = match call.target {
            bc::CallTarget::Native(id) => return self.visit_native(id, call, closures, nesting),
            bc::CallTarget::Function(id) => id,
            bc::CallTarget::Register(reg) => {
                let Some(id) = find_closure(closures, reg.0) else {
                    return false;
                };
                id
            }
        };
        let callee = &self.program.package().functions[function.index()];
        match callee.kind {
            bc::FunctionKind::Native(id) => self.visit_native(id, call, closures, nesting),
            bc::FunctionKind::Plain if nesting < MAX_NESTING => self.walk(callee, 0, nesting + 1),
            _ => false,
        }
    }

    fn visit_native(
        &mut self,
        native: bc::NativeId,
        call: &bc::CallDesc,
        closures: &[(u32, bc::FunctionId)],
        nesting: usize,
    ) -> bool {
        let package = self.program.package();
        let declaration = &package.natives[native.index()];
        let symbol = package.symbols[declaration.symbol.index()].as_str();
        if let Some((transition_id, change_name)) = self.transition
            && native == transition_id
        {
            if let Some(callback) = transition_callback(call, closures, change_name)
                && nesting < MAX_NESTING
            {
                let callee = &package.functions[callback.index()];
                self.walk(callee, 0, nesting + 1);
            }
            return false;
        }
        match story_call(symbol) {
            Some(Kind::Choose | Kind::GameStart | Kind::GameExit) => false,
            Some(
                Kind::Narrator
                | Kind::Say
                | Kind::CharacterSpeak
                | Kind::Speech(SpeechCommand::Append | SpeechCommand::Wait | SpeechCommand::Revealed),
            ) => {
                let Some(remaining) = self.dialogue.checked_sub(1) else {
                    return false;
                };
                self.dialogue = remaining;
                true
            }
            _ => {
                package.signatures[declaration.signature.index()].effects.0 & bc::Effects::WAIT == 0
            }
        }
    }
}

fn set_closure(closures: &mut SmallVec<[(u32, bc::FunctionId); 8]>, reg: u32, id: bc::FunctionId) {
    if let Some((_, existing)) = closures.iter_mut().find(|(r, _)| *r == reg) {
        *existing = id;
    } else if closures.len() < 8 {
        closures.push((reg, id));
    }
}

fn find_closure(closures: &[(u32, bc::FunctionId)], reg: u32) -> Option<bc::FunctionId> {
    closures
        .iter()
        .find_map(|&(r, id)| (r == reg).then_some(id))
}

fn transition_site(program: &bc::VerifiedProgram) -> Option<(bc::NativeId, bc::SymbolId)> {
    let package = program.package();
    let id = package.natives.iter().position(|native| {
        matches!(
            story_call(&package.symbols[native.symbol.index()]),
            Some(Kind::Transition)
        )
    })?;
    let name = package.signatures[package.natives[id].signature.index()]
        .parameters
        .iter()
        .find(|parameter| package.symbols[parameter.name.index()] == "change")?
        .name;
    Some((bc::NativeId(id as u32), name))
}

fn transition_callback(
    call: &bc::CallDesc,
    closures: &[(u32, bc::FunctionId)],
    change_name: bc::SymbolId,
) -> Option<bc::FunctionId> {
    let bc::Arguments::Window(window) = call.arguments else {
        return None;
    };
    let arg = call.names.iter().find(|arg| arg.name == change_name)?;
    find_closure(closures, window.start.0 + arg.offset)
}

fn const_path(program: &bc::VerifiedProgram, id: bc::ConstId) -> Option<&str> {
    let candidate = program.package().constants.get(id.index())?;
    let length = match candidate {
        bc::Const::Utf8(text) => text.len(),
        bc::Const::Text { len, .. } => *len as usize,
        _ => return None,
    };
    if !(1..=PATH_LIMIT).contains(&length) {
        return None;
    }
    std::str::from_utf8(program.constant_bytes(id)?).ok()
}

pub(super) fn looks_like_image_path(path: &str) -> bool {
    if path.is_empty() || path.len() > PATH_LIMIT || path.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let Some((_, ext)) = path.rsplit_once('.') else {
        return false;
    };
    ["png", "jpg", "jpeg", "webp", "qoi", "rtex", "ratl", "rtile"]
        .into_iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

fn is_page_factory(program: &bc::VerifiedProgram, function: &bc::RuntimeFunction) -> bool {
    let signature = &program.package().signatures[function.signature.index()];
    function.kind == bc::FunctionKind::Plain
        && signature.parameters.is_empty()
        && signature.rest.is_none()
}

/// Map immutable module globals initialized to static functions/closures.
fn static_globals(
    program: &bc::VerifiedProgram,
    budget: &mut usize,
) -> HashMap<(u32, u32), bc::FunctionId> {
    let package = program.package();
    let mut globals = HashMap::new();
    for (module_index, module) in package.modules.iter().enumerate() {
        for (global_index, global) in module.globals.iter().enumerate() {
            if !global.mutable
                && let Some(target) = global.linked_function
            {
                globals.insert((module_index as u32, global_index as u32), target);
            }
        }
    }
    for function in &package.functions {
        if function.kind != bc::FunctionKind::Plain || function.context != bc::Context::Init {
            continue;
        }
        let mut closures = SmallVec::<[(u32, bc::FunctionId); 8]>::new();
        for instruction in function.code.iter().flatten() {
            let Some(remaining) = budget.checked_sub(1) else {
                return globals;
            };
            *budget = remaining;
            let [a, b, _] = instruction.operands;
            match bc::instruction_spec(instruction.opcode).map(|spec| spec.opcode) {
                Some(Opcode::MakeClosure) => {
                    if let bc::Descriptor::Closure {
                        function: target, ..
                    } = &function.descriptors[b as usize]
                    {
                        set_closure(&mut closures, a, *target);
                    }
                }
                Some(Opcode::Move) => {
                    if let Some(target) = find_closure(&closures, b) {
                        set_closure(&mut closures, a, target);
                    } else {
                        closures.retain(|(r, _)| *r != a);
                    }
                }
                Some(Opcode::GlobalInit) => {
                    if let bc::Descriptor::Global { module, global } =
                        &function.descriptors[b as usize]
                        && !package.modules[module.index()].globals[global.index()].mutable
                        && let Some(target) = find_closure(&closures, a)
                    {
                        globals.insert((module.0, global.0), target);
                    }
                }
                _ => {}
            }
        }
    }
    globals
}

/// Find page-factory functions passed to `reel::page_stack` without executing scripts.
fn page_factories(
    program: &bc::VerifiedProgram,
    globals: &HashMap<(u32, u32), bc::FunctionId>,
    budget: &mut usize,
) -> BTreeSet<bc::FunctionId> {
    let package = program.package();
    let mut factories = BTreeSet::new();
    let Some(index) = package
        .natives
        .iter()
        .position(|native| package.symbols[native.symbol.index()] == "reel::page_stack")
    else {
        return factories;
    };
    let page_stack = bc::NativeId(index as u32);
    for function in &package.functions {
        let Some(remaining) = budget.checked_sub(function.descriptors.len().max(1)) else {
            break;
        };
        *budget = remaining;
        if !function.descriptors.iter().any(|descriptor| {
            let bc::Descriptor::Call(call) = descriptor else {
                return false;
            };
            match call.target {
                bc::CallTarget::Native(id) => id == page_stack,
                bc::CallTarget::Function(id) => {
                    package.functions[id.index()].kind == bc::FunctionKind::Native(page_stack)
                }
                bc::CallTarget::Register(_) => false,
            }
        }) {
            continue;
        }
        for descriptor in &function.descriptors {
            let target = match *descriptor {
                bc::Descriptor::Closure { function, .. } => Some(function),
                bc::Descriptor::Global { module, global } => {
                    globals.get(&(module.0, global.0)).copied()
                }
                _ => None,
            };
            let Some(factory) = target else {
                continue;
            };
            if is_page_factory(program, &package.functions[factory.index()]) {
                factories.insert(factory);
            }
        }
    }
    factories
}

fn read_record(bytes: &[u8; RECORD_BYTES]) -> Record {
    let function = read_id(&bytes[0..4]);
    let pc = read_id(&bytes[4..8]);
    let group = read_id(&bytes[8..12]);
    Record {
        site: (function, pc),
        start: group >> START_SHIFT,
        count: group & COUNT_MASK,
    }
}

fn may_resume_here(
    program: &bc::VerifiedProgram,
    function: &bc::RuntimeFunction,
    instruction: bc::Instruction,
) -> bool {
    match bc::instruction_spec(instruction.opcode).map(|spec| spec.opcode) {
        Some(Opcode::Await) => true,
        Some(Opcode::Call) => {
            let bc::Descriptor::Call(call) =
                &function.descriptors[instruction.operands[1] as usize]
            else {
                return false;
            };
            let package = program.package();
            let signature = match call.target {
                bc::CallTarget::Native(id) => package.natives[id.index()].signature,
                bc::CallTarget::Function(id) => package.functions[id.index()].signature,
                bc::CallTarget::Register(_) => return true,
            };
            package.signatures[signature.index()].effects.0 & bc::Effects::WAIT != 0
        }
        _ => false,
    }
}

fn read_id(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().unwrap())
}

fn append_id(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aside::source;

    fn compile_program(code: &str) -> bc::VerifiedProgram {
        source::compile_story(code, "test", 1, "main")
            .unwrap()
            .program
    }

    fn call_sites(program: &bc::VerifiedProgram, name: &str) -> Vec<HostCallSite> {
        let mut sites = Vec::new();
        for (function_index, function) in program.package().functions.iter().enumerate() {
            for (range, instruction) in function.code.ranged_iter().flatten() {
                if let Some(spec) = bc::instruction_spec(instruction.opcode)
                    && spec.opcode == Opcode::Call
                    && let bc::Descriptor::Call(call) =
                        &function.descriptors[instruction.operands[1] as usize]
                {
                    let matches = match call.target {
                        bc::CallTarget::Native(id) => program.package().symbols
                            [program.package().natives[id.index()].symbol.index()]
                        .contains(name),
                        bc::CallTarget::Function(id) => {
                            program.package().symbols
                                [program.package().functions[id.index()].name.index()]
                                == name
                        }
                        bc::CallTarget::Register(_) => false,
                    };
                    if matches {
                        sites.push(HostCallSite {
                            code: aside_vm::executor::CodeRef {
                                function: bc::FunctionId(function_index as u32),
                                version: 1,
                            },
                            pc: bc::Pc(range.start as u32),
                        });
                    }
                }
            }
        }
        sites
    }

    #[test]
    fn literal_lookahead_covers_images_wrappers_updates_try_and_transitions() {
        let program = compile_program(
            r#"
            fn show_scene(bg) {
                let pic = image(bg);
                stage.replace(pic);
                pic.source = "ch/mio.png";
            }
            fn main() {
                narrator("one");
                try {
                    show_scene("bg/park.png");
                } finally {
                    let _ = 1;
                }
                narrator("two");
                stage.transition(duration: 0.2, change: || {
                    stage.replace(layered_image([
                        {source: "bg/night.webp"},
                        {source: "ch/eri.qoi"},
                    ]));
                });
            }
            "#,
        );
        let plan = VisualPlan::compile(&program, 64 * 1024).unwrap();
        let decoded = VisualPlan::decode(plan.as_bytes().into(), &program).unwrap();
        let sites = call_sites(&program, "reel::narrator");
        let first = sites[0];
        let second = sites[1];
        assert_eq!(
            decoded
                .next_images(&program, std::iter::once(first))
                .unwrap()
                .as_slice(),
            &["bg/park.png", "ch/mio.png", "bg/night.webp", "ch/eri.qoi"]
        );
        assert_eq!(
            decoded
                .next_images(&program, std::iter::once(second))
                .unwrap()
                .as_slice(),
            &["bg/night.webp", "ch/eri.qoi"]
        );
    }

    #[test]
    fn literal_lookahead_scans_branches_and_page_factories() {
        let program = compile_program(
            r#"
            fn branch(flag) {
                narrator("choose path");
                if flag {
                    stage.replace(image("a.png"));
                } else {
                    stage.replace(image("b.jpg"));
                }
            }
            fn main() {
                let pages = page_stack(value: "p1", items: [
                    {key: "p1", build: || image("page1.png")},
                ]);
                stage.replace(pages);
                branch(true);
            }
            "#,
        );
        let plan = VisualPlan::compile(&program, 64 * 1024).unwrap();
        let site = call_sites(&program, "reel::narrator")[0];
        assert_eq!(
            plan.next_images(&program, std::iter::once(site))
                .unwrap()
                .as_slice(),
            &["a.png", "b.jpg"]
        );
        let has_page = program
            .package()
            .functions
            .iter()
            .enumerate()
            .any(|(i, _)| {
                plan.page_images(&program, bc::FunctionId(i as u32))
                    .is_some_and(|imgs| imgs.as_slice() == ["page1.png"])
            });
        assert!(has_page);
    }

    #[test]
    fn decode_rejects_corrupt_plans() {
        let program =
            compile_program(r#"fn main() { narrator("a"); stage.replace(image("bg.png")); }"#);
        let plan = VisualPlan::compile(&program, 64 * 1024).unwrap();
        let mut bad = plan.as_bytes().to_vec();
        bad.pop();
        assert!(VisualPlan::decode(bad.into_boxed_slice(), &program).is_none());
    }

    #[test]
    fn cold_page_encode_decode_preserves_callees_and_page_factories() {
        let compiled = compile_program(
            r#"
            fn show_cg() {
                stage.replace(image("cold/cg.png"));
            }
            fn main() {
                let pages = page_stack(value: "p1", items: [
                    {key: "p1", build: || image("cold/page1.png")},
                ]);
                stage.replace(pages);
                narrator("wait");
                show_cg();
            }
            "#,
        );
        let bytes = bc::encode(compiled.package(), bc::Limits::default()).unwrap();
        let cold_program = bc::verify(
            bc::decode(&bytes, bc::Limits::default()).unwrap(),
            bc::Limits::default(),
        )
        .unwrap();
        let plan = VisualPlan::compile(&cold_program, 64 * 1024).unwrap();
        let site = call_sites(&cold_program, "reel::narrator")[0];
        assert_eq!(
            plan.next_images(&cold_program, std::iter::once(site))
                .unwrap()
                .as_slice(),
            &["cold/cg.png"]
        );
        let has_page = cold_program
            .package()
            .functions
            .iter()
            .enumerate()
            .any(|(i, _)| {
                plan.page_images(&cold_program, bc::FunctionId(i as u32))
                    .is_some_and(|imgs| imgs.as_slice() == ["cold/page1.png"])
            });
        assert!(has_page);
    }
}
