//! Things NTFS tells anyone who asks, without walking a single folder.
//!
//! Every file and folder owns a numbered record in the volume's master file
//! table and can be opened by that number. This gives a folder an identity that
//! outlives renaming and moving. It also makes a big folder easy to find: when
//! thousands of files live together, there is no need to look for them. Ask a
//! few hundred records where they live, and one of the crowd will answer.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    thread,
};

use windows::Win32::{
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileIdType, FileNameInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, OpenFileById,
    },
    System::{
        IO::DeviceIoControl,
        Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER},
    },
};

use super::{
    baseline::Meter,
    win::{own, raw},
};

/// A file id is the index of a record and, above these bits, how many times
/// that record has been used.
const INDEX_BITS: u32 = 48;
/// NTFS insists on the exact count and never reveals it, but it can be guessed:
/// across very differently aged folders, three out of four files or more are at
/// most this high.
const USES: u64 = 32;
/// Asking `ZEAL * records / crowd` records overlooks a crowd with probability
/// e^(-ZEAL * 3/4), or 3 in 10 million.
const ZEAL: u64 = 20;

pub struct Volume {
    root: PathBuf,
    handle: File,
    records: u64,
}

impl Volume {
    /// Opens the volume with this root folder. `None` unless it is NTFS.
    pub fn open(root: &Path) -> Option<Self> {
        let handle = glimpse(root)?;
        let mut facts = NTFS_VOLUME_DATA_BUFFER::default();
        unsafe {
            DeviceIoControl(
                raw(&handle),
                FSCTL_GET_NTFS_VOLUME_DATA,
                None,
                0,
                Some((&raw mut facts).cast()),
                size_of_val(&facts) as u32,
                Some(&mut 0),
                None,
            )
        }
        .ok()?;
        let records = facts.MftValidDataLength as u64 / facts.BytesPerFileRecordSegment.max(1) as u64;
        Some(Self { root: root.to_path_buf(), handle, records })
    }

    /// Where the file or folder with this id is now.
    pub fn path_of(&self, id: u64) -> Option<PathBuf> {
        let wanted = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 },
        };
        // The byte length of the name, then the name in UTF-16. A path too long
        // for this is not one the game could be started from.
        let mut name = [0u32; 512];
        unsafe {
            // Requests no access at all: nothing is read, cloud files stay in
            // the cloud, and nobody else is kept from using the file.
            let file = OpenFileById(
                raw(&self.handle),
                &wanted,
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            );
            let file = own(file.ok()?);
            let size = size_of_val(&name) as u32;
            GetFileInformationByHandleEx(raw(&file), FileNameInfo, name.as_mut_ptr().cast(), size).ok()?;
        }
        let letters: Vec<u16> =
            name[1..].iter().flat_map(|pair| [*pair as u16, (pair >> 16) as u16]).collect();
        let inside = letters.get(..name[0] as usize / 2)?.strip_prefix(&[u16::from(b'\\')])?;
        Some(self.root.join(OsString::from_wide(inside)))
    }

    /// How many records `survey` asks at most.
    pub fn questions(&self, crowd: u64) -> u64 {
        // A volume with fewer files than that cannot be home to all of them.
        if self.records < crowd { 0 } else { (ZEAL * self.records / crowd).min(self.records) }
    }

    /// Asks records all over the volume where they live, until `judge` makes
    /// something of an answer or a group of `crowd` files must have spoken up.
    pub fn survey<T: Send + Sync>(
        &self,
        crowd: u64,
        meter: &Meter,
        judge: impl Fn(&Path) -> Option<T> + Sync,
    ) -> Option<T> {
        let questions = self.questions(crowd);
        let (next, found) = (AtomicU64::new(0), OnceLock::new());
        let ask = || {
            while found.get().is_none() && !meter.stop.load(Relaxed) {
                let turn = next.fetch_add(1, Relaxed);
                if turn >= questions {
                    break;
                }
                meter.done.fetch_add(1, Relaxed);
                let index = pick(turn, self.records);
                let path = (1..=USES).find_map(|uses| self.path_of(uses << INDEX_BITS | index));
                if let Some(answer) = path.and_then(|path| judge(&path)) {
                    let _ = found.set(answer);
                }
            }
        };
        thread::scope(|scope| {
            for _ in 0..thread::available_parallelism().map_or(4, |n| n.get().min(8)) {
                scope.spawn(ask);
            }
        });
        found.into_inner()
    }
}

/// What a file or folder keeps when it is renamed, or moved within its volume.
pub fn id_of(path: &Path) -> Option<u64> {
    let file = glimpse(path)?;
    let mut facts = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(raw(&file), &mut facts) }.ok()?;
    Some(u64::from(facts.nFileIndexHigh) << 32 | u64::from(facts.nFileIndexLow))
}

/// A handle that allows nothing but asking what it refers to.
fn glimpse(path: &Path) -> Option<File> {
    OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(path).ok()
}

/// A number below `count` for each turn, spread evenly however many turns are
/// taken: a step of the golden ratio always lands in one of the widest gaps the
/// earlier ones left. So even a short stretch of neighbours, which is how an
/// unpacked archive lies in the table, is hit early. The step is kept as a
/// 64-bit fraction, since rounding it to whole records would tilt the pattern.
fn pick(turn: u64, count: u64) -> u64 {
    const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15; // 2^64 / φ
    ((u128::from(turn.wrapping_mul(GOLDEN)) * u128::from(count)) >> 64) as u64
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;

    /// The temporary folder may be given by its short name.
    pub fn true_path(path: &Path) -> PathBuf {
        let path = path.canonicalize().unwrap();
        path.to_str().and_then(|path| path.strip_prefix(r"\\?\")).unwrap().into()
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("gate-ntfs-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(true_path(&path))
        }

        fn volume(&self) -> Volume {
            Volume::open(self.0.ancestors().last().unwrap()).expect("the temporary folder is on NTFS")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_id_survives_renaming_and_moving() {
        let folder = Folder::new("id");
        let (old, new) = (folder.0.join("旧名"), folder.0.join(r"elsewhere\new name"));
        fs::create_dir_all(&old).unwrap();
        let id = id_of(&old).unwrap();
        let volume = folder.volume();
        assert_eq!(volume.path_of(id), Some(old.clone()));
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::rename(&old, &new).unwrap();
        assert_eq!(volume.path_of(id), Some(new.clone()));
        fs::remove_dir(&new).unwrap();
        assert_eq!(volume.path_of(id), None, "a deleted folder is gone, even if its record is reused");
    }

    #[test]
    fn a_crowd_answers_wherever_it_hides() {
        const CROWD: u64 = 2000;
        let folder = Folder::new("crowd");
        let home = folder.0.join(r"deep\down\in\some\odd place\深处");
        fs::create_dir_all(&home).unwrap();
        for number in 0..CROWD {
            File::create(home.join(number.to_string())).unwrap();
        }
        let (volume, meter) = (folder.volume(), Meter::default());
        let judge = |file: &Path| file.parent().filter(|dir| *dir == home).map(Path::to_path_buf);
        assert_eq!(volume.survey(CROWD, &meter, judge), Some(home.clone()));
        assert!(meter.done.load(Relaxed) <= volume.questions(CROWD));

        meter.stop.store(true, Relaxed);
        assert_eq!(volume.survey(CROWD, &meter, judge), None, "can be called off");
    }

    #[test]
    fn picks_are_unique_and_leave_no_wide_gaps() {
        for count in [1000u64, 65_536, 275_712, 1_340_928, 4_000_000_000] {
            for turns in [10, 100, 1000, 7000, 50_000].into_iter().filter(|turns| turns * 4 <= count) {
                let mut picks: Vec<u64> = (0..turns).map(|turn| pick(turn, count)).collect();
                picks.sort_unstable();
                picks.push(picks[0] + count);
                let gaps = picks.windows(2).map(|pair| pair[1] - pair[0]);
                assert_eq!(gaps.clone().min().map(|gap| gap > 0), Some(true), "{count} {turns}");
                assert!(gaps.max() <= Some(2 * count / turns + 1), "{count} {turns}");
            }
        }
    }
}
