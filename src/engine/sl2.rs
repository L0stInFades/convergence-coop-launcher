//! The game's save file: a BND4 archive of ten character slots, a summary of
//! them, and the game rules. Mods change its extension, never its layout.
//!
//! Every entry starts with the MD5 of the rest of it. That tells a whole save
//! from one that was caught halfway through being written.

use std::ops::Range;

use md5::{Digest, Md5};

/// Every PC save starts with this archive header.
pub const MAGIC: &[u8] = b"BND4";

const CHECKSUM: usize = 16;
const SLOTS: usize = 10;

/// A character, as the game lists it when loading.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hero {
    pub name: String,
    pub level: u32,
    /// Seconds.
    pub played: u32,
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The characters in a save, provided that all of it is as the game wrote it.
pub fn read(save: &[u8]) -> Option<Vec<Hero>> {
    let entries = entries(save)?;
    let sound = |entry: &Range<usize>| {
        let (sum, content) = save[entry.clone()].split_at(CHECKSUM);
        Md5::digest(content)[..] == *sum
    };
    // The summary comes right after the slots.
    let summary = entries.get(SLOTS).cloned()?;
    if entries.iter().all(sound) { heroes(&save[summary]) } else { None }
}

fn entries(save: &[u8]) -> Option<Vec<Range<usize>>> {
    const HEADER: usize = 64;
    const RECORD: usize = 32;
    if !save.starts_with(MAGIC) {
        return None;
    }
    let count = u32_at(save, 12)? as usize;
    (0..count)
        .map(|index| {
            let record = HEADER + index * RECORD;
            // The length has 64 bits, but the offset only 32.
            let (length, start) = (u32_at(save, record + 8)? as usize, u32_at(save, record + 16)? as usize);
            let entry = start..start + length;
            (length > CHECKSUM && entry.end <= save.len()).then_some(entry)
        })
        .collect()
}

fn heroes(summary: &[u8]) -> Option<Vec<Hero>> {
    /// Before it are the account and the options, after it a block of this length.
    const LENGTH: usize = CHECKSUM + 4 + 8 + 0x140 + 4;
    const PROFILE: usize = 0x24C;
    /// Sixteen UTF-16 letters and a terminator.
    const NAME: usize = 34;
    let used = LENGTH + 4 + u32_at(summary, LENGTH)? as usize;
    let taken = summary.get(used..used + SLOTS)?;
    let profiles = summary.get(used + SLOTS..)?.chunks_exact(PROFILE);
    if profiles.len() < SLOTS {
        return None;
    }
    taken
        .iter()
        .zip(profiles)
        .filter(|(taken, _)| **taken != 0)
        .map(|(_, profile)| {
            let letters = profile[..NAME].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
            let letters: Vec<u16> = letters.take_while(|&letter| letter != 0).collect();
            Some(Hero {
                name: String::from_utf16_lossy(&letters),
                level: u32_at(profile, NAME)?,
                played: u32_at(profile, NAME + 4)?,
            })
        })
        .collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A save laid out like the real ones, only with smaller slots. `mark`
    /// ends up in the first slot, to tell saves of the same characters apart.
    pub fn save(heroes: &[(&str, u32, u32)], mark: u8) -> Vec<u8> {
        const MENU: usize = 0x1800;
        let mut summary = vec![0; 0x140 + 16];
        summary.extend((MENU as u32).to_le_bytes());
        summary.resize(summary.len() + MENU, 7);
        summary.extend((0..SLOTS).map(|slot| (slot < heroes.len()) as u8));
        for (name, level, played) in heroes {
            let mut profile: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            profile.resize(34, 0);
            profile.extend([level.to_le_bytes(), played.to_le_bytes()].concat());
            profile.resize(0x24C, 0);
            summary.extend(profile);
        }
        summary.resize(summary.len() + 0x24C * (SLOTS - heroes.len()) + 500, 0);

        let mut contents = vec![vec![0; 40_000]; SLOTS];
        contents[0].fill(mark);
        contents.push(summary);
        contents.push((0..90_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect());

        let mut file = [MAGIC, &[0; 8], &(contents.len() as u32).to_le_bytes()].concat();
        file.resize(64, 0);
        let mut start = 0x300;
        for content in &contents {
            let length = CHECKSUM + content.len();
            file.extend([0; 8]);
            file.extend((length as u64).to_le_bytes());
            file.extend((start as u32).to_le_bytes());
            file.extend([0; 12]);
            start += length;
        }
        file.resize(0x300, 0);
        for content in &contents {
            file.extend(Md5::digest(content));
            file.extend(content);
        }
        file
    }

    #[test]
    fn characters_are_read_only_from_a_whole_save() {
        let mut save = save(&[("褪色者", 128, 230_821), ("Sixteen letters!", 9, 0)], 1);
        let heroes = read(&save).unwrap();
        assert_eq!(heroes[0], Hero { name: "褪色者".into(), level: 128, played: 230_821 });
        assert_eq!((heroes[1].name.as_str(), heroes.len()), ("Sixteen letters!", 2));

        assert_eq!(read(&save[..save.len() - 1]), None, "cut short");
        let last = save.len() - 1;
        save[last] ^= 1;
        assert_eq!(read(&save), None, "one bit is off");
        assert_eq!(read(b"BND4"), None);
        assert_eq!(read(&[0; 4096]), None);
    }
}
