//! Finds the `ConvergenceER` folder, wherever this program itself was put.
//!
//! Folders are never searched. Places that say where the mod is come first; if
//! none does, the mod gives itself away by its size (see [`super::ntfs`]).

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads};

use super::{
    baseline::Meter,
    ntfs::{self, Volume},
    steam, win,
};

const NAME: &str = "ConvergenceER";
const MEMORY: &str = "location.txt";
/// The folders directly inside an install.
const PARTS: [&str; 3] = ["mod", "me3", "SeamlessCoop"];
/// The mod has a little over this many files.
const FILES: u64 = 4000;

/// Whether `dir` holds a Convergence install. The loader is not asked for: if
/// antivirus took it, saying so beats claiming that nothing is installed.
pub fn is_install(dir: &Path) -> bool {
    dir.join(r"me3\convergence.me3").is_file()
        && dir.join("mod").is_dir()
        && !dir.iter().any(|part| part.eq_ignore_ascii_case("$RECYCLE.BIN"))
}

/// The install at `dir`, a little above it, or directly inside it.
pub fn around(dir: &Path) -> Option<PathBuf> {
    let above = dir.ancestors().take(4).find(|dir| is_install(dir)).map(Path::to_path_buf);
    above.or_else(|| {
        let children = fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path());
        children.filter(|child| child.is_dir()).find(|child| is_install(child))
    })
}

/// The install a file is part of. Most files are ruled out by their path alone.
fn home_of(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .filter(|dir| {
            dir.file_name().is_some_and(|name| PARTS.iter().any(|part| name.eq_ignore_ascii_case(part)))
        })
        .filter_map(Path::parent)
        .find(|dir| is_install(dir))
        .map(Path::to_path_buf)
}

/// Where to look.
#[derive(Default)]
pub struct Places {
    /// The folder this program runs from.
    pub program: PathBuf,
    /// The launcher's own data folder.
    pub vault: PathBuf,
    pub me3_logs: PathBuf,
    /// Folders people unpack mods into.
    pub shelves: Vec<PathBuf>,
    /// Roots of the fixed drives, the game's own first.
    pub drives: Vec<PathBuf>,
}

impl Places {
    pub fn of_this_machine(vault: PathBuf, me3_logs: PathBuf) -> Self {
        let program = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_path_buf()));
        let steam = steam::folder().unwrap_or_default();
        let game = steam::find_game(&steam).map(|game| game.exe).unwrap_or_default();
        let mut drives = win::fixed_drives();
        drives.sort_by_key(|drive| !game.starts_with(drive));

        let mut shelves = steam::libraries(&steam);
        for drive in &drives {
            shelves.extend(["", "Games", "Mods"].map(|name| drive.join(name)));
        }
        let personal = [FOLDERID_Desktop, FOLDERID_Downloads, FOLDERID_Documents];
        shelves.extend(personal.iter().filter_map(win::known_folder));
        Self { program: program.unwrap_or_default(), vault, me3_logs, shelves, drives }
    }

    /// Asks everything that might know. Takes a few milliseconds.
    pub fn quick(&self) -> Option<PathBuf> {
        around(&self.program)
            .or_else(|| self.remembered())
            .or_else(|| self.last_played())
            .or_else(|| self.shelves.iter().map(|shelf| shelf.join(NAME)).find(|dir| is_install(dir)))
    }

    /// Finds an install on any NTFS drive, under any name and however deep.
    pub fn thorough(&self, meter: &Meter) -> Option<PathBuf> {
        let volumes: Vec<Volume> = self.drives.iter().filter_map(|drive| Volume::open(drive)).collect();
        meter.total.store(volumes.iter().map(|volume| volume.questions(FILES)).sum(), Relaxed);
        volumes.iter().find_map(|volume| volume.survey(FILES, meter, home_of))
    }

    /// Whether the program sits inside `root`, which then always wins.
    pub fn pinned(&self, root: &Path) -> bool {
        self.program.starts_with(root)
    }

    /// Notes where the mod is, and which folder it is, should it move.
    pub fn remember(&self, root: &Path) -> io::Result<()> {
        let id = ntfs::id_of(root).unwrap_or_default();
        fs::create_dir_all(&self.vault)?;
        fs::write(self.vault.join(MEMORY), format!("{}\n{id:x}\n", root.display()))
    }

    fn remembered(&self) -> Option<PathBuf> {
        let text = fs::read_to_string(self.vault.join(MEMORY)).ok()?;
        let mut lines = text.lines();
        let known = PathBuf::from(lines.next()?);
        if is_install(&known) {
            return Some(known);
        }
        // Renamed, moved, or on a drive that has a new letter.
        let id = u64::from_str_radix(lines.next()?, 16).ok()?;
        self.drives.iter().filter_map(|drive| Volume::open(drive)?.path_of(id)).find(|dir| is_install(dir))
    }

    /// me3 logs the full paths of every session, so anyone who has played the
    /// mod before has its location on record.
    fn last_played(&self) -> Option<PathBuf> {
        let ours = |name: &str| name.to_lowercase().starts_with("convergence");
        let mut logs: Vec<_> = fs::read_dir(&self.me3_logs)
            .ok()?
            .flatten()
            .filter(|profile| ours(&profile.file_name().to_string_lossy()))
            .filter_map(|profile| fs::read_dir(profile.path()).ok())
            .flat_map(|logs| logs.flatten())
            .filter_map(|log| Some((log.metadata().ok()?.modified().ok()?, log.path())))
            .collect();
        logs.sort_unstable();
        logs.iter().rev().find_map(|(_, log)| root_in_log(log))
    }
}

/// Paths appear as `<root>\me3\./../mod…`: the profile's folder followed by the
/// relative path written in it, sometimes with doubled backslashes.
fn root_in_log(log: &Path) -> Option<PathBuf> {
    let mut head = Vec::new();
    File::open(log).ok()?.take(64 << 10).read_to_end(&mut head).ok()?;
    let text = String::from_utf8_lossy(&head).replace(r"\\", r"\");
    let (before, _) = text.split_once(r"\me3\./../")?;
    let start = before.rfind(['"', '=', '(']).map_or(0, |at| at + 1);
    Some(PathBuf::from(&before[start..])).filter(|dir| is_install(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Disk(PathBuf);

    impl Disk {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("gate-place-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(ntfs::tests::true_path(&root))
        }

        fn install(&self, at: &str) -> PathBuf {
            let root = self.0.join(at);
            fs::create_dir_all(root.join("me3")).unwrap();
            fs::create_dir_all(root.join("mod")).unwrap();
            fs::write(root.join(r"me3\convergence.me3"), "").unwrap();
            root
        }

        fn folder(&self, at: &str) -> PathBuf {
            let dir = self.0.join(at);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn log(&self, profile: &str, name: &str, root: &Path) {
            let dir = self.folder(&format!(r"logs\{profile}"));
            let root = root.display().to_string().replace('\\', r"\\");
            let line = format!(
                " INFO launch: attach_config=AttachConfig {{ natives: [Native {{ path: ModFile(\"{root}\\\\me3\\\\./../SeamlessCoop/ersc.dll\") }}] }}\n"
            );
            fs::write(dir.join(name), line).unwrap();
        }

        fn places(&self) -> Places {
            Places {
                program: self.folder(r"Downloads\stuff"),
                vault: self.0.join("vault"),
                me3_logs: self.0.join("logs"),
                shelves: vec![self.0.join("Games")],
                drives: vec![self.0.ancestors().last().unwrap().to_path_buf()],
            }
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_programs_own_install_beats_everything() {
        let disk = Disk::new("own");
        let (own, other) = (disk.install("own"), disk.install("other"));
        let mut places = disk.places();
        places.remember(&other).unwrap();
        for spot in ["own", r"own\tools\launcher"] {
            places.program = disk.folder(spot);
            assert_eq!(places.quick().as_deref(), Some(own.as_path()), "{spot}");
            assert!(places.pinned(&own));
        }
        places.program = disk.folder("elsewhere");
        let beside = disk.install(r"elsewhere\ConvergenceER");
        assert_eq!(places.quick(), Some(beside));
    }

    #[test]
    fn a_remembered_folder_is_followed_until_it_is_deleted() {
        let disk = Disk::new("memory");
        let root = disk.install(r"D 盘\法魂");
        let places = disk.places();
        assert_eq!(places.quick(), None);
        places.remember(&root).unwrap();
        assert_eq!(places.quick(), Some(root.clone()));

        let moved = disk.folder("别处").join("renamed");
        fs::rename(&root, &moved).unwrap();
        assert_eq!(places.quick(), Some(moved.clone()));

        // Deleting in Explorer is just another move.
        let bin = disk.folder(r"$RECYCLE.BIN\S-1-5-21").join("$R1A2B3C");
        fs::rename(&moved, bin).unwrap();
        assert_eq!(places.quick(), None);
    }

    #[test]
    fn past_sessions_give_the_place_away() {
        let disk = Disk::new("logs");
        let root = disk.install(r"some where\odd name");
        disk.log("other game", "a.log", &disk.install("wrong"));
        disk.log("convergence - seamless", "a.log", &root);
        disk.log("convergence", "b.log", &disk.0.join("deleted since"));
        assert_eq!(disk.places().quick(), Some(root));
    }

    #[test]
    fn usual_folders_are_checked_by_name() {
        let disk = Disk::new("shelf");
        let root = disk.install(r"Games\ConvergenceER");
        assert_eq!(disk.places().quick(), Some(root));
    }

    #[test]
    fn any_file_leads_home_but_lookalikes_do_not() {
        let disk = Disk::new("home");
        let root = disk.install(r"mod\我的法魂");
        for file in [r"mod\parts\deep\x.dcx", r"me3\Windows\me3.exe", r"SEAMLESSCOOP\ersc.dll", "mod"] {
            assert_eq!(home_of(&root.join(file)).as_deref(), Some(root.as_path()), "{file}");
        }
        disk.folder(r"other game\mod");
        assert_eq!(home_of(&disk.0.join(r"other game\mod\x.dcx")), None);
        assert_eq!(home_of(&root.join("notes.txt")), None);
    }
}
