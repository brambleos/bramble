const PT_NOTE: u32 = 4;
const NAME: &[u8] = b"Bramble\0";
const NT_BRAMBLE_JIT: u32 = 1;

fn word(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn notes(d: &[u8]) -> bool {
    let mut at = 0;
    while at + 12 <= d.len() {
        let (Some(namesz), Some(descsz), Some(kind)) = (word(d, at), word(d, at + 4), word(d, at + 8)) else { return false };
        let name = at + 12;
        let desc = name + (namesz as usize).next_multiple_of(4);
        let next = desc + (descsz as usize).next_multiple_of(4);
        if next > d.len() {
            return false;
        }
        if kind == NT_BRAMBLE_JIT && d.get(name..name + namesz as usize) == Some(NAME) && descsz >= 4 && word(d, desc).is_some_and(|v| v & 1 != 0) {
            return true;
        }
        at = next;
    }
    false
}

pub fn wants_jit(file: &crate::app::Program, headers: impl Iterator<Item = (u32, u64, u64)>) -> bool {
    headers.filter(|&(kind, ..)| kind == PT_NOTE).any(|(_, offset, size)| {
        let Some(end) = offset.checked_add(size) else { return false };
        file.get(offset as usize..end as usize).is_some_and(notes)
    })
}
