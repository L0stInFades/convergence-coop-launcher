//! Packs every save into one ZIP that can be carried off.
//!
//! The saves are only ever read, and the game is never kept from writing to
//! them. Each one is held to the game's own checksums, and the archive only
//! gets its name once the disk it is on gave back every byte. An earlier
//! export is never overwritten.

use std::{
    cmp::Reverse,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
    thread,
    time::{Duration, SystemTime},
};

use windows::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH};

use super::{
    baseline::{Meter, sweep},
    sl2, win, zip,
};

const MEMORY: &str = "export.txt";
const GUIDE: &str = "还原说明.txt";
/// What the game appends to the name of its previous save.
const SPARE: &str = ".bak";

/// The folder exports go to. Its volume is noted as well, because a memory
/// stick may come back under another letter.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Place {
    pub dir: PathBuf,
    volume: Option<u32>,
}

impl Place {
    pub fn new(dir: PathBuf) -> Self {
        Self { volume: win::volume_id(&dir), dir }
    }

    pub fn recall(vault: &Path) -> Option<Self> {
        let text = fs::read_to_string(vault.join(MEMORY)).ok()?;
        let mut lines = text.lines();
        let dir = PathBuf::from(lines.next()?);
        Some(Self { dir, volume: lines.next().and_then(|id| u32::from_str_radix(id, 16).ok()) })
    }

    pub fn remember(&self, vault: &Path) -> io::Result<()> {
        let volume = self.volume.map(|id| format!("{id:x}")).unwrap_or_default();
        fs::create_dir_all(vault)?;
        fs::write(vault.join(MEMORY), format!("{}\n{volume}\n", self.dir.display()))
    }

    /// Where the folder is now. `None` while its drive is away.
    pub fn find(&self) -> Option<PathBuf> {
        if self.volume.is_none() {
            return self.dir.is_dir().then(|| self.dir.clone());
        }
        let ours = |path: &Path| win::volume_id(path) == self.volume;
        if ours(&self.dir) {
            return Some(self.dir.clone());
        }
        let inside = self.dir.strip_prefix(self.dir.ancestors().last()?).ok()?;
        win::drives().into_iter().find(|root| ours(root)).map(|root| root.join(inside))
    }
}

#[derive(Debug)]
pub enum Failure {
    /// No character has been created yet.
    Nothing,
    /// The drive with the chosen folder is not there.
    Away,
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A character in the archive.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Hero {
    pub name: String,
    pub level: u32,
    pub played: String,
    /// The way of playing this character belongs to.
    pub world: String,
}

#[derive(Debug)]
pub struct Export {
    pub path: PathBuf,
    pub bytes: u64,
    pub saves: usize,
    /// The one played last comes first.
    pub heroes: Vec<Hero>,
    /// Saves the game itself would find fault with. They went along as they are.
    pub damaged: Vec<String>,
    /// It is on something that gets unplugged.
    pub unplug: bool,
    /// The game was running.
    pub live: bool,
}

/// Exports all saves below `source` to `place`.
pub fn export(source: &Path, place: &Place, meter: &Meter) -> Result<Export, Failure> {
    let dir = place.find().ok_or(Failure::Away)?;
    let files = saves(source)?;
    let total: u64 = files.iter().map(|(_, size)| size).sum();
    // Everything is packed, unpacked again, written, and read back.
    meter.done.store(0, Relaxed);
    meter.total.store(4 * total, Relaxed);

    let shots = sweep(&files, &meter.stop, |(name, size), content| {
        let shot = shoot(source, name, content);
        meter.done.fetch_add(*size, Relaxed);
        Some(shot)
    });
    proceed(meter)?;
    let mut shots = shots.into_iter().collect::<io::Result<Vec<Snapshot>>>()?;
    // Unpacked elsewhere, a save without characters could only replace a real one.
    shots.retain(|shot| shot.heroes.as_ref().is_none_or(|heroes| !heroes.is_empty()));
    shots.sort_unstable_by(|a, b| a.entry.name.cmp(&b.entry.name));
    let saved = shots.iter().map(|shot| shot.saved).max().ok_or(Failure::Nothing)?;

    let roster = roster(&shots);
    let guide = guide(saved, &roster);
    let heroes: Vec<Hero> = roster.into_iter().map(|(hero, _)| hero).collect();
    let damaged = shots.iter().filter(|shot| shot.heroes.is_none()).map(|shot| shot.file().into()).collect();
    let mut entries: Vec<zip::Entry> = shots.into_iter().map(|shot| shot.entry).collect();
    let saves = entries.len();
    entries.push(zip::Entry::new(GUIDE.into(), guide.as_bytes(), win::local(saved))?);
    let archive = zip::bind(&entries)?;

    let numbers: Vec<usize> = (0..entries.len()).collect();
    let good = sweep(&numbers, &meter.stop, |&number, _| {
        let entry = &entries[number];
        meter.done.fetch_add(entry.size as u64, Relaxed);
        zip::holds(&archive, number, entry).then_some(())
    });
    proceed(meter)?;
    if good.len() < entries.len() {
        return Err(io::Error::other("压缩包和存档对不上，请重试。").into());
    }
    let settled = settle(&dir, &title(saved, heroes.first()), &archive, total, meter);
    let path = settled.map_err(|failure| match failure {
        // Pulled out in the middle of it.
        Failure::Io(_) if place.find().is_none() => Failure::Away,
        other => other,
    })?;
    let (bytes, unplug) = (archive.len() as u64, win::on_a_stick(&dir));
    Ok(Export { path, bytes, saves, heroes, damaged, unplug, live: false })
}

fn proceed(meter: &Meter) -> Result<(), Failure> {
    if meter.stop.load(Relaxed) { Err(Failure::Cancelled) } else { Ok(()) }
}

// ---- reading ----------------------------------------------------------------

/// A save, packed.
struct Snapshot {
    entry: zip::Entry,
    saved: SystemTime,
    /// `None` if it failed the game's own checksums.
    heroes: Option<Vec<sl2::Hero>>,
}

impl Snapshot {
    /// Its name without the folder.
    fn file(&self) -> &str {
        self.entry.name.rsplit('/').next().unwrap_or_default()
    }
}

/// Every save of every account, as a path below `source`, and its size.
fn saves(source: &Path) -> io::Result<Vec<(String, u64)>> {
    let mut found = Vec::new();
    for account in list(source)? {
        // Each Steam account has a folder, named by its number.
        let folder = source.join(&account);
        if !account.bytes().all(|c| c.is_ascii_digit()) || !folder.is_dir() {
            continue;
        }
        for file in list(&folder)? {
            let path = folder.join(&file);
            // By name even if it is damaged, by content even if it was renamed.
            if path.is_file() && (file.to_lowercase().starts_with("er0000.") || is_save(&path)) {
                found.push((format!("{account}/{file}"), fs::metadata(&path)?.len()));
            }
        }
    }
    Ok(found)
}

fn list(dir: &Path) -> io::Result<Vec<String>> {
    match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        entries => entries?.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned())).collect(),
    }
}

fn is_save(path: &Path) -> bool {
    let mut magic = [0; sl2::MAGIC.len()];
    File::open(path).is_ok_and(|mut file| file.read_exact(&mut magic).is_ok()) && magic == sl2::MAGIC
}

/// Reads and packs one save. The game may be writing to it at this very
/// moment, which the checksums or the time of the last change give away. Then
/// it is read again a little later.
fn shoot(source: &Path, name: &str, content: &mut Vec<u8>) -> io::Result<Snapshot> {
    const PAUSE: Duration = Duration::from_millis(150);
    let path = source.join(name);
    let mut tries = 8;
    let (saved, heroes) = loop {
        tries -= 1;
        // Opened like this, a file stays free for others to write, rename and delete.
        let read = File::open(&path).and_then(|mut file| {
            let before = file.metadata()?.modified()?;
            content.clear();
            file.read_to_end(content)?;
            let saved = file.metadata()?.modified()?;
            Ok((saved, sl2::read(content), saved == before))
        });
        match read {
            Ok((saved, heroes @ Some(_), true)) => break (saved, heroes),
            Ok(_) | Err(_) if tries > 0 => thread::sleep(PAUSE),
            last => {
                let (saved, heroes, _) = last?;
                break (saved, heroes);
            }
        }
    };
    Ok(Snapshot { entry: zip::Entry::new(name.into(), content, win::local(saved))?, saved, heroes })
}

// ---- describing -------------------------------------------------------------

/// The characters and the files they are in, the one played last first.
fn roster(shots: &[Snapshot]) -> Vec<(Hero, String)> {
    let well = |name: &str| {
        let twin = shots.iter().find(|shot| shot.entry.name == name);
        twin.is_some_and(|shot| shot.heroes.is_some())
    };
    let mut heroes: Vec<(&Snapshot, &sl2::Hero)> = shots
        .iter()
        // The previous save only matters where there is nothing newer.
        .filter(|shot| shot.entry.name.strip_suffix(SPARE).is_none_or(|name| !well(name)))
        .flat_map(|shot| shot.heroes.iter().flatten().map(move |hero| (shot, hero)))
        .collect();
    heroes.sort_by_key(|(shot, hero)| Reverse((shot.saved, hero.played)));
    let describe = |(shot, hero): (&Snapshot, &sl2::Hero)| {
        let (hours, minutes, seconds) = (hero.played / 3600, hero.played / 60 % 60, hero.played % 60);
        let hero = Hero {
            name: hero.name.clone(),
            level: hero.level,
            played: format!("{hours}:{minutes:02}:{seconds:02}"),
            world: world(shot.file()),
        };
        (hero, shot.entry.name.clone())
    };
    heroes.into_iter().map(describe).collect()
}

/// Every way of playing has saves of its own, told apart by their extension.
fn world(file: &str) -> String {
    let plain = file.strip_suffix(SPARE).unwrap_or(file);
    let world = match plain.rsplit('.').next() {
        Some("sl2") => "原版",
        Some("co2") => "无缝联机",
        Some("cnv") => "法魂 · 单人",
        Some("cnvco2") => "法魂 · 联机",
        _ => plain,
    };
    if plain == file { world.into() } else { format!("{world}（备份）") }
}

/// What to call the archive. The time is that of the last save, not of the
/// export: it tells which of two archives is further along, and the same
/// progress always gets the same name.
fn title(saved: SystemTime, first: Option<&Hero>) -> String {
    let at = win::local(saved);
    let mut title =
        format!("法环存档 {:04}-{:02}-{:02} {:02}.{:02}", at.wYear, at.wMonth, at.wDay, at.wHour, at.wMinute);
    if let Some(Hero { name, level, .. }) = first {
        let allowed = |c: &char| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c);
        let name: String = name.chars().filter(allowed).collect();
        for part in [name.trim(), &format!("Lv{level}")] {
            if !part.is_empty() {
                let _ = write!(title, " {part}");
            }
        }
    }
    title
}

/// Goes into the archive, for whoever opens it next year on another computer.
fn guide(saved: SystemTime, roster: &[(Hero, String)]) -> String {
    let at = win::local(saved);
    let mut text = format!(
        "\u{feff}《艾尔登法环》存档，存于 {:04}-{:02}-{:02} {:02}:{:02}\n\n",
        at.wYear, at.wMonth, at.wDay, at.wHour, at.wMinute
    );
    for (Hero { name, level, played, world }, file) in roster {
        let _ = writeln!(text, "{world}  {name}  等级 {level}  {played}\n    {file}");
    }
    text += r"
还原

1. 退出游戏。
2. 按 Win+R，输入 %APPDATA%\EldenRing，回车。
3. 里面名字是一串数字的文件夹，先复制一份留底。
4. 把压缩包里那个数字名字的文件夹拖进去，选择替换。

只想还原其中一个，就只替换那一个文件。
那台电脑上的扩展名要是不一样，以那边正在用的为准，改个名就行。
.bak 是游戏自己留的上一份。
存档跟着 Steam 账号走，换了账号读不出来。
";
    text.replace('\n', "\r\n")
}

// ---- writing ----------------------------------------------------------------

/// Puts the archive into `dir`. `worth` is what the meter gives for each of
/// the two passes over it.
fn settle(dir: &Path, title: &str, archive: &[u8], worth: u64, meter: &Meter) -> Result<PathBuf, Failure> {
    let count = |bytes: usize| {
        meter.done.fetch_add(worth * bytes as u64 / archive.len() as u64, Relaxed);
    };
    fs::create_dir_all(dir)?;
    let (mut name, mut number) = (format!("{title}.zip"), 1);
    while dir.join(&name).exists() {
        // Exported before, and nothing has changed since?
        if reads_back(&dir.join(&name), archive, count)? {
            return Ok(dir.join(name));
        }
        number += 1;
        name = format!("{title} ({number}).zip");
    }
    let (path, draft) = (dir.join(&name), dir.join(format!("{name}.part")));
    let written = write(&draft, archive, meter, count).and_then(|()| {
        if !reads_back(&draft, archive, count)? {
            return Err(io::Error::other("读回来的和写进去的不一样，这个磁盘可能有问题。").into());
        }
        Ok(win::rename(&draft, &path)?)
    });
    if written.is_err() {
        let _ = fs::remove_file(&draft);
    }
    written.map(|()| path)
}

/// Writes straight to the disk, so that progress is what really got there.
fn write(path: &Path, archive: &[u8], meter: &Meter, count: impl Fn(usize)) -> Result<(), Failure> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).custom_flags(FILE_FLAG_WRITE_THROUGH.0);
    let mut file = options.open(path)?;
    for piece in archive.chunks(1 << 20) {
        proceed(meter)?;
        file.write_all(piece)?;
        count(piece.len());
    }
    Ok(file.sync_all()?)
}

/// Whether the disk itself gives back exactly these bytes. What Windows still
/// remembers of the file would look right even on a worn-out stick, or on one
/// that lies about its size.
fn reads_back(path: &Path, archive: &[u8], count: impl Fn(usize)) -> io::Result<bool> {
    /// Such reads have to line up with the sectors of the disk.
    const SECTOR: usize = 4096;
    const ROOM: usize = 1 << 20;
    let mut buffer = vec![0; ROOM + SECTOR];
    let start = buffer.as_ptr().align_offset(SECTOR);
    let buffer = &mut buffer[start..start + ROOM];

    let open = |flags| OpenOptions::new().read(true).custom_flags(flags).open(path);
    // Some network drives only know the ordinary way.
    let mut file = open(FILE_FLAG_NO_BUFFERING.0).or_else(|_| open(0))?;
    if file.metadata()?.len() != archive.len() as u64 {
        return Ok(false);
    }
    let mut rest = archive;
    while !rest.is_empty() {
        let read = file.read(buffer)?;
        match rest.strip_prefix(&buffer[..read]) {
            Some(left) if read > 0 => rest = left,
            _ => return Ok(false),
        }
        count(read);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::{sl2::tests::save, *};

    const ACCOUNT: &str = "76561197960265735";

    /// A folder of saves, and a place for exports.
    struct Bench {
        base: PathBuf,
        meter: Meter,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("gate-export-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(base.join("saves").join(ACCOUNT)).unwrap();
            fs::create_dir_all(base.join("out")).unwrap();
            Self { base, meter: Meter::default() }
        }

        fn file(&self, name: &str) -> PathBuf {
            self.base.join("saves").join(ACCOUNT).join(name)
        }

        /// Writes a save last touched so many minutes after some evening.
        fn put(&self, name: &str, content: &[u8], minutes: u64) {
            fs::write(self.file(name), content).unwrap();
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_100_000 + 60 * minutes);
            File::options().write(true).open(self.file(name)).unwrap().set_modified(time).unwrap();
        }

        fn export(&self) -> Result<Export, Failure> {
            export(&self.base.join("saves"), &Place::new(self.base.join("out")), &self.meter)
        }

        fn out(&self) -> Vec<String> {
            let mut names = list(&self.base.join("out")).unwrap();
            names.sort();
            names
        }

        /// What Windows' own unpacker makes of an archive.
        fn unpack(&self, export: &Export) -> PathBuf {
            let to = self.base.join("unpacked");
            let _ = fs::remove_dir_all(&to);
            fs::create_dir_all(&to).unwrap();
            let tar = Path::new(r"C:\Windows\System32\tar.exe");
            let done = Command::new(tar).arg("-xf").arg(&export.path).arg("-C").arg(&to).status().unwrap();
            assert!(done.success());
            to
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn any_unpacker_gives_back_what_was_played() {
        let bench = Bench::new("whole");
        let files = [
            ("ER0000.sl2", save(&[("Old", 8, 2183)], 1), 0),
            ("ER0000.sl2.bak", save(&[("Old", 7, 2000)], 2), 0),
            ("ER0000.cnvco2", save(&[("Second", 9, 60), ("褪色者", 128, 230_821)], 3), 90),
            ("ER0000 - 副本.co2", save(&[("Copy", 713, 281_780)], 4), 30),
        ];
        for (name, content, minutes) in &files {
            bench.put(name, content, *minutes);
        }
        fs::write(bench.file("steam_autocloud.vdf"), "not a save").unwrap();
        let export = bench.export().unwrap();
        let out = bench.unpack(&export);
        assert_eq!(list(&out.join(ACCOUNT)).unwrap().len(), files.len());
        for (name, content, _) in &files {
            assert!(fs::read(out.join(ACCOUNT).join(name)).unwrap() == *content, "{name}");
        }
        assert!(fs::read_to_string(out.join(GUIDE)).unwrap().contains("褪色者  等级 128  64:07:01"));

        let heroes: Vec<_> =
            export.heroes.iter().map(|h| (h.name.as_str(), h.level, h.world.as_str())).collect();
        let expected = [
            ("褪色者", 128, "法魂 · 联机"),
            ("Second", 9, "法魂 · 联机"),
            ("Copy", 713, "无缝联机"),
            ("Old", 8, "原版"),
        ];
        assert_eq!(heroes, expected);
        assert_eq!((export.saves, export.damaged.len()), (4, 0));
        assert!(bench.out()[0].ends_with(" 褪色者 Lv128.zip"), "{:?}", bench.out());
    }

    /// The restored folder would lose a real character to it.
    #[test]
    fn a_save_without_characters_stays_home() {
        let bench = Bench::new("empty");
        assert!(matches!(bench.export(), Err(Failure::Nothing)));
        bench.put("ER0000.cnvco2", &save(&[], 1), 5);
        assert!(matches!(bench.export(), Err(Failure::Nothing)));
        assert!(bench.out().is_empty());

        // The game starts a new save when it finds the old one broken, so this
        // may be the last trace of a character.
        bench.put("ER0000.cnvco2.bak", &save(&[("Lost", 50, 7)], 1), 4);
        let export = bench.export().unwrap();
        assert_eq!((export.saves, export.heroes[0].world.as_str()), (1, "法魂 · 联机（备份）"));
    }

    #[test]
    fn a_save_caught_halfway_is_read_again() {
        let bench = Bench::new("torn");
        let (old, new) = (save(&[("Hero", 30, 100)], 1), save(&[("Hero", 31, 200)], 2));
        // In the middle of the first slot.
        let (done, rest) = (&new[..20_000], &old[20_000..]);
        bench.put("ER0000.cnvco2", &[done, rest].concat(), 0);
        let export = thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(250));
                // The reader must not get in the way of this.
                fs::write(bench.file("ER0000.cnvco2"), &new).unwrap();
            });
            bench.export().unwrap()
        });
        assert_eq!((export.heroes[0].level, export.damaged.len()), (31, 0));
        assert!(fs::read(bench.unpack(&export).join(ACCOUNT).join("ER0000.cnvco2")).unwrap() == new);
    }

    #[test]
    fn a_damaged_save_goes_along_and_is_named() {
        let bench = Bench::new("damaged");
        let mut broken = save(&[("Hero", 30, 100)], 1);
        broken[5000] ^= 1;
        bench.put("ER0000.co2", &broken, 0);
        bench.put("ER0000.co2.bak", &save(&[("Hero", 29, 90)], 1), 0);
        let export = bench.export().unwrap();
        assert_eq!((export.damaged, export.heroes[0].level), (vec!["ER0000.co2".to_owned()], 29));
    }

    #[test]
    fn the_same_progress_is_exported_once_and_nothing_is_overwritten() {
        let bench = Bench::new("again");
        bench.put("ER0000.sl2", &save(&[(r#"a/b:"c"?"#, 1, 1)], 1), 0);
        let first = bench.export().unwrap().path;
        assert!(first.to_string_lossy().ends_with(" abc Lv1.zip"), "{first:?}");
        assert_eq!(bench.export().unwrap().path, first);
        assert_eq!(bench.out().len(), 1);

        // Same time and same character, but another content.
        let before = fs::read(&first).unwrap();
        bench.put("ER0000.sl2", &save(&[(r#"a/b:"c"?"#, 1, 1)], 9), 0);
        let second = bench.export().unwrap().path;
        assert!(second.to_string_lossy().ends_with(" abc Lv1 (2).zip"), "{second:?}");
        assert!(fs::read(&first).unwrap() == before);

        bench.put("ER0000.sl2", &save(&[("abc", 2, 9)], 9), 3);
        bench.export().unwrap();
        assert_eq!(bench.out().len(), 3);
    }

    #[test]
    fn what_did_not_work_out_leaves_nothing_behind() {
        let bench = Bench::new("failed");
        bench.put("ER0000.sl2", &save(&[("Hero", 1, 1)], 1), 0);
        bench.meter.stop.store(true, Relaxed);
        assert!(matches!(bench.export(), Err(Failure::Cancelled)));
        assert!(bench.out().is_empty());

        // Stopped while writing.
        let written = settle(&bench.base.join("out"), "x", &[1; 100], 0, &bench.meter);
        assert!(matches!(written, Err(Failure::Cancelled)));
        assert!(bench.out().is_empty());

        // The place turns out to be a file.
        bench.meter.stop.store(false, Relaxed);
        fs::remove_dir(bench.base.join("out")).unwrap();
        fs::write(bench.base.join("out"), "").unwrap();
        assert!(matches!(bench.export(), Err(Failure::Io(_))));
    }

    #[test]
    fn a_disk_that_forgets_is_caught() {
        let bench = Bench::new("faulty");
        let path = bench.base.join("written");
        let noise: Vec<u8> = (0..3_000_000u32).map(|i| (i ^ i >> 9) as u8).collect();
        fs::write(&path, &noise).unwrap();
        assert!(reads_back(&path, &noise, |_| {}).unwrap());
        assert!(!reads_back(&path, &noise[1..], |_| {}).unwrap());
        for at in [0, 1 << 20, noise.len() - 1] {
            let mut other = noise.clone();
            other[at] ^= 1;
            assert!(!reads_back(&path, &other, |_| {}).unwrap(), "byte {at}");
        }
    }

    #[test]
    fn the_place_is_kept_and_missed_when_its_drive_is_gone() {
        let bench = Bench::new("place");
        assert_eq!(Place::recall(&bench.base), None);
        let place = Place::new(bench.base.join("not made yet"));
        place.remember(&bench.base).unwrap();
        assert_eq!(Place::recall(&bench.base), Some(place.clone()));
        assert_eq!(place.find(), Some(place.dir.clone()));

        // The same volume under another letter.
        let mut letters = ('A'..='Z').map(|letter| PathBuf::from(format!("{letter}:\\")));
        let unused = letters.find(|root| win::volume_id(root).is_none()).unwrap();
        let inside = place.dir.strip_prefix(place.dir.ancestors().last().unwrap()).unwrap();
        assert_eq!(Place { dir: unused.join(inside), ..place.clone() }.find(), Some(place.dir.clone()));

        // Another stick under the same letter.
        let other = Place { volume: place.volume.map(|id| !id), ..place };
        assert_eq!(other.find(), None);
        let away = export(&bench.base.join("saves"), &other, &bench.meter);
        assert!(matches!(away, Err(Failure::Away)));
    }
}
