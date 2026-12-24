//! Rolling copies of a save file, taken before the game can touch it.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

use super::win;

/// Every PC save starts with this archive header.
const MAGIC: &[u8] = b"BND4";

#[derive(Debug, PartialEq, Eq)]
pub enum Kept {
    /// No save yet: a new character will be created.
    Nothing,
    /// The newest copy is already identical.
    Same,
    Stored(PathBuf),
}

#[derive(Debug)]
pub enum Failure {
    /// The save itself is unreadable as a save. Existing copies are left alone.
    Damaged,
    Io(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Copies `dir/name` to `shelf/<stamp>/name`, so restoring is a plain file copy.
pub fn keep(dir: &Path, name: &str, shelf: &Path, limit: usize) -> Result<Kept, Failure> {
    let data = match fs::read(dir.join(name)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Kept::Nothing),
        other => other?,
    };
    if !data.starts_with(MAGIC) {
        return Err(Failure::Damaged);
    }
    let digest = Sha256::digest(&data);
    let holds_save = |path: &PathBuf| fs::read(path).is_ok_and(|copy| Sha256::digest(&copy) == digest);

    let mut copies = copies(shelf, name)?;
    if copies.last().is_some_and(holds_save) {
        return Ok(Kept::Same);
    }
    let folder = shelf.join(win::stamp());
    let target = folder.join(name);
    fs::create_dir_all(&folder)?;
    let written = fs::write(&target, &data);
    if written.is_err() || !holds_save(&target) {
        let _ = fs::remove_dir_all(&folder);
        written?;
        return Err(io::Error::other("备份内容与存档不一致").into());
    }
    copies.push(target.clone());
    let surplus = copies.len().saturating_sub(limit);
    for old in &copies[..surplus] {
        if let Some(folder) = old.parent() {
            let _ = fs::remove_dir_all(folder);
        }
    }
    Ok(Kept::Stored(target))
}

/// Existing copies of `name`, oldest first.
fn copies(shelf: &Path, name: &str) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(shelf) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(|entry| Some(entry.ok()?.path().join(name)))
        .filter(|path| path.is_file())
        .collect();
    found.sort_unstable();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "ER0000.cnvco2";

    struct Bench {
        root: PathBuf,
        shelf: PathBuf,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("gate-save-{name}-{}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            Self { shelf: root.join("shelf"), root }
        }

        fn save(&self, data: &[u8]) {
            fs::write(self.root.join(NAME), data).unwrap();
        }

        fn keep(&self, limit: usize) -> Result<Kept, Failure> {
            keep(&self.root, NAME, &self.shelf, limit)
        }

        /// Plants a copy with an older stamp than anything `keep` makes now.
        fn plant(&self, stamp: &str, data: &[u8]) {
            fs::create_dir_all(self.shelf.join(stamp)).unwrap();
            fs::write(self.shelf.join(stamp).join(NAME), data).unwrap();
        }

        fn shelved(&self) -> Vec<Vec<u8>> {
            copies(&self.shelf, NAME).unwrap().iter().map(|path| fs::read(path).unwrap()).collect()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn first_launch_has_nothing_to_keep() {
        let bench = Bench::new("none");
        assert_eq!(bench.keep(3).unwrap(), Kept::Nothing);
        assert!(!bench.shelf.exists());
    }

    #[test]
    fn stores_changes_once_and_drops_the_oldest() {
        let bench = Bench::new("roll");
        for day in 1..=3 {
            bench.plant(&format!("2026010{day}-000000"), format!("BND4 day {day}").as_bytes());
        }
        bench.save(b"BND4 today");
        assert!(matches!(bench.keep(3).unwrap(), Kept::Stored(_)));
        assert_eq!(bench.shelved(), [&b"BND4 day 2"[..], b"BND4 day 3", b"BND4 today"]);
        assert_eq!(bench.keep(3).unwrap(), Kept::Same);
        assert_eq!(bench.shelved().len(), 3);
    }

    #[test]
    fn a_damaged_save_never_displaces_good_copies() {
        let bench = Bench::new("damaged");
        bench.plant("20260101-000000", b"BND4 good");
        bench.save(&[0u8; 64]);
        assert!(matches!(bench.keep(1), Err(Failure::Damaged)));
        assert_eq!(bench.shelved(), [b"BND4 good"]);
    }
}
