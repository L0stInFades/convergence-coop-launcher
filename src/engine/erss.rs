//! ERSS, huutaiii's graphics mod: super resolution and frame generation.
//!
//! It is a guest here. Off until the user turns it on, not shipped and not
//! downloaded either, since its author offers it on his own page only. The
//! launcher recognises the download, unpacks it into a folder of its own beside
//! the mod, and has me3 load it last. The game's folder stays untouched.

use std::{
    cmp::Reverse,
    fs::{self, File},
    io::{self, Write},
    iter,
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

use sevenz_rust2::{Archive, ArchiveReader, Error, Password};

use super::{
    baseline::Meter,
    win::{self, Version},
};

pub const PAGE: &str = "https://www.patreon.com/posts/125972766";

/// The DLL of each generation and the folder of libraries that belongs beside
/// it, newest first.
const BUILDS: [(&str, &str); 2] = [("ERSS.dll", "ERSS"), ("ERSS-FG.dll", "ERSS2")];
/// Downloads also hold stand-ins for system DLLs, which load ERSS when it lies
/// in the game's folder. Here me3 does that.
const LOADERS: [&str; 2] = ["dxgi.dll", "d3d12.dll"];
/// Names the copy that is switched on. Absent while ERSS is off.
const SWITCH: &str = "erss.txt";

/// What to call this version of ERSS.
pub fn label(version: Option<Version>) -> String {
    version.map_or("ERSS".into(), |v| format!("ERSS {}.{}.{}", v[0], v[1], v[2]))
}

/// The first dotted number in a name such as `ERSS-FG-v4.14.1-Release`.
fn version_in(name: &str) -> Option<Version> {
    name.split(|c: char| !c.is_ascii_digit() && c != '.').find_map(|run| {
        let numbers: Vec<u16> = run.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
        let mut version = Version::default();
        (2..=version.len()).contains(&numbers.len()).then(|| {
            version[..numbers.len()].copy_from_slice(&numbers);
            version
        })
    })
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

// ---- what is there ----------------------------------------------------------

/// An unpacked ERSS.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Installed {
    pub dll: PathBuf,
    pub version: Option<Version>,
}

impl Installed {
    /// The ERSS in `dir`, provided that its libraries are there too.
    fn within(dir: &Path) -> Option<Self> {
        let (dll, _) =
            BUILDS.iter().find(|(dll, parts)| dir.join(dll).is_file() && dir.join(parts).is_dir())?;
        let dll = dir.join(dll);
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let version = version_in(&name).or_else(|| win::version_of(&dll));
        Some(Self { dll, version })
    }
}

/// The newest ERSS in the mod folder, whether the launcher put it there or
/// someone unpacked it by hand.
pub fn installed(root: &Path) -> Option<Installed> {
    let children = fs::read_dir(root).ok()?.flatten().map(|entry| entry.path());
    iter::once(root.to_path_buf())
        .chain(children)
        .filter_map(|dir| Installed::within(&dir))
        .max_by_key(|copy| copy.version)
}

/// How ERSS stands on this machine.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub enum Standing {
    #[default]
    Absent,
    Off(Installed),
    On(Installed),
    /// Switched on, but gone from where it was.
    Lost(PathBuf),
    /// In the game's folder, from where it loads by itself.
    Resident(PathBuf),
}

/// `game` is the folder of the game, if one was found.
pub fn standing(vault: &Path, root: &Path, game: Option<PathBuf>) -> Standing {
    if let Some(game) = game.filter(|dir| BUILDS.iter().any(|(dll, _)| dir.join(dll).is_file())) {
        return Standing::Resident(game);
    }
    let Ok(chosen) = fs::read_to_string(vault.join(SWITCH)) else {
        return installed(root).map_or(Standing::Absent, Standing::Off);
    };
    let dll = root.join(chosen.trim());
    dll.parent()
        .and_then(Installed::within)
        .filter(|copy| copy.dll == dll)
        // Replaced by hand with another version.
        .or_else(|| installed(root))
        .map_or(Standing::Lost(dll), Standing::On)
}

pub fn switch_on(vault: &Path, root: &Path, copy: &Installed) -> io::Result<()> {
    // Relative, because the mod folder may move.
    let inside = copy.dll.strip_prefix(root).unwrap_or(&copy.dll);
    fs::create_dir_all(vault)?;
    fs::write(vault.join(SWITCH), inside.to_string_lossy().as_bytes())
}

pub fn switch_off(vault: &Path) -> io::Result<()> {
    match fs::remove_file(vault.join(SWITCH)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

// ---- downloads --------------------------------------------------------------

/// The archive as the author publishes it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Download {
    pub path: PathBuf,
    pub version: Option<Version>,
}

impl Download {
    /// Looks inside, because the same page also offers add-ons.
    pub fn at(path: &Path) -> Option<Self> {
        heart(&Archive::open(path).ok()?)?;
        Some(Self { path: path.to_path_buf(), version: version_in(&stem(path)) })
    }
}

/// The newest download lying in any of these folders.
pub fn downloaded(shelves: &[PathBuf]) -> Option<Download> {
    let ours = |name: &str| name.starts_with("erss") && name.ends_with(".7z");
    let mut archives: Vec<PathBuf> = shelves
        .iter()
        .filter_map(|shelf| fs::read_dir(shelf).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| ours(&entry.file_name().to_string_lossy().to_lowercase()))
        .map(|entry| entry.path())
        .collect();
    archives.sort_by_cached_key(|path| Reverse(version_in(&stem(path))));
    archives.iter().find_map(|path| Download::at(path))
}

/// The folder inside the archive that holds the mod, and the name of its DLL.
fn heart(archive: &Archive) -> Option<(String, &'static str)> {
    let names: Vec<String> = archive.files.iter().map(|entry| entry.name().replace('\\', "/")).collect();
    BUILDS.iter().find_map(|(dll, parts)| {
        let folders = names.iter().filter_map(|name| name.strip_suffix(dll));
        let whole = |folder: &&str| {
            let libraries = format!("{folder}{parts}/");
            (folder.is_empty() || folder.ends_with('/'))
                && names.iter().any(|name| name.starts_with(&libraries))
        };
        folders.filter(whole).min_by_key(|folder| folder.len()).map(|folder| (folder.to_owned(), *dll))
    })
}

/// Unpacks a download into the mod folder. Nothing counts as installed until
/// all of it is there, and settings of an earlier install survive.
pub fn install(download: &Download, root: &Path, meter: &Meter) -> io::Result<Installed> {
    let home = root.join(label(download.version).replace(' ', "-"));
    let fresh = !home.exists();
    let result = unpack(&download.path, &home, meter);
    if result.is_err() && fresh {
        let _ = fs::remove_dir_all(&home);
    }
    result?;
    Installed::within(&home).ok_or_else(damaged)
}

fn unpack(archive: &Path, home: &Path, meter: &Meter) -> io::Result<()> {
    let mut reader = ArchiveReader::open(archive, Password::empty()).map_err(plain)?;
    let (folder, dll) = heart(reader.archive()).ok_or_else(damaged)?;
    let wanted = |name: &str| {
        let name = name.replace('\\', "/");
        let inside = name.strip_prefix(&folder)?;
        (!LOADERS.iter().any(|loader| inside.eq_ignore_ascii_case(loader))).then(|| inside.to_owned())
    };
    let files = reader.archive().files.iter().filter(|entry| !entry.is_directory());
    meter.done.store(0, Relaxed);
    meter
        .total
        .store(files.filter(|entry| wanted(entry.name()).is_some()).map(|entry| entry.size()).sum(), Relaxed);

    // Goes by its real name only once everything else is in place.
    let draft = home.join(format!("{dll}.part"));
    let mut buffer = vec![0; 1 << 20];
    reader
        .for_each_entries(|entry, data| {
            let Some(inside) = wanted(entry.name()).filter(|_| !entry.is_directory()) else {
                return Ok(true);
            };
            let target = if inside == dll { draft.clone() } else { home.join(inward(&inside)?) };
            fs::create_dir_all(target.parent().unwrap_or(home))?;
            let mut file = File::create(target)?;
            loop {
                if meter.stop.load(Relaxed) {
                    return Err(io::Error::from(io::ErrorKind::Interrupted).into());
                }
                let read = match data.read(&mut buffer) {
                    Ok(0) => return Ok(true),
                    Ok(read) => read,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                };
                file.write_all(&buffer[..read])?;
                meter.done.fetch_add(read as u64, Relaxed);
            }
        })
        .map_err(plain)?;
    fs::rename(draft, home.join(dll))
}

/// A path from an archive, which must not lead out of the folder.
fn inward(name: &str) -> io::Result<&Path> {
    let path = Path::new(name);
    let tame = path.components().all(|part| matches!(part, Component::Normal(_))) && !name.contains(':');
    tame.then_some(path).ok_or_else(damaged)
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "压缩包不完整或已损坏，请重新下载。")
}

fn plain(error: Error) -> io::Error {
    match error {
        Error::Io(e, _) | Error::FileOpen(e, _) if e.raw_os_error().is_some() => e,
        Error::Io(e, _) if e.kind() == io::ErrorKind::Interrupted => e,
        _ => damaged(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    struct Disk(PathBuf);

    impl Disk {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("gate-erss-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            for dir in ["root", "vault", "shelf", "game"] {
                fs::create_dir_all(base.join(dir)).unwrap();
            }
            Self(base)
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }

        fn unpacked(&self, dir: &str, dll: &str, parts: &str) -> PathBuf {
            let dir = self.at(dir);
            fs::create_dir_all(dir.join(parts)).unwrap();
            fs::write(dir.join(dll), "mod").unwrap();
            dir.join(dll)
        }

        fn archive(&self, path: &str, files: &[(&str, &str)]) -> PathBuf {
            let path = self.at(path);
            let mut writer = ArchiveWriter::create(&path).unwrap();
            for (name, text) in files {
                writer.push_archive_entry(ArchiveEntry::new_file(name), Some(text.as_bytes())).unwrap();
            }
            writer.finish().unwrap();
            path
        }

        fn standing(&self) -> Standing {
            standing(&self.at("vault"), &self.at("root"), Some(self.at("game")))
        }

        fn install(&self, archive: &Path) -> io::Result<Installed> {
            install(&Download::at(archive).unwrap(), &self.at("root"), &Meter::default())
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const RELEASE: [(&str, &str); 4] = [
        ("dxgi.dll", "loader"),
        ("ERSS.dll", "mod"),
        ("ERSS/bin/sl.interposer.dll", "library"),
        ("ERSS/fonts/a.ttf", "font"),
    ];

    #[test]
    fn versions_are_read_from_names() {
        for (name, version) in [
            ("ERSS-v6.2.1-Release", Some([6, 2, 1, 0])),
            ("ERSS-FG-v4.16.2-ReleaseSE (1)", Some([4, 16, 2, 0])),
            ("ERSS2-v5.0", Some([5, 0, 0, 0])),
            ("ERSS2", None),
            ("erss 2026.12.24.1.5", None),
        ] {
            assert_eq!(version_in(name), version, "{name}");
        }
        assert_eq!(label(Some([6, 3, 0, 0])), "ERSS 6.3.0");
    }

    #[test]
    fn the_newest_whole_copy_counts() {
        let disk = Disk::new("newest");
        assert_eq!(disk.standing(), Standing::Absent);
        disk.unpacked(r"root\ERSS-FG-v4.14.1-Release", "ERSS-FG.dll", "ERSS2");
        let newest = disk.unpacked(r"root\ERSS-v6.2.1-Release", "ERSS.dll", "ERSS");
        // Its libraries are missing.
        disk.unpacked(r"root\ERSS-v9.0.0-Release", "ERSS.dll", "somewhere else");
        let Standing::Off(copy) = disk.standing() else { panic!("{:?}", disk.standing()) };
        assert_eq!((copy.dll, copy.version), (newest, Some([6, 2, 1, 0])));
    }

    #[test]
    fn the_switch_names_a_copy_and_follows_replacements() {
        let disk = Disk::new("switch");
        let (vault, root) = (disk.at("vault"), disk.at("root"));
        let old = disk.unpacked(r"root\ERSS-4.14.1", "ERSS-FG.dll", "ERSS2");
        switch_on(&vault, &root, &installed(&root).unwrap()).unwrap();
        // A newer one next to it does not take over by itself.
        let new = disk.unpacked(r"root\ERSS-6.2.1", "ERSS.dll", "ERSS");
        assert!(matches!(disk.standing(), Standing::On(copy) if copy.dll == old));
        fs::remove_dir_all(old.parent().unwrap()).unwrap();
        assert!(matches!(disk.standing(), Standing::On(copy) if copy.dll == new));
        fs::remove_file(&new).unwrap();
        assert_eq!(disk.standing(), Standing::Lost(old));
        switch_off(&vault).unwrap();
        switch_off(&vault).unwrap();
        assert_eq!(disk.standing(), Standing::Absent);
    }

    #[test]
    fn a_copy_in_the_games_folder_is_not_ours() {
        let disk = Disk::new("resident");
        disk.unpacked(r"root\ERSS-6.2.1", "ERSS.dll", "ERSS");
        disk.unpacked("game", "ERSS-FG.dll", "ERSS2");
        switch_on(&disk.at("vault"), &disk.at("root"), &installed(&disk.at("root")).unwrap()).unwrap();
        assert_eq!(disk.standing(), Standing::Resident(disk.at("game")));
    }

    #[test]
    fn the_newest_real_download_is_found() {
        let disk = Disk::new("shelf");
        let shelves = [disk.at("missing"), disk.at("shelf")];
        disk.archive(r"shelf\ERSS-Addon-v9.9.9-Release.7z", &[("addon.dll", "no")]);
        fs::write(disk.at(r"shelf\ERSS-v8.0.0-Release.7z"), "half a download").unwrap();
        disk.archive(r"shelf\holiday photos.7z", &RELEASE);
        assert_eq!(downloaded(&shelves), None);
        disk.archive(
            r"shelf\ERSS-FG-v4.14.1-Release.7z",
            &[("d3d12.dll", ""), ("ERSS-FG.dll", ""), ("ERSS2/bin/a.dll", "")],
        );
        let newest = disk.archive(r"shelf\erss-v6.2.1-Release.7z", &RELEASE);
        let version = Some([6, 2, 1, 0]);
        assert_eq!(downloaded(&shelves), Some(Download { path: newest, version }));
    }

    #[test]
    fn installing_leaves_the_loader_out_and_settings_alone() {
        let disk = Disk::new("install");
        let wrapped = RELEASE.map(|(name, text)| (format!("ERSS-v6.2.1/{name}"), text));
        let wrapped = wrapped.each_ref().map(|(name, text)| (name.as_str(), *text));
        for (number, files) in [RELEASE, wrapped].into_iter().enumerate() {
            let archive = disk.archive(&format!(r"shelf\ERSS-v6.2.1 ({number}).7z"), &files);
            let copy = disk.install(&archive).unwrap();
            let home = disk.at(r"root\ERSS-6.2.1");
            assert_eq!(copy.dll, home.join("ERSS.dll"));
            assert_eq!(fs::read(home.join(r"ERSS\bin\sl.interposer.dll")).unwrap(), b"library");
            assert!(!home.join("dxgi.dll").exists() && !home.join("ERSS.dll.part").exists());
            let settings = home.join(r"ERSS\ERSS.toml");
            if number == 0 {
                fs::write(settings, "mine").unwrap();
            } else {
                assert_eq!(fs::read(settings).unwrap(), b"mine");
            }
        }
    }

    #[test]
    fn a_failed_install_leaves_nothing_that_looks_installed() {
        let disk = Disk::new("failed");
        let escape = [RELEASE[1], RELEASE[2], (r"ERSS/../../../../outside.dll", "no")];
        let archive = disk.archive(r"shelf\ERSS-v6.0.0.7z", &escape);
        assert_eq!(disk.install(&archive).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!disk.at("outside.dll").exists() && !disk.at(r"root\ERSS-6.0.0").exists());

        // The mod's own folders are not to be mistaken for a place to unpack to.
        let archive = disk.archive(r"shelf\mod.7z", &RELEASE);
        let copy = disk.install(&archive).unwrap();
        assert_eq!((copy.dll, copy.version), (disk.at(r"root\ERSS\ERSS.dll"), None));
        fs::remove_dir_all(disk.at(r"root\ERSS")).unwrap();

        let archive = disk.archive(r"shelf\ERSS-v6.1.0.7z", &RELEASE);
        let meter = Meter::default();
        meter.stop.store(true, Relaxed);
        let error = install(&Download::at(&archive).unwrap(), &disk.at("root"), &meter).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(disk.standing(), Standing::Absent);
    }
}
