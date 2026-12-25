//! Intern function-local operand metadata in source order.
use super::{Error, budget::Budget};
use aside_vm::bytecode as bc;
use hashbrown::HashTable;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

pub(super) fn intern(package: &mut bc::BytecodePackage, b: &mut Budget) -> Result<(), Box<Error>> {
    let mut remap = Vec::new();
    let hasher = BuildHasherDefault::<DefaultHasher>::default();
    for function in &mut package.functions {
        let count = function.descriptors.len();
        if count < 2 {
            continue;
        }
        remap.clear();
        b.reserve(&mut remap, count)?;
        let mut table = HashTable::<bc::DescriptorId>::with_capacity(count);
        b.capacity(table.allocation_size())?;
        b.work(count as u64)?;
        let descriptors = &mut function.descriptors;
        let mut next = 0;
        for i in 0..count {
            let item = &descriptors[i];
            let id = bc::DescriptorId(next as u32);
            use bc::Descriptor::*;
            let (len, bytes) = match item {
                Call(call) | Spawn { call, .. } => (
                    call.names.len(),
                    call.names.capacity() * size_of::<bc::NamedArg>(),
                ),
                Dict(v) => (v.len(), v.capacity() * size_of::<[bc::Reg; 2]>()),
                DictSources(v) => (v.len(), v.capacity() * size_of::<bc::DictSource>()),
                Global { .. }
                | Sequence(..)
                | Super { .. }
                | Property { .. }
                | NumericProperty { .. } => (0, 0),
                _ => {
                    remap.push(id);
                    descriptors.swap(i, next);
                    next += 1;
                    continue;
                }
            };
            b.work(len as u64)?;
            let hash = hasher.hash_one(item);
            if let Some(&first) = table.find(hash, |id| &descriptors[id.index()] == item) {
                b.release_bytes(bytes);
                remap.push(first);
                continue;
            }
            descriptors.swap(i, next);
            next += 1;
            table.insert_unique(hash, id, |id| hasher.hash_one(&descriptors[id.index()]));
            remap.push(id);
        }
        b.release_bytes(table.allocation_size());
        if next == count {
            continue;
        }
        let old = descriptors.capacity();
        descriptors.truncate(next);
        descriptors.shrink_to_fit();
        b.release_bytes((old - descriptors.capacity()) * size_of::<bc::Descriptor>());
        b.work(function.code.len() as u64)?;
        for instruction in &mut function.code {
            let spec = bc::instruction_spec(instruction.opcode).expect("emitted opcode");
            for (kind, operand) in spec.operands.into_iter().zip(&mut instruction.operands) {
                if matches!(kind, bc::OperandKind::Descriptor(_)) {
                    *operand = remap[*operand as usize].0;
                }
            }
        }
    }
    b.release(remap);
    Ok(())
}
