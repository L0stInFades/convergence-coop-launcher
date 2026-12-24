//! Just enough ZIP to write an archive that Explorer and everything else can
//! open, and to prove that it holds what it should.

use std::{io, ops::Range};

use crc32fast::Hasher;
use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    deflate::compress_to_vec,
    inflate::stream::{InflateState, inflate},
};
use windows::Win32::Foundation::SYSTEMTIME;

const LOCAL: u32 = 0x0403_4B50;
const CENTRAL: u32 = 0x0201_4B50;
const END: u32 = 0x0605_4B50;
/// Version 2.0: folders and deflate.
const VERSION: u16 = 20;
/// Names are in UTF-8.
const UTF8: u16 = 1 << 11;
const DEFLATE: u16 = 8;
const CENTRAL_LENGTH: usize = 46;
const END_LENGTH: usize = 22;

/// A file on its way into an archive.
pub struct Entry {
    pub name: String,
    pub size: u32,
    crc: u32,
    /// In DOS format, two seconds fine.
    time: [u16; 2],
    packed: Vec<u8>,
}

impl Entry {
    /// `time` is local, as archives have it.
    pub fn new(name: String, content: &[u8], time: SYSTEMTIME) -> io::Result<Self> {
        // From here on the pace drops much faster than the size.
        const LEVEL: u8 = 2;
        let clock = time.wHour << 11 | time.wMinute << 5 | (time.wSecond / 2);
        let date = time.wYear.saturating_sub(1980) << 9 | time.wMonth << 5 | time.wDay;
        Ok(Self {
            name,
            size: small(content.len())?,
            crc: crc32fast::hash(content),
            time: [clock, date],
            packed: compress_to_vec(content, LEVEL),
        })
    }

    /// The fields that both headers have in common.
    fn describe(&self, out: &mut Vec<u8>) -> io::Result<()> {
        for field in [VERSION, UTF8, DEFLATE, self.time[0], self.time[1]] {
            out.extend(field.to_le_bytes());
        }
        for field in [self.crc, small(self.packed.len())?, self.size, self.name.len() as u32] {
            // The length of the name, and no extra field after it.
            out.extend(field.to_le_bytes());
        }
        Ok(())
    }
}

/// Sizes and offsets have 32 bits. A save has 25.
fn small(length: usize) -> io::Result<u32> {
    u32::try_from(length).map_err(|_| io::ErrorKind::FileTooLarge.into())
}

pub fn bind(entries: &[Entry]) -> io::Result<Vec<u8>> {
    let room = entries.iter().map(|entry| entry.packed.len() + 2 * entry.name.len() + 100).sum::<usize>();
    let mut out = Vec::with_capacity(room + END_LENGTH);
    let mut index = Vec::new();
    for entry in entries {
        index.extend(CENTRAL.to_le_bytes());
        index.extend(VERSION.to_le_bytes());
        entry.describe(&mut index)?;
        // No comment, first disk, and plain file attributes.
        index.extend([0; 6]);
        index.extend(0x20u32.to_le_bytes());
        index.extend(small(out.len())?.to_le_bytes());
        index.extend(entry.name.as_bytes());

        out.extend(LOCAL.to_le_bytes());
        entry.describe(&mut out)?;
        out.extend(entry.name.as_bytes());
        out.extend(&entry.packed);
    }
    let (start, length, count) = (small(out.len())?, small(index.len())?, entries.len() as u16);
    out.extend(index);
    out.extend(END.to_le_bytes());
    out.extend([0, 0, count, count].map(u16::to_le_bytes).as_flattened());
    out.extend([length, start].map(u32::to_le_bytes).as_flattened());
    out.extend([0; 2]);
    Ok(out)
}

/// Unpacks one entry the way any other program would, going by what `archive`
/// says, and compares the result with what was meant to go in.
pub fn holds(archive: &[u8], number: usize, entry: &Entry) -> bool {
    locate(archive, number, &entry.name).is_some_and(|packed| {
        unpack(&archive[packed]).is_some_and(|(size, crc)| (size, crc) == (entry.size as u64, entry.crc))
    })
}

/// Where the packed content of an entry lies, provided it goes by this name.
fn locate(archive: &[u8], number: usize, name: &str) -> Option<Range<usize>> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(archive.get(at..at + 2)?.try_into().ok()?) as usize);
    let u32_at = |at: usize| Some(u32::from_le_bytes(archive.get(at..at + 4)?.try_into().ok()?));
    let named = |at: usize, length: usize| archive.get(at..at + length) == Some(name.as_bytes());

    let end = archive.len().checked_sub(END_LENGTH)?;
    if u32_at(end)? != END || number >= u16_at(end + 10)? {
        return None;
    }
    let mut at = u32_at(end + 16)? as usize;
    for _ in 0..number {
        at += CENTRAL_LENGTH + u16_at(at + 28)?;
    }
    if u32_at(at)? != CENTRAL || !named(at + CENTRAL_LENGTH, u16_at(at + 28)?) {
        return None;
    }
    let (length, local) = (u32_at(at + 20)? as usize, u32_at(at + 42)? as usize);
    let (letters, extra) = (u16_at(local + 26)?, u16_at(local + 28)?);
    if u32_at(local)? != LOCAL || !named(local + 30, letters) {
        return None;
    }
    let start = local + 30 + letters + extra;
    (start + length <= end).then_some(start..start + length)
}

/// Size and checksum of the content, without ever holding all of it.
fn unpack(mut packed: &[u8]) -> Option<(u64, u32)> {
    let mut state = InflateState::new_boxed(DataFormat::Raw);
    let (mut window, mut crc, mut size) = (vec![0; 1 << 16], Hasher::new(), 0);
    loop {
        let step = inflate(&mut state, packed, &mut window, MZFlush::None);
        packed = &packed[step.bytes_consumed..];
        crc.update(&window[..step.bytes_written]);
        size += step.bytes_written as u64;
        match step.status {
            Ok(MZStatus::StreamEnd) => return packed.is_empty().then(|| (size, crc.finalize())),
            Ok(_) if step.bytes_consumed + step.bytes_written > 0 => {}
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_damaged_byte_of_the_content_is_noticed() {
        let noise: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let time = SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 25, ..Default::default() };
        let entries = [("7/ER0000.sl2", &noise[..]), ("说明.txt", b""), ("7/zeros", &[0; 300_000])]
            .map(|(name, content)| Entry::new(name.into(), content, time).unwrap());
        let mut archive = bind(&entries).unwrap();
        let whole = |archive: &[u8]| entries.iter().enumerate().all(|(i, entry)| holds(archive, i, entry));
        assert!(whole(&archive));
        assert!(!holds(&archive, 1, &entries[0]), "right content, wrong place");
        assert!(!holds(&archive, 3, &entries[0]), "there is no fourth");
        assert!(!whole(&archive[..archive.len() - 1]));

        let content = locate(&archive, 0, &entries[0].name).unwrap();
        for at in content.step_by(997) {
            archive[at] ^= 4;
            assert!(!whole(&archive), "byte {at}");
            archive[at] ^= 4;
        }
        assert!(whole(&archive));
    }
}
