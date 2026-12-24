//! How each Chinese character is read. Built by `table/make.py`.

static BIN: &[u8] = include_bytes!("table.bin");

const FIRST: u32 = u16::from_le_bytes([BIN_[0], BIN_[1]]) as u32;
const LAST: u32 = u16::from_le_bytes([BIN_[2], BIN_[3]]) as u32;
const SYLLABLES: usize = u16::from_le_bytes([BIN_[4], BIN_[5]]) as usize;
/// Ways of reading: one per distinct list of syllables
pub const WAYS: usize = u16::from_le_bytes([BIN_[6], BIN_[7]]) as usize;
const BIN_: &[u8] = include_bytes!("table.bin");

const NAMES: usize = 8;
const LISTS: usize = NAMES + SYLLABLES * 6;
const CHARS: usize = LISTS + WAYS * 15;

fn u16_at(i: usize) -> u16 {
    u16::from_le_bytes([BIN[i], BIN[i + 1]])
}

fn row(c: u16) -> Option<usize> {
    let c = u32::from(c);
    (FIRST..=LAST)
        .contains(&c)
        .then(|| CHARS + (c - FIRST) as usize * 5)
}

/// The simplified form, or the character itself.
pub fn simple(c: u16) -> u16 {
    row(c).map_or(c, u16_at)
}

/// Which way it is read; `None` for anything but a Chinese character with a known reading.
pub fn way(c: u16) -> Option<usize> {
    let w = u16_at(row(c)? + 2);
    (w != u16::MAX).then_some(w as usize)
}

/// The class of a character, 48 and up; 47 for one nobody reads.
pub fn class(c: u16) -> Option<u8> {
    row(c).map(|r| BIN[r + 4])
}

/// The syllables of one way of reading, the commonest first.
pub fn syllables(way: usize) -> impl Iterator<Item = &'static str> {
    let at = LISTS + way * 15;
    (0..BIN[at] as usize).map(move |i| syllable(u16_at(at + 1 + i * 2) as usize))
}

fn syllable(i: usize) -> &'static str {
    let at = NAMES + i * 6;
    std::str::from_utf8(&BIN[at..at + 6])
        .unwrap_or("")
        .trim_end()
}

pub fn chars() -> impl Iterator<Item = u16> {
    FIRST as u16..=LAST as u16
}
