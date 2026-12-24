//! The launch chain: every step proves its result before the next one starts.

pub mod baseline;
pub mod config;
pub mod erss;
pub mod export;
pub mod locate;
pub mod ntfs;
pub mod saves;
pub mod sl2;
pub mod steam;
pub mod tree;
pub mod vdf;
pub mod win;
pub mod zip;

use std::{
    borrow::Cow,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread,
    time::{Duration, Instant, SystemTime},
};

use windows::Win32::{Storage::FileSystem::FILE_SHARE_READ, System::Registry};

use baseline::{Baseline, Depth, Flaw, Meter};
use config::{Profile, Settings};
use erss::{Download, Installed, Standing};
use export::{Export, Place};
use steam::{Game, Session};
use tree::{Change, Tree};
use win::Process;

const KEEP_SAVES: usize = 10;
const KEEP_LOGS: usize = 10;
pub const CONVERGENCE_PAGE: &str = "https://www.nexusmods.com/eldenring/mods/3419";
pub const SEAMLESS_PAGE: &str = "https://github.com/yuiamoroll/EldenRingSeamlessCoopRelease/releases/latest";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Coop,
    Solo,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Locate,
    Steam,
    Verify,
    Save,
    Inject,
    Enter,
}

impl Stage {
    pub const ALL: [Self; 6] =
        [Self::Locate, Self::Steam, Self::Verify, Self::Save, Self::Inject, Self::Enter];
}

/// Warnings the user has chosen to launch past.
#[derive(Clone, Copy, Default, Debug)]
pub struct Waived {
    pub version: bool,
    pub offline: bool,
    pub save: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub mode: Mode,
    pub waived: Waived,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Risk {
    Version,
    Offline,
    Save,
}

/// What a button in a fault message does.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Act {
    Back,
    Retry,
    Waive(Risk),
    /// Record the mod folder as it is now, then launch.
    Trust,
    Settings,
    Open(PathBuf),
    Visit(&'static str),
    Focus(u32),
    Kill(u32),
    /// Search all drives for the mod.
    Search,
    /// Let the user point at the mod.
    Browse,
    /// Look for a download of ERSS.
    FindErss,
    /// Let the user point at that download.
    PickErss,
    /// Unpack it and switch it on.
    InstallErss(Download),
    /// Switch on the copy that is already unpacked.
    UseErss,
    /// Switch ERSS off, then launch.
    WithoutErss,
    /// Export the saves to where they went last time.
    Export,
    /// Export them to this folder, and keep to it from then on.
    ExportTo(PathBuf),
    /// Ask where exports should go.
    AskPlace,
    /// Let the user point at that folder.
    PickPlace,
    /// Show a file in its folder.
    Reveal(PathBuf),
    Leave,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Fault {
    pub title: String,
    pub body: String,
    pub choices: Vec<(Cow<'static, str>, Act)>,
}

impl Fault {
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self { title: title.into(), body: body.into(), choices: Vec::new() }
    }

    pub fn choice(mut self, label: impl Into<Cow<'static, str>>, act: Act) -> Self {
        self.choices.push((label.into(), act));
        self
    }
}

pub enum Event {
    Stage(Stage),
    Detail(String),
    Fault(Fault),
    /// The game has its window and every mod is loaded.
    Entered {
        pid: u32,
        /// What became of ERSS, if it was to come along.
        erss: Option<String>,
    },
    /// The game ended normally.
    Left,
    Cancelled,
}

enum Halt {
    Fault(Fault),
    Cancelled,
}

impl From<Fault> for Halt {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault)
    }
}

type Step<T> = Result<T, Halt>;

/// What me3 is given to load.
struct Loadout {
    profile: PathBuf,
    /// Also in the profile, when it is switched on.
    erss: Option<Installed>,
}

pub struct Patience {
    pub steam: Duration,
    pub game: Duration,
    pub modules: Duration,
    pub window: Duration,
    /// How long the process may take to end once its window is closed.
    pub farewell: Duration,
}

/// Everything the chain takes from the machine it runs on.
pub struct Host {
    /// The `ConvergenceER` folder.
    pub root: PathBuf,
    /// The launcher's own data: logs, save copies, re-recorded baseline.
    pub vault: PathBuf,
    /// `%APPDATA%\EldenRing`
    pub saves: PathBuf,
    pub steam: PathBuf,
    pub me3_logs: PathBuf,
    pub session: fn(&Path) -> Session,
    pub start_steam: fn(&Path) -> io::Result<()>,
    /// Every process that is the game, whoever started it.
    pub running: fn() -> Vec<u32>,
    pub patience: Patience,
}

/// The state shown on the main screen.
#[derive(Clone, PartialEq, Eq)]
pub struct Glance {
    pub session: Session,
    pub game: Option<String>,
    pub mods: String,
    /// ERSS, if it will come along.
    pub erss: Option<String>,
}

fn environment_folder(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

/// The launcher's own data: logs, save copies, re-recorded baseline.
pub fn vault() -> PathBuf {
    environment_folder("LOCALAPPDATA").join("ConvergenceCoopLauncher")
}

pub fn me3_logs() -> PathBuf {
    environment_folder("LOCALAPPDATA").join(r"garyttierney\me3\data\logs")
}

/// Adds a line to the launcher's log.
pub fn note(vault: &Path, line: &str) {
    let path = vault.join("launcher.log");
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > 1 << 20) {
        let _ = fs::rename(&path, path.with_extension("old.log"));
    }
    let opened =
        fs::create_dir_all(vault).and_then(|()| OpenOptions::new().create(true).append(true).open(&path));
    if let Ok(mut file) = opened {
        let _ = writeln!(file, "{}  {line}", win::clock());
    }
}

impl Host {
    /// This machine, with the mod at `root`.
    pub fn at(root: PathBuf) -> Self {
        Self {
            root,
            vault: vault(),
            saves: environment_folder("APPDATA").join("EldenRing"),
            steam: steam::folder().unwrap_or_default(),
            me3_logs: me3_logs(),
            session: steam::session,
            start_steam: steam::start,
            running: || win::pids_named("eldenring.exe"),
            patience: Patience {
                steam: Duration::from_secs(180),
                game: Duration::from_secs(60),
                modules: Duration::from_secs(60),
                window: Duration::from_secs(120),
                farewell: Duration::from_secs(60),
            },
        }
    }

    pub fn settings(&self) -> io::Result<Settings> {
        Settings::load(self.root.join(r"SeamlessCoop\ersc_settings.ini"))
    }

    pub fn erss(&self) -> Standing {
        self.erss_with(steam::find_game(&self.steam).as_ref())
    }

    fn erss_with(&self, game: Option<&Game>) -> Standing {
        erss::standing(&self.vault, &self.root, game.map(|game| folder_of(&game.exe)))
    }

    pub fn glance(&self) -> Glance {
        let baseline = Baseline::load(&self.vault);
        let game = steam::find_game(&self.steam);
        Glance {
            session: (self.session)(&self.steam),
            erss: match self.erss_with(game.as_ref()) {
                Standing::On(copy) => Some(erss::label(copy.version)),
                Standing::Resident(_) => Some(erss::label(None)),
                _ => None,
            },
            game: game.and_then(|game| win::version_of(&game.exe)).map(release),
            mods: if baseline.knows(&self.root) { baseline.label } else { "法魂（新版本）".into() },
        }
    }

    fn note(&self, line: &str) {
        note(&self.vault, line);
    }

    fn profile(&self, mode: Mode) -> PathBuf {
        self.root.join("me3").join(match mode {
            Mode::Coop => "convergence - seamless.me3",
            Mode::Solo => "convergence.me3",
        })
    }

    fn me3(&self, file: &str) -> PathBuf {
        self.root.join(r"me3\Windows").join(file)
    }

    /// Runs the chain, then stays with the game until it ends.
    pub fn launch(&self, request: Request, stop: &AtomicBool, emit: &dyn Fn(Event)) {
        let mode = if request.mode == Mode::Coop { "无缝联机" } else { "单人" };
        let Waived { version, offline, save } = request.waived;
        let ignored: Vec<&str> = [(version, "版本"), (offline, "离线"), (save, "存档")]
            .iter()
            .filter_map(|&(waived, name)| waived.then_some(name))
            .collect();
        let ignored = if ignored.is_empty() {
            String::new()
        } else {
            format!("，已忽略：{}", ignored.join("、"))
        };
        self.note(&format!("启动 法魂 · {mode}{ignored}"));
        let end = match self.chain(request, stop, emit) {
            Ok(()) => Event::Left,
            Err(Halt::Cancelled) => Event::Cancelled,
            Err(Halt::Fault(fault)) => Event::Fault(fault),
        };
        match &end {
            Event::Fault(fault) => {
                self.note(&format!("失败 {}：{}", fault.title, fault.body.replace('\n', " | ")));
            }
            Event::Cancelled => self.note("已取消"),
            _ => self.note("游戏已正常退出"),
        }
        emit(end);
    }

    fn chain(&self, request: Request, stop: &AtomicBool, emit: &dyn Fn(Event)) -> Step<()> {
        let begin = |stage: Stage| -> Step<()> {
            if stop.load(Relaxed) {
                return Err(Halt::Cancelled);
            }
            emit(Event::Stage(stage));
            Ok(())
        };
        let detail = |text: String| {
            self.note(&format!("  {text}"));
            emit(Event::Detail(text));
        };

        begin(Stage::Locate)?;
        let mut baseline = Baseline::load(&self.vault);
        let game = self.locate(&baseline, request, &detail)?;

        begin(Stage::Steam)?;
        let user = self.await_steam(request, stop, &detail)?;

        begin(Stage::Verify)?;
        if let Some(fault) = self.incomplete(&[request.mode]) {
            return Err(fault.into());
        }
        let save = self.save_name(request.mode)?;
        let mut seal = self.verify(&baseline, request.mode, &detail)?;
        let loadout = self.load_out(request.mode, &game, &mut seal, &detail)?;

        begin(Stage::Save)?;
        self.keep_save(user, &save, request, &detail)?;

        begin(Stage::Inject)?;
        let started = Instant::now();
        let (tree, process) = self.inject(&game, &loadout, stop, &detail)?;

        begin(Stage::Enter).inspect_err(|_| tree.kill())?;
        self.await_window(&tree, &process, &loadout, stop, started, &detail)?;
        if request.waived.version
            && let Some(version) = win::version_of(&game.exe)
        {
            // It launched and every mod loaded: stop warning about this version.
            baseline.game = win::dotted(version);
            let _ = baseline.store(&self.vault);
        }
        drop(seal);
        self.note(&format!("已进入游戏，用时 {:.1} 秒", started.elapsed().as_secs_f32()));
        let erss = loadout.erss.as_ref().map(|copy| {
            if arrived(&process, &copy.dll) {
                format!("{} 已载入 · 在游戏里按 Home 打开它的菜单", erss::label(copy.version))
            } else {
                "ERSS 没能载入，这次是原来的画面".into()
            }
        });
        if let Some(news) = &erss {
            self.note(&format!("  {news}"));
        }
        emit(Event::Entered { pid: process.pid, erss });
        self.accompany(&process, &loadout, started)
    }

    // ---- 1. locate ----------------------------------------------------------

    fn locate(&self, baseline: &Baseline, request: Request, detail: &dyn Fn(String)) -> Step<Game> {
        let place = self.root.to_string_lossy().to_lowercase();
        if place.contains("onedrive") || place.contains(r"elden ring\game") {
            return Err(Fault::new(
                "法魂的位置不合适",
                "ConvergenceER 不能放在 OneDrive 或游戏的 Game 文件夹里，请移到同一磁盘的独立文件夹。",
            )
            .choice("打开所在位置", Act::Open(self.root.clone()))
            .choice("返回", Act::Back)
            .into());
        }
        self.refuse_running_game()?;
        if self.steam.as_os_str().is_empty() {
            return Err(Fault::new(
                "没有找到 Steam",
                "注册表里没有 Steam 的安装记录。请先安装并登录 Steam，再重新打开启动器。",
            )
            .choice("返回", Act::Back)
            .into());
        }
        let game = steam::find_game(&self.steam).ok_or_else(|| {
            Fault::new(
                "没有找到《艾尔登法环》",
                "Steam 的所有库里都没有可用的安装，请先在 Steam 里安装游戏。",
            )
            .choice("重试", Act::Retry)
            .choice("返回", Act::Back)
        })?;
        if game.unsettled() {
            return Err(Fault::new(
                "Steam 正在更新法环",
                "游戏文件正在改动，现在启动会加载到半新半旧的内容。等 Steam 完成后再试。",
            )
            .choice("重试", Act::Retry)
            .choice("返回", Act::Back)
            .into());
        }
        let layers = r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers";
        let elevated = [Registry::HKEY_CURRENT_USER, Registry::HKEY_LOCAL_MACHINE]
            .into_iter()
            .filter_map(|root| win::reg_str(root, layers, &game.exe.to_string_lossy()))
            .any(|flags| flags.to_string_lossy().contains("RUNASADMIN"));
        if elevated {
            return Err(Fault::new(
                "游戏被设成了以管理员身份运行",
                "这会让 mod 无法注入。请在 eldenring.exe 的 属性 › 兼容性 里取消勾选。",
            )
            .choice("打开游戏目录", Act::Open(folder_of(&game.exe)))
            .choice("重试", Act::Retry)
            .choice("返回", Act::Back)
            .into());
        }
        let version = win::version_of(&game.exe);
        let found = version.map(win::dotted).unwrap_or_default();
        if found != baseline.game && !request.waived.version {
            return Err(Fault::new(
                "游戏版本变了",
                format!(
                    "现在是 {found}，而当前的 mod 只在 {} 上确认可用。\n法环更新后，mod 通常要等作者适配，强行启动可能闪退。",
                    baseline.game
                ),
            )
            .choice("仍然启动", Act::Waive(Risk::Version))
            .choice("返回", Act::Back)
            .into());
        }
        detail(format!("法环 {}", version.map(release).unwrap_or_default()));
        Ok(game)
    }

    /// Never ends a running game by itself: that could cost a save.
    fn refuse_running_game(&self) -> Step<()> {
        if let Some(pid) = (self.running)().first().copied() {
            let settled = Process::open(pid).is_none_or(|p| p.age() > Duration::from_secs(30));
            return Err(if win::front_of(pid).is_some() {
                Fault::new("游戏已经在运行", "为了不损坏存档，启动器不会强制关闭它。")
                    .choice("切换到游戏", Act::Focus(pid))
                    .choice("返回", Act::Back)
            } else if settled {
                lingering(pid)
            } else {
                Fault::new("游戏正在启动", "已经有一个 eldenring.exe 正在加载，请稍等。")
                    .choice("重试", Act::Retry)
                    .choice("返回", Act::Back)
            }
            .into());
        }
        if !win::pids_named("start_protected_game.exe").is_empty() {
            return Err(Fault::new(
                "原版游戏正在启动",
                "检测到带反作弊的官方启动程序。请先退出原版游戏，再从这里启动。",
            )
            .choice("重试", Act::Retry)
            .choice("返回", Act::Back)
            .into());
        }
        Ok(())
    }

    // ---- 2. steam -----------------------------------------------------------

    fn await_steam(&self, request: Request, stop: &AtomicBool, detail: &dyn Fn(String)) -> Step<u32> {
        let deadline = Instant::now() + self.patience.steam;
        let (mut started, mut asked) = (false, false);
        loop {
            match (self.session)(&self.steam) {
                Session::Online(user) => {
                    if started {
                        // Sign-in is recorded slightly before Steam answers API calls.
                        thread::sleep(Duration::from_millis(1500));
                    }
                    detail("Steam 已在线".into());
                    return Ok(user);
                }
                Session::Offline(user) => {
                    if request.mode == Mode::Coop && !request.waived.offline {
                        return Err(Fault::new(
                            "Steam 处于离线模式",
                            "无缝联机需要 Steam 在线。请在 Steam 菜单里选择“进入在线模式”。",
                        )
                        .choice("重试", Act::Retry)
                        .choice("仍然启动", Act::Waive(Risk::Offline))
                        .choice("返回", Act::Back)
                        .into());
                    }
                    detail("Steam 离线模式".into());
                    return Ok(user);
                }
                Session::Absent if !started => {
                    started = true;
                    detail("正在打开 Steam".into());
                    (self.start_steam)(&self.steam).map_err(|e| {
                        Fault::new("Steam 打不开", format!("请手动启动 Steam 后重试。\n{}", win::reason(&e)))
                            .choice("重试", Act::Retry)
                            .choice("返回", Act::Back)
                    })?;
                }
                Session::Absent => {}
                Session::SignedOut => {
                    if !asked {
                        asked = true;
                        detail("等待 Steam 登录".into());
                    }
                }
            }
            if Instant::now() > deadline {
                return Err(Fault::new(
                    "Steam 还没有登录",
                    "等了很久也没有等到登录完成。请在 Steam 窗口里登录，然后重试。",
                )
                .choice("重试", Act::Retry)
                .choice("返回", Act::Back)
                .into());
            }
            pause(stop, Duration::from_millis(300))?;
        }
    }

    // ---- 3. verify ----------------------------------------------------------

    /// The save file this mode will write, after making sure it is not one that
    /// belongs to the unmodded game.
    fn save_name(&self, mode: Mode) -> Step<String> {
        if mode == Mode::Solo {
            return match Profile::load(&self.profile(mode)) {
                Ok(Profile { savefile: Some(name), .. }) => Ok(name),
                _ => Err(self.damaged_config("me3 配置里没有指定独立存档，单人模式会写进原版存档。").into()),
            };
        }
        let settings = self
            .settings()
            .map_err(|e| self.damaged_config(&format!("读不到 ersc_settings.ini：{}", win::reason(&e))))?;
        let password = settings.get("cooppassword").unwrap_or_default();
        if password.is_empty() {
            return Err(Fault::new(
                "还没有设置联机密码",
                "无缝联机靠密码匹配同伴，和朋友填一样的密码才能进入同一个世界。",
            )
            .choice("去设置", Act::Settings)
            .choice("返回", Act::Back)
            .into());
        }
        let extension = settings.get("save_file_extension").unwrap_or_default();
        if ["", "sl2", "co2"].iter().any(|own| extension.eq_ignore_ascii_case(own)) {
            return Err(self
                .damaged_config(&format!(
                    "save_file_extension 现在是“{extension}”，法魂会写进原版游戏的存档并损坏它。\n请改回 cnvco2。"
                ))
                .into());
        }
        Ok(format!("ER0000.{extension}"))
    }

    fn damaged_config(&self, body: &str) -> Fault {
        Fault::new("配置有问题", body)
            .choice("打开文件夹", Act::Open(self.root.clone()))
            .choice("重试", Act::Retry)
            .choice("返回", Act::Back)
    }

    /// Everything a launch executes, and the profile that lists it.
    fn links(&self, mode: Mode) -> Vec<PathBuf> {
        let profile = self.profile(mode);
        let mut links = required(&profile);
        links.push(profile);
        links.extend(["me3.exe", "me3-launcher.exe", "me3_mod_host.dll"].map(|name| self.me3(name)));
        links
    }

    /// Opens every link of the chain in a way that denies writing and deleting,
    /// then checks contents. While the returned handles live, what was checked
    /// is what gets executed.
    fn verify(&self, baseline: &Baseline, mode: Mode, detail: &dyn Fn(String)) -> Step<Vec<File>> {
        let mut seal = Vec::new();
        for link in self.links(mode) {
            match lock(&link) {
                Ok(file) => seal.push(file),
                // Reported below, by name.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(Fault::new(
                        "mod 文件正被占用",
                        format!("{}\n{}\n如果法魂正在更新，请等它完成。", link.display(), win::reason(&e)),
                    )
                    .choice("重试", Act::Retry)
                    .choice("返回", Act::Back)
                    .into());
                }
            }
        }
        // Playing alone does without Seamless Co-op, installed or not.
        let relevant = |path: &str| mode == Mode::Coop || !path.starts_with("SeamlessCoop/");
        let flaws = baseline.check(&self.root, Depth::Swift, &Meter::default(), relevant);
        if let Some(fault) = self.flawed(baseline, &flaws, &[mode]) {
            return Err(fault.into());
        }
        // Windows looks for DLLs beside the program first, so anything extra in
        // me3's own folder could pose as a system library.
        let strangers = baseline.strangers(&self.root, "me3/Windows");
        if !strangers.is_empty() {
            let names: Vec<&str> = strangers.iter().map(String::as_str).collect();
            return Err(Fault::new(
                "me3 目录里有陌生文件",
                format!("{}\n它们可能冒充系统组件被一起加载。如果不是你放的，请删掉。", listing(&names)),
            )
            .choice("打开文件夹", Act::Open(self.root.join(r"me3\Windows")))
            .choice("信任现在的文件", Act::Trust)
            .choice("返回", Act::Back)
            .into());
        }
        detail(format!("{} 个文件齐全", baseline.entries.len()));
        Ok(seal)
    }

    /// The mod's own profile or, with ERSS switched on, a copy that lists it too.
    /// Without ERSS nothing about the launch is any different.
    fn load_out(
        &self,
        mode: Mode,
        game: &Game,
        seal: &mut Vec<File>,
        detail: &dyn Fn(String),
    ) -> Step<Loadout> {
        let stock = self.profile(mode);
        let copy = match self.erss_with(Some(game)) {
            Standing::On(copy) => copy,
            Standing::Lost(dll) => {
                let body = format!(
                    "{}\n它的开关还开着，文件却不在了，多半是被杀毒软件隔离：请恢复它，并把 ConvergenceER 加入排除项。",
                    dll.display()
                );
                return Err(Fault::new("ERSS 不见了", body)
                    .choice("不带它启动", Act::WithoutErss)
                    .choice("重新安装", Act::FindErss)
                    .choice("返回", Act::Back)
                    .into());
            }
            Standing::Absent | Standing::Off(_) | Standing::Resident(_) => {
                return Ok(Loadout { profile: stock, erss: None });
            }
        };
        match self.extend(&stock, &copy.dll, seal) {
            Ok(profile) => {
                detail(format!("带上 {}", erss::label(copy.version)));
                Ok(Loadout { profile, erss: Some(copy) })
            }
            Err(e) => Err(Fault::new("ERSS 接不上", win::reason(&e))
                .choice("不带它启动", Act::WithoutErss)
                .choice("重试", Act::Retry)
                .choice("返回", Act::Back)
                .into()),
        }
    }

    /// Writes a copy of the profile that also lists `dll`, and seals both.
    fn extend(&self, stock: &Path, dll: &Path, seal: &mut Vec<File>) -> io::Result<PathBuf> {
        let dir = self.vault.join("session");
        fs::create_dir_all(&dir)?;
        // Under the same name, since me3 files its logs by it.
        let profile = dir.join(stock.file_name().unwrap_or_default());
        fs::write(&profile, config::extended(&fs::read_to_string(stock)?, &folder_of(stock), dll))?;
        seal.extend([lock(&profile)?, lock(dll)?]);
        Ok(profile)
    }

    /// What to say about files that differ from the baseline, if any do.
    ///
    /// Only a file the launch itself needs is a dead end. Anything else may
    /// simply be how a newer version of the mod looks, which the user can accept.
    pub fn flawed(&self, baseline: &Baseline, flaws: &[(&str, Flaw)], modes: &[Mode]) -> Option<Fault> {
        if let Some(fault) = self.incomplete(modes) {
            return Some(fault);
        }
        if flaws.is_empty() {
            return None;
        }
        let fault = if baseline.knows(&self.root) {
            let names: Vec<&str> = flaws.iter().map(|(path, _)| *path).collect();
            let body = format!("{}\n如果不是你改的，请用法魂官方启动器修复。", listing(&names));
            Fault::new("mod 文件有变化", body)
                .choice("打开文件夹", Act::Open(self.root.clone()))
                .choice("信任现在的文件", Act::Trust)
        } else {
            let body = format!(
                "你装的和记录里的“{}”不是同一个版本，有 {} 个文件不同。\n记录一次现在的文件，以后就按它来核对。",
                baseline.label,
                flaws.len()
            );
            Fault::new("这个版本的法魂还没有记录过", body).choice("记录并继续", Act::Trust)
        };
        Some(fault.choice("返回", Act::Back))
    }

    /// Names the links that are gone, if any are.
    fn incomplete(&self, modes: &[Mode]) -> Option<Fault> {
        let mut gone: Vec<String> = modes
            .iter()
            .flat_map(|&mode| self.links(mode))
            .filter(|link| !link.is_file())
            .map(|link| link.strip_prefix(&self.root).unwrap_or(&link).to_string_lossy().replace('\\', "/"))
            .collect();
        if gone.is_empty() {
            return None;
        }
        gone.sort_unstable();
        gone.dedup();
        let names: Vec<&str> = gone.iter().map(String::as_str).collect();
        let seamless = names.iter().any(|name| name.starts_with("SeamlessCoop/"));
        let hint = if seamless {
            "没装过无缝联机的话，请下载后把里面的 SeamlessCoop 文件夹放进 ConvergenceER。\n装过的话，多半是被杀毒软件隔离了：恢复它，并把 ConvergenceER 加入排除项。"
        } else {
            "多半是被杀毒软件隔离了：请恢复它，并把 ConvergenceER 加入排除项。"
        };
        let mut fault = Fault::new("mod 文件缺失", format!("{}\n{hint}", listing(&names)));
        if seamless {
            fault = fault.choice("下载无缝联机", Act::Visit(SEAMLESS_PAGE));
        }
        let fault = fault
            .choice("打开文件夹", Act::Open(self.root.clone()))
            .choice("重试", Act::Retry)
            .choice("返回", Act::Back);
        Some(fault)
    }

    // ---- 4. save ------------------------------------------------------------

    fn keep_save(&self, user: u32, name: &str, request: Request, detail: &dyn Fn(String)) -> Step<()> {
        let id = steam::id64(user).to_string();
        let shelf = self.shelf().join(&id);
        let kept = saves::keep(&self.saves.join(&id), name, &shelf, KEEP_SAVES);
        let (title, body) = match kept {
            Ok(saves::Kept::Nothing) => {
                detail("还没有存档，将创建新角色".into());
                return Ok(());
            }
            Ok(saves::Kept::Same) => {
                detail("存档与上次备份一致".into());
                return Ok(());
            }
            Ok(saves::Kept::Stored(_)) => {
                detail("存档已备份".into());
                return Ok(());
            }
            Err(failure) if request.waived.save => {
                self.note(&format!("  跳过备份 {failure:?}"));
                return Ok(());
            }
            Err(saves::Failure::Damaged) => (
                "存档看起来损坏了",
                format!("{name} 的内容不是有效存档。以前的备份都还在，可以从备份文件夹里拷回来。"),
            ),
            Err(saves::Failure::Io(e)) => ("存档没能备份", win::reason(&e)),
        };
        Err(Fault::new(title, body)
            .choice("打开备份文件夹", Act::Open(self.shelf()))
            .choice("仍然启动", Act::Waive(Risk::Save))
            .choice("返回", Act::Back)
            .into())
    }

    pub fn shelf(&self) -> PathBuf {
        self.vault.join("saves")
    }

    /// Packs all saves into one archive at `place`, and keeps to that place.
    /// The game may be running.
    pub fn export(&self, place: &Place, meter: &Meter) -> Result<Export, export::Failure> {
        let (started, live) = (Instant::now(), !(self.running)().is_empty());
        let result = export::export(&self.saves, place, meter).map(|export| Export { live, ..export });
        match &result {
            Ok(Export { path, bytes, saves, .. }) => {
                let (size, time) = (*bytes as f64 / 1e6, started.elapsed().as_secs_f32());
                let place = path.display();
                self.note(&format!("导出存档 {place}：{saves} 份，{size:.1} MB，用时 {time:.2} 秒"));
                if let Err(e) = Place::new(folder_of(path)).remember(&self.vault) {
                    self.note(&format!("  没能记住导出位置：{e}"));
                }
            }
            Err(failure) => self.note(&format!("导出存档 {}：{failure:?}", place.dir.display())),
        }
        result
    }

    // ---- 5. inject ----------------------------------------------------------

    /// Starts me3 directly, follows its process tree to the game, and returns
    /// once every DLL the profile insists on is loaded there.
    fn inject(
        &self,
        game: &Game,
        loadout: &Loadout,
        stop: &AtomicBool,
        detail: &dyn Fn(String),
    ) -> Step<(Tree, Process)> {
        let started = Instant::now();
        let me3 = self.me3("me3.exe");
        let unstartable = |e: io::Error| {
            Fault::new("me3 无法启动", format!("{}\n{}", me3.display(), win::reason(&e)))
                .choice("重试", Act::Retry)
                .choice("返回", Act::Back)
        };
        // A full disk costs the log, not the launch.
        let output = self.console_log().or_else(|_| File::create("NUL")).map_err(unstartable)?;
        // The checked game is the one started, and official matchmaking stays
        // off, whatever a stray me3.toml says.
        let args = [
            OsStr::new("launch"),
            OsStr::new("--game"),
            OsStr::new("eldenring"),
            OsStr::new("--exe"),
            game.exe.as_os_str(),
            OsStr::new("--profile"),
            loadout.profile.as_os_str(),
            OsStr::new("--online=false"),
        ];
        let tree = Tree::spawn(&me3, &args, &folder_of(&me3), &output).map_err(unstartable)?;
        let halted = || {
            if stop.load(Relaxed) {
                tree.kill();
                return true;
            }
            false
        };

        detail("等待游戏进程".into());
        let process = loop {
            if halted() {
                return Err(Halt::Cancelled);
            }
            match tree.next(Duration::from_millis(100)) {
                Change::Born(pid) => {
                    let ours = win::image_of(pid).is_some_and(|image| win::same_file(&image, &game.exe));
                    if ours && let Some(process) = Process::open(pid) {
                        break process;
                    }
                }
                Change::Empty => {
                    return Err(self.collapse(loadout, started, "me3 没能把游戏启动起来。".into()).into());
                }
                Change::Died(_) | Change::Quiet => {}
            }
            if started.elapsed() > self.patience.game {
                tree.kill();
                return Err(self
                    .collapse(loadout, started, "等了很久，游戏进程一直没有出现。".into())
                    .into());
            }
        };

        let mut wanted = required(&loadout.profile);
        wanted.push(self.me3("me3_mod_host.dll"));
        let (total, begun) = (wanted.len(), Instant::now());
        let (mut shown, mut told) = (usize::MAX, false);
        loop {
            if halted() {
                return Err(Halt::Cancelled);
            }
            if let Some(code) = process.exited() {
                return Err(self
                    .collapse(loadout, started, format!("游戏在载入 mod 时退出，{}。", explain(code)))
                    .into());
            }
            let loaded = process.modules();
            wanted.retain(|want| !holds(&loaded, want));
            if shown != wanted.len() {
                shown = wanted.len();
                detail(format!("mod 模块 {} / {total}", total - shown));
            }
            if wanted.is_empty() {
                return Ok((tree, process));
            }
            let held = held_up(process.pid, &mut told, detail);
            if !held && begun.elapsed() > self.patience.modules {
                let names: Vec<&str> = wanted.iter().filter_map(|p| p.file_name()?.to_str()).collect();
                return Err(Fault::new(
                    "mod 没有全部载入",
                    format!(
                        "游戏已经打开，但缺少：{}\n继续玩可能损坏存档，建议结束游戏后重试。",
                        names.join("、")
                    ),
                )
                .choice("结束游戏", Act::Kill(process.pid))
                .choice("查看日志", Act::Open(self.logs()))
                .choice("返回", Act::Back)
                .into());
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    // ---- 6. enter -----------------------------------------------------------

    fn await_window(
        &self,
        tree: &Tree,
        process: &Process,
        loadout: &Loadout,
        stop: &AtomicBool,
        started: Instant,
        detail: &dyn Fn(String),
    ) -> Step<()> {
        let (begun, mut told) = (Instant::now(), false);
        while win::window_of(process.pid).is_none() {
            if let Some(code) = process.exited() {
                return Err(self
                    .collapse(loadout, started, format!("游戏在打开窗口前退出，{}。", explain(code)))
                    .into());
            }
            // Every mod is in place; a slow window is not a failure.
            if !held_up(process.pid, &mut told, detail) && begun.elapsed() > self.patience.window {
                break;
            }
            pause(stop, Duration::from_millis(200)).inspect_err(|_| tree.kill())?;
        }
        Ok(())
    }

    // ---- afterwards ---------------------------------------------------------

    /// Stays with the game until it ends.
    fn accompany(&self, process: &Process, loadout: &Loadout, started: Instant) -> Step<()> {
        let (mut seen, mut closed) = (false, None);
        let code = loop {
            if let Some(code) = process.ended_within(Duration::from_millis(500)) {
                break code;
            }
            if win::window_of(process.pid).is_some() {
                (seen, closed) = (true, None);
            } else if seen {
                let since: Instant = *closed.get_or_insert_with(Instant::now);
                if since.elapsed() > self.patience.farewell {
                    return Err(lingering(process.pid).into());
                }
            }
        };
        if code != 0 {
            self.note(&format!("  游戏进程结束，退出码 {code:#x}"));
        }
        // With mods loaded the game often trips over its own shutdown code.
        // Once the player has closed the window, that is not a crash.
        if crashed(code) && closed.is_none() {
            return Err(self
                .collapse(loadout, started, format!("游戏运行中崩溃，{}。", explain(code)))
                .into());
        }
        Ok(())
    }

    // ---- diagnosis ----------------------------------------------------------

    fn logs(&self) -> PathBuf {
        self.vault.join("logs")
    }

    /// Where me3's own output goes. Old ones are dropped.
    fn console_log(&self) -> io::Result<File> {
        let dir = self.logs();
        fs::create_dir_all(&dir)?;
        let mut old: Vec<PathBuf> = fs::read_dir(&dir)?.filter_map(|e| Some(e.ok()?.path())).collect();
        old.sort_unstable();
        for path in old.iter().rev().skip(KEEP_LOGS - 1) {
            let _ = fs::remove_file(path);
        }
        File::create(dir.join(format!("me3-{}.log", win::stamp())))
    }

    /// Explains a game that is gone, quoting what me3 had to say.
    fn collapse(&self, loadout: &Loadout, started: Instant, what: String) -> Fault {
        let since = SystemTime::now() - started.elapsed() - Duration::from_secs(2);
        let own = newest(&self.logs(), since);
        let me3 = loadout.profile.file_stem().and_then(|name| newest(&self.me3_logs.join(name), since));
        let quote = [&me3, &own]
            .into_iter()
            .flatten()
            .find_map(|path| last_error(path))
            .map(|line| format!("\n{line}"))
            .unwrap_or_default();
        let foreign = steam::find_game(&self.steam)
            .map(|game| intruders(&folder_of(&game.exe)))
            .filter(|names| !names.is_empty())
            .map(|names| format!("\n游戏目录里有其他注入工具：{}，可能冲突。", names.join("、")))
            .unwrap_or_default();
        let title = "没能进入交界地";
        let mut fault = match &loadout.erss {
            Some(_) => {
                let hint = "\n这次带着 ERSS。先不带它试一次，就知道是不是它的缘故。";
                Fault::new(title, format!("{what}{quote}{foreign}{hint}"))
                    .choice("不带 ERSS 重试", Act::WithoutErss)
            }
            None => Fault::new(title, format!("{what}{quote}{foreign}")),
        };
        fault = fault.choice("重试", Act::Retry);
        if let Some(log) = me3.or(own) {
            fault = fault.choice("查看日志", Act::Open(log));
        }
        fault.choice("返回", Act::Back)
    }
}

/// The version players know. Since 1.10 the executable counts from 2.0, so
/// patch 1.17.2 ships as 2.7.2.0.
fn release(v: win::Version) -> String {
    let minor = if v[0] == 2 { v[1] + 10 } else { v[1] };
    format!("1.{minor}.{}", v[2])
}

fn folder_of(file: &Path) -> PathBuf {
    file.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// Opens a file so that it can be read, but neither changed nor replaced.
fn lock(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(path)
}

/// The DLLs without which the mod is not whole.
fn required(profile: &Path) -> Vec<PathBuf> {
    let natives = Profile::load(profile).map(|profile| profile.natives).unwrap_or_default();
    natives.into_iter().filter(|native| !native.optional).map(|native| native.path).collect()
}

/// Whether a list of loaded modules contains this very file.
fn holds(modules: &[PathBuf], dll: &Path) -> bool {
    let named = |have: &Path| matches!((have.file_name(), dll.file_name()), (Some(a), Some(b)) if a.eq_ignore_ascii_case(b));
    modules.iter().any(|have| named(have) && win::same_file(have, dll))
}

/// Whether an optional DLL made it. me3 has tried all of them before the game
/// opens its window, so one look is enough, once there is a list to look at.
fn arrived(process: &Process, dll: &Path) -> bool {
    let list = (0..20).find_map(|_| {
        let modules = process.modules();
        if modules.is_empty() {
            thread::sleep(Duration::from_millis(50));
        }
        (!modules.is_empty()).then_some(modules)
    });
    list.is_some_and(|modules| holds(&modules, dll))
}

/// A game that closed its window but will not end by itself.
fn lingering(pid: u32) -> Fault {
    Fault::new(
        "游戏没有完全退出",
        format!("窗口已经关闭，但后台还留着 eldenring.exe（PID {pid}）。\n不结束它，就没法再次启动。"),
    )
    .choice("结束残留进程", Act::Kill(pid))
    .choice("返回", Act::Back)
}

/// Whether a mod's message box is waiting for an answer. The game may be unable
/// to go on until then, so the box is brought forward, once.
fn held_up(pid: u32, told: &mut bool, detail: &dyn Fn(String)) -> bool {
    let Some(dialog) = win::dialog_of(pid) else {
        return false;
    };
    if !*told {
        *told = true;
        detail("有个 mod 弹出了提示，请先确认".into());
        win::bring_to_front(dialog);
    }
    true
}

fn pause(stop: &AtomicBool, time: Duration) -> Step<()> {
    if stop.load(Relaxed) {
        return Err(Halt::Cancelled);
    }
    thread::sleep(time);
    Ok(())
}

/// The first few names, and how many more there are.
fn listing(names: &[&str]) -> String {
    const SHOWN: usize = 3;
    let mut text = names[..names.len().min(SHOWN)].join("\n");
    if names.len() > SHOWN {
        text += &format!("\n……共 {} 个文件", names.len());
    }
    text
}

/// Exit codes in the NTSTATUS error range come from exceptions, not from quitting.
fn crashed(code: u32) -> bool {
    code >= 0x8000_0000
}

fn explain(code: u32) -> String {
    let meaning = match code {
        0xC000_0005 => "内存访问冲突",
        0xC000_0374 => "堆损坏",
        0xC000_0409 => "程序主动中止",
        0xC000_0135 | 0xC000_0139 => "缺少系统组件",
        0xE06D_7363 => "未处理的 C++ 异常",
        _ => return format!("退出码 {code:#x}"),
    };
    format!("{meaning}（{code:#x}）")
}

/// Proxy DLLs that other loaders and overlays drop next to the game.
fn intruders(game: &Path) -> Vec<&'static str> {
    ["dinput8.dll", "dxgi.dll", "d3d12.dll", "version.dll", "winmm.dll", "winhttp.dll"]
        .into_iter()
        .filter(|name| game.join(name).is_file())
        .collect()
}

fn newest(dir: &Path, since: SystemTime) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        })
        .filter(|(time, _)| *time >= since)
        .max()
        .map(|(_, path)| path)
}

/// The last line me3 marked as an error, without colour codes and tracing noise.
fn last_error(path: &Path) -> Option<String> {
    let reader = BufReader::new(File::open(path).ok()?);
    let line = reader
        .split(b'\n')
        .map_while(Result::ok)
        .map(|line| plain(&String::from_utf8_lossy(&line)))
        .filter(|line| line.trim_start().starts_with("ERROR") || line.starts_with("Error:"))
        .last()?;
    let text = match line.split_once("error=") {
        Some((_, reason)) => reason,
        None => line.trim_start().trim_start_matches("ERROR"),
    };
    let mut text: String = text.trim().chars().take(160).collect();
    text.insert_str(0, "me3：");
    Some(text)
}

fn plain(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut chars = line.trim_end().chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            chars.by_ref().find(|c| c.is_ascii_alphabetic());
        } else {
            text.push(c);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_the_reason_out_of_a_coloured_me3_log() {
        let path = std::env::temp_dir().join(format!("gate-log-{}.log", std::process::id()));
        let log = " INFO run: me3_launcher: Launcher started\n\
            \u{1b}[31mERROR\u{1b}[0m run: me3_launcher::steam: \u{1b}[3merror\u{1b}[0m=Steam is required to run this game\n\
            \u{1b}[32m INFO\u{1b}[0m done\n";
        fs::write(&path, log).unwrap();
        assert_eq!(last_error(&path).unwrap(), "me3：Steam is required to run this game");
        fs::write(&path, " INFO nothing wrong here\n").unwrap();
        assert_eq!(last_error(&path), None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn versions_read_like_the_patch_notes() {
        assert_eq!(release([2, 7, 2, 0]), "1.17.2");
        assert_eq!(release([1, 9, 1, 0]), "1.9.1");
    }

    #[test]
    fn quitting_is_not_a_crash() {
        assert!(!crashed(0));
        assert!(!crashed(1), "ended from Task Manager");
        assert!(crashed(0xC000_0005));
    }
}
