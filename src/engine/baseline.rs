//! Known-good state of the mod folder, and checks against it.

use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    thread,
};

use sha2::{Digest, Sha256};

pub type Hash = [u8; 32];

const FILE: &str = "baseline.txt";
/// Folders the baseline covers, relative to the mod root.
const COVERED: [&str; 3] = ["me3", "mod", "SeamlessCoop"];
/// The game rules. Every release of the mod changes them, so this one file
/// tells versions apart.
const RULES: &str = "mod/regulation.bin";

pub struct Entry {
    pub path: String,
    /// Every accepted content, as size and hash. There is more than one where a
    /// translation may or may not have been installed.
    pub versions: Vec<(u64, Hash)>,
}

impl Entry {
    fn size(&self) -> u64 {
        self.versions.first().map_or(0, |(size, _)| *size)
    }
}

pub struct Baseline {
    /// File version of the `eldenring.exe` this set of mods is known to work with.
    pub game: String,
    /// Shown to the user, e.g. `法魂 3.0.4.1 · 无缝联机 2.0.3`.
    pub label: String,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// Every file's presence and size, plus the contents of everything that is
    /// code or decides what the game loads.
    Swift,
    /// Every byte.
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flaw {
    Missing,
    Altered,
    Unreadable,
}

/// Progress in bytes, shared with the interface.
#[derive(Default)]
pub struct Meter {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub stop: AtomicBool,
}

impl Baseline {
    pub fn builtin() -> Self {
        Self::parse(include_str!("../../assets/baseline.txt")).expect("embedded baseline")
    }

    /// The user's own baseline if they re-recorded one, else the built-in one.
    pub fn load(vault: &Path) -> Self {
        fs::read_to_string(vault.join(FILE))
            .ok()
            .and_then(|text| Self::parse(&text))
            .unwrap_or_else(Self::builtin)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let game = lines.next()?.strip_prefix("game ")?.to_owned();
        let label = lines.next()?.strip_prefix("label ")?.to_owned();
        let mut entries: Vec<Entry> = Vec::new();
        for line in lines {
            let (hash, rest) = line.split_once(' ')?;
            let (size, path) = rest.split_once(' ')?;
            let version = (size.parse().ok()?, unhex(hash)?);
            match entries.last_mut() {
                Some(last) if last.path == path => last.versions.push(version),
                _ => entries.push(Entry { path: path.to_owned(), versions: vec![version] }),
            }
        }
        (!entries.is_empty()).then_some(Self { game, label, entries })
    }

    pub fn store(&self, vault: &Path) -> io::Result<()> {
        let mut text = format!("game {}\nlabel {}\n", self.game, self.label);
        for entry in &self.entries {
            for (size, hash) in &entry.versions {
                for byte in hash {
                    let _ = write!(text, "{byte:02x}");
                }
                let _ = writeln!(text, " {size} {}", entry.path);
            }
        }
        fs::create_dir_all(vault)?;
        let draft = vault.join("baseline.tmp");
        fs::write(&draft, text)?;
        fs::rename(draft, vault.join(FILE))
    }

    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(Entry::size).sum()
    }

    /// Whether the folder holds the version of the mod this baseline describes.
    pub fn knows(&self, root: &Path) -> bool {
        self.check(root, Depth::Swift, &Meter::default(), |path| path == RULES).is_empty()
    }

    /// Lists every relevant file that differs, in baseline order.
    pub fn check(
        &self,
        root: &Path,
        depth: Depth,
        meter: &Meter,
        relevant: impl Fn(&str) -> bool,
    ) -> Vec<(&str, Flaw)> {
        let hashed = |entry: &Entry| !editable(&entry.path) && (depth == Depth::Full || guarded(&entry.path));
        let mut order: Vec<usize> =
            (0..self.entries.len()).filter(|&i| relevant(&self.entries[i].path)).collect();
        let total = order.iter().map(|&i| &self.entries[i]).filter(|e| hashed(e)).map(Entry::size).sum();
        meter.done.store(0, Relaxed);
        meter.total.store(total, Relaxed);
        // Largest first, so no thread is left alone with a 2 GB file at the end.
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(self.entries[i].size()));
        let mut flaws = sweep(&order, &meter.stop, |&index, scratch| {
            let entry = &self.entries[index];
            let path = root.join(&entry.path);
            let flaw = match fs::metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Some(Flaw::Missing),
                Err(_) => Some(Flaw::Unreadable),
                Ok(_) if editable(&entry.path) => None,
                Ok(meta) if entry.versions.iter().all(|(size, _)| *size != meta.len()) => Some(Flaw::Altered),
                Ok(_) if hashed(entry) => match hash_file(&path, scratch, meter) {
                    Ok(hash) if entry.versions.iter().any(|(_, known)| *known == hash) => None,
                    Ok(_) => Some(Flaw::Altered),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => None,
                    Err(_) => Some(Flaw::Unreadable),
                },
                Ok(_) => None,
            };
            flaw.map(|flaw| (index, flaw))
        });
        flaws.sort_unstable_by_key(|&(index, _)| index);
        flaws.into_iter().map(|(index, flaw)| (self.entries[index].path.as_str(), flaw)).collect()
    }

    /// Files directly inside `dir` that this baseline does not know.
    pub fn strangers(&self, root: &Path, dir: &str) -> Vec<String> {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| Some(format!("{dir}/{}", entry.ok()?.file_name().to_string_lossy())))
            .filter(|path| !self.entries.iter().any(|known| known.path.eq_ignore_ascii_case(path)))
            .collect()
    }

    /// Records the folder as it is now.
    pub fn capture(root: &Path, game: String, label: String, meter: &Meter) -> io::Result<Self> {
        let mut found = Vec::new();
        for dir in COVERED {
            walk(root, dir, &mut found)?;
        }
        found.sort_unstable_by_key(|(_, size)| std::cmp::Reverse(*size));
        meter.done.store(0, Relaxed);
        meter.total.store(found.iter().map(|(_, size)| size).sum(), Relaxed);
        let mut entries = sweep(&found, &meter.stop, |(path, size), scratch| {
            let hash = hash_file(&root.join(path), scratch, meter);
            Some(hash.map(|hash| Entry { path: path.clone(), versions: vec![(*size, hash)] }))
        })
        .into_iter()
        .collect::<io::Result<Vec<_>>>()?;
        if meter.stop.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        Ok(Self { game, label, entries })
    }
}

/// Settings and translations belong to the user; only their presence matters.
fn editable(path: &str) -> bool {
    path.ends_with(".ini") || path.starts_with("SeamlessCoop/locale/")
}

/// Code, load order and game rules: small enough to hash on every launch.
fn guarded(path: &str) -> bool {
    [".exe", ".dll", ".me3", ".bin", ".hks"].iter().any(|ext| path.ends_with(ext))
        || path.starts_with("mod/msg/zhocn/")
}

fn walk(root: &Path, dir: &str, found: &mut Vec<(String, u64)>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = format!("{dir}/{name}");
        let meta = entry.metadata()?;
        // Logs and crash dumps are written while playing. The loader's Linux
        // build is never used here, and antivirus likes to take it away.
        if meta.is_dir() {
            if name != "logs" && path != "me3/Linux" {
                walk(root, &path, found)?;
            }
        } else if !name.ends_with(".log") && !name.ends_with(".dmp") {
            found.push((path, meta.len()));
        }
    }
    Ok(())
}

/// Runs `work` over all items on several threads, each with its own read buffer.
pub(super) fn sweep<T: Sync, R: Send>(
    items: &[T],
    stop: &AtomicBool,
    work: impl Fn(&T, &mut Vec<u8>) -> Option<R> + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let threads = thread::available_parallelism().map_or(4, |n| n.get().min(8));
    let run = || {
        let (mut scratch, mut results) = (Vec::new(), Vec::new());
        while !stop.load(Relaxed)
            && let Some(item) = items.get(next.fetch_add(1, Relaxed))
        {
            results.extend(work(item, &mut scratch));
        }
        results
    };
    thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(run)).collect();
        workers.into_iter().flat_map(|worker| worker.join().expect("hash worker")).collect()
    })
}

fn hash_file(path: &Path, scratch: &mut Vec<u8>, meter: &Meter) -> io::Result<Hash> {
    scratch.resize(1 << 20, 0);
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    loop {
        if meter.stop.load(Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let read = file.read(scratch)?;
        if read == 0 {
            return Ok(digest.finalize().into());
        }
        digest.update(&scratch[..read]);
        meter.done.fetch_add(read as u64, Relaxed);
    }
}

fn unhex(text: &str) -> Option<Hash> {
    let mut hash = [0; 32];
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    for (byte, pair) in hash.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("gate-{name}-{}", std::process::id()));
            for (path, text) in [
                ("me3/Windows/me3.exe", "loader"),
                ("mod/dll/a.dll", "native"),
                ("mod/chr/big.dcx", "texture"),
                ("mod/dll/a.log", "noise"),
                ("SeamlessCoop/ersc_settings.ini", "cooppassword = a"),
            ] {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Self(root)
        }

        fn record(&self) -> Baseline {
            Baseline::capture(&self.0, "2.7.2.0".into(), "测试".into(), &Meter::default()).unwrap()
        }

        fn check(&self, baseline: &Baseline, depth: Depth) -> Vec<(String, Flaw)> {
            baseline
                .check(&self.0, depth, &Meter::default(), |_| true)
                .into_iter()
                .map(|(path, flaw)| (path.to_owned(), flaw))
                .collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn embedded_baseline_covers_the_whole_chain() {
        let baseline = Baseline::builtin();
        for path in [
            "me3/Windows/me3.exe",
            "me3/Windows/me3-launcher.exe",
            "me3/Windows/me3_mod_host.dll",
            "me3/convergence - seamless.me3",
            "me3/convergence.me3",
            "SeamlessCoop/ersc.dll",
            "mod/regulation.bin",
        ] {
            assert!(baseline.entries.iter().any(|e| e.path == path), "{path}");
            assert!(guarded(path), "{path}");
        }
    }

    /// Anyone may have the mod with or without the Chinese patch. And whoever
    /// records the next baseline must not publish a hash of their own settings:
    /// a short password can be guessed from it.
    #[test]
    fn embedded_baseline_fits_everyone_and_tells_on_no_one() {
        let baseline = Baseline::builtin();
        for entry in &baseline.entries {
            let translated = entry.path.starts_with("mod/msg/zhocn/");
            assert_eq!(entry.versions.len(), if translated { 2 } else { 1 }, "{}", entry.path);
            assert_eq!(editable(&entry.path), entry.versions[0] == (0, [0; 32]), "{}", entry.path);
        }
    }

    #[test]
    fn swift_check_finds_quarantined_and_patched_code() {
        let folder = Folder::new("swift");
        let baseline = folder.record();
        assert_eq!(folder.check(&baseline, Depth::Swift), []);

        fs::remove_file(folder.0.join("mod/dll/a.dll")).unwrap();
        fs::write(folder.0.join("me3/Windows/me3.exe"), "LOADER").unwrap();
        fs::write(folder.0.join("SeamlessCoop/ersc_settings.ini"), "cooppassword = other").unwrap();
        assert_eq!(
            folder.check(&baseline, Depth::Swift),
            [("me3/Windows/me3.exe".to_owned(), Flaw::Altered), ("mod/dll/a.dll".to_owned(), Flaw::Missing),]
        );
    }

    #[test]
    fn a_translated_file_is_as_good_as_the_original() {
        let folder = Folder::new("variant");
        let native = folder.0.join("mod/dll/a.dll");
        let original = folder.record();
        fs::write(&native, "translated").unwrap();
        let translated = folder.record();
        let mut both = original;
        let entry = both.entries.iter_mut().find(|entry| entry.path == "mod/dll/a.dll").unwrap();
        entry.versions.extend(
            translated.entries.into_iter().find(|entry| entry.path == "mod/dll/a.dll").unwrap().versions,
        );
        // Survives being written to disk and read back.
        let vault = folder.0.join("vault");
        both.store(&vault).unwrap();
        let both = Baseline::load(&vault);
        for (text, flaws) in [("native", 0), ("translated", 0), ("somewhat", 1), ("NATIVE", 1)] {
            fs::write(&native, text).unwrap();
            assert_eq!(folder.check(&both, Depth::Swift).len(), flaws, "{text}");
        }
    }

    #[test]
    fn same_size_asset_damage_needs_the_full_check() {
        let folder = Folder::new("full");
        let baseline = folder.record();
        fs::write(folder.0.join("mod/chr/big.dcx"), "teXture").unwrap();
        assert_eq!(folder.check(&baseline, Depth::Swift), []);
        assert_eq!(folder.check(&baseline, Depth::Full), [("mod/chr/big.dcx".to_owned(), Flaw::Altered)]);
    }

    #[test]
    fn stored_baseline_reads_back_and_ignores_logs() {
        let folder = Folder::new("store");
        let recorded = folder.record();
        assert!(!recorded.entries.iter().any(|e| e.path.ends_with(".log")));
        let vault = folder.0.join("vault");
        recorded.store(&vault).unwrap();
        let loaded = Baseline::load(&vault);
        assert_eq!((loaded.game.as_str(), loaded.label.as_str()), ("2.7.2.0", "测试"));
        let hashes =
            |b: &Baseline| b.entries.iter().map(|e| (e.path.clone(), e.versions.clone())).collect::<Vec<_>>();
        assert_eq!(hashes(&loaded), hashes(&recorded));

        fs::write(vault.join(FILE), "game 2.7.2.0\nlabel x\nnot a hash 12 mod/a").unwrap();
        assert_eq!(Baseline::load(&vault).entries.len(), Baseline::builtin().entries.len());
    }
}
