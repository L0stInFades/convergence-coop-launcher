//! What the launcher shows, and how it reacts.

use std::{
    borrow::Cow,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::Ordering::Relaxed,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::ScreenToClient,
        UI::{
            Input::KeyboardAndMouse::*,
            Shell::FOLDERID_Desktop,
            WindowsAndMessaging::{
                DestroyWindow, GetClientRect, GetCursorPos, IsIconic, PostMessageW, SW_MINIMIZE, SW_RESTORE,
                ShowWindow, WM_APP,
            },
        },
    },
    core::Result,
};

use super::{
    clipboard,
    paint::{Align, Ink, Paint, Style, Tone, Type},
    render::{Frame, Gpu, Title},
};
use crate::engine::{
    self, Act, CONVERGENCE_PAGE, Event, Fault, Glance, Host, Mode, Request, Risk, SEAMLESS_PAGE, Stage,
    Waived,
    baseline::{Baseline, Depth, Meter},
    config::{Settings, password_char},
    erss::{self, Download, Installed, Standing},
    export::{Export, Failure, Place},
    locate::{self, Places},
    steam::{self, Session},
    win,
};

/// Interface size in dips. The title art fills the upper 1280x720.
pub const SIZE: (f32, f32) = (1280.0, 768.0);
/// Height of the area that drags the window.
pub const GRIP: f32 = 170.0;
const X: f32 = SIZE.0 / 2.0;

const LEAD: Style = Style::song(23.0, 600, 7.0);
const ITEM: Style = Style::song(18.0, 600, 5.0);
const HEADING: Style = Style::song(24.0, 600, 6.0);
const BODY: Style = Style::song(14.5, 400, 0.5);
const LABEL: Style = Style::song(16.0, 600, 2.0);
const NOTE: Style = Style::song(12.5, 400, 1.0);
const PATH: Style = Style::song(13.5, 400, 0.3);
const MARK: Style = Style::song(11.5, 600, 1.0);
const CAPS: Style = Style::capitals(10.5, 4.5);

const IVORY: Ink = Ink::hex(0xF1E8D2);
const GOLD: Ink = Ink::hex(0xE0BC7A);
const DIM: Ink = Ink::hex(0xA39A86);
const CYAN: Ink = Ink::hex(0x86D3DF);
const EMBER: Ink = Ink::hex(0xE8875C);
const NIGHT: Ink = Ink::hex(0x02040A);

const MENU: [(&str, &str); 6] = [
    ("踏入交界地", "法魂 · 无缝联机，与填了同一密码的朋友同行"),
    ("独自启程", "法魂 · 单人，存档与联机分开"),
    ("导出存档", "把全部角色收进一个压缩包，带走或者留底"),
    ("设置", "联机密码与规则、画面增强，以及法魂的位置"),
    ("校验文件", "逐字节核对全部 mod 文件"),
    ("离开", "关闭启动器"),
];
const EXPORT: usize = 2;

const SWITCHES: [(&str, &str, &str); 3] = [
    ("allow_invaders", "允许入侵", "陌生玩家可以不请自来，闯进你的世界与你交战"),
    ("death_debuffs", "死亡惩罚", "死亡会积累减益，坐赐福才能解除"),
    ("allow_summons", "允许骨灰", "联机时也能召唤骨灰助战"),
];
/// Rows of the settings form. The switches come right after the password.
const PASSWORD: usize = 0;
const ERSS: usize = 4;
const PLACE: usize = 5;
const MORE: usize = 6;
const DONE: usize = 7;
const PASSWORD_LIMIT: usize = 64;

/// As many characters of an export as there is room for.
const ROSTER: usize = 6;

const PLAYING: [&str; 2] = ["切换到游戏", "关闭启动器"];

pub enum Input {
    Key(VIRTUAL_KEY),
    Char(char),
    Move(f32, f32),
    Press(f32, f32),
    Leave,
    Focus(bool),
    /// A drive was plugged in or taken away.
    Drives,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Menu,
    Busy,
    Notice,
    Form,
    Playing,
}

enum Report {
    /// Title art for the device with this serial number.
    Title(u32, Option<Title>),
    Glance(Glance),
    Chain(Event),
    /// Where the search found the mod.
    Found(Option<PathBuf>),
    /// Something went well and is worth reading.
    Fine(Fault),
    Trusted(io::Result<()>),
    /// ERSS has been unpacked and switched on.
    Installed(io::Result<Installed>),
    /// What came of an export to this place.
    Exported(Place, std::result::Result<Export, Failure>),
    /// The drive an export was waiting for is there.
    Reachable,
}

/// Hands results from worker threads to the window's thread.
#[derive(Clone)]
struct Mail {
    sender: Sender<Report>,
    window: isize,
}

impl Mail {
    fn send(&self, report: Report) {
        if self.sender.send(report).is_ok() {
            let window = HWND(self.window as *mut _);
            let _ = unsafe { PostMessageW(Some(window), WM_APP, WPARAM(0), LPARAM(0)) };
        }
    }
}

#[derive(Clone, Copy)]
enum Task {
    Launch(Request),
    Audit,
}

/// What the meter of a running task counts.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Unit {
    #[default]
    Bytes,
    Files,
    /// Gone in a moment. Where they go says more than how many there are.
    Saves,
}

#[derive(Default)]
struct Busy {
    heading: &'static str,
    detail: String,
    /// A launch goes by stages instead of the meter.
    stage: Option<(Stage, Option<Instant>)>,
    meter: Arc<Meter>,
    unit: Unit,
}

/// What an export holds, and what it is called.
struct Ledger {
    /// Name, level, time played, and way of playing of each character.
    rows: Vec<[String; 4]>,
    file: String,
}

struct Notice {
    fault: Fault,
    grim: bool,
    ledger: Option<Ledger>,
    /// Height of the wrapped body, known once it has been drawn.
    body: f32,
}

#[derive(Default)]
struct Form {
    /// Absent without Seamless Co-op, which playing alone does not take.
    settings: Option<Settings>,
    password: String,
    caret: usize,
    touched: Option<Instant>,
    dirty: bool,
    erss: Standing,
}

struct Slot {
    x: f32,
    y: f32,
    half: (f32, f32),
}

impl Slot {
    fn holds(&self, (x, y): (f32, f32)) -> bool {
        (x - self.x).abs() <= self.half.0 && (y - self.y).abs() <= self.half.1
    }
}

/// Everything that eases toward a target instead of jumping there.
#[derive(Default)]
struct Motion {
    time: f32,
    /// Seconds since the current view came up.
    age: f32,
    flow: f32,
    reveal: f32,
    surge: f32,
    progress: f32,
    track: f32,
    nodes: f32,
    fault: f32,
    flash: f32,
    band: [f32; 4],
    band_on: f32,
    panel: [f32; 4],
    panel_on: f32,
    sway: [f32; 2],
    views: [f32; 5],
    lit: [f32; DONE + 1],
}

fn ease(value: &mut f32, target: f32, rate: f32, dt: f32) {
    *value += (target - *value) * (1.0 - (-rate * dt).exp());
}

pub struct App {
    window: HWND,
    refresh: u32,
    places: Arc<Places>,
    /// Absent until the mod is found.
    host: Option<Arc<Host>>,
    inbox: Receiver<Report>,
    mail: Mail,
    letters: Rc<Type>,
    device: Option<(Gpu, Paint)>,
    /// Frames in a row that could not be drawn.
    failures: u32,
    serial: u32,
    /// The mod's title art is on its way, so the current picture fades out.
    loading: bool,
    /// Title art that has arrived. There may turn out to be none.
    arrived: Option<Option<Title>>,

    view: View,
    /// When this view came up.
    shown: Instant,
    cursor: usize,
    menu_cursor: usize,
    glance: Option<Glance>,
    busy: Busy,
    notice: Notice,
    form: Form,
    task: Task,
    /// Where exports go, once that is settled.
    place: Option<Place>,
    /// An export that is done, while the light is still on its way.
    done: Option<Export>,
    /// Process id of the game this launcher started.
    game: Option<u32>,
    /// What became of ERSS there.
    news: Option<String>,

    pointer: Option<(f32, f32)>,
    focused: bool,
    leaving: bool,
    /// When to get out of the game's way.
    curtain: Option<Instant>,
    motion: Motion,
    last: Instant,
}

impl App {
    pub fn new(window: HWND, refresh: u32) -> Result<Self> {
        let (sender, inbox) = channel();
        let places = Places::of_this_machine(engine::vault(), engine::me3_logs());
        let mut app = Self {
            place: Place::recall(&places.vault),
            done: None,
            window,
            refresh,
            places: Arc::new(places),
            host: None,
            inbox,
            mail: Mail { sender, window: window.0 as isize },
            letters: Rc::new(Type::load()?),
            device: None,
            failures: 0,
            serial: 0,
            loading: false,
            arrived: None,
            view: View::Menu,
            shown: Instant::now(),
            cursor: 0,
            menu_cursor: 0,
            glance: None,
            busy: Busy::default(),
            notice: Notice { fault: Fault::new("", ""), grim: false, ledger: None, body: 0.0 },
            form: Form::default(),
            task: Task::Audit,
            game: None,
            news: None,
            pointer: None,
            focused: true,
            leaving: false,
            curtain: None,
            motion: Motion::default(),
            last: Instant::now(),
        };
        match app.places.quick() {
            Some(root) => app.settle(root),
            None => app.search(),
        }
        Ok(app)
    }

    /// Advances one frame. Returns false when there is nothing to animate, so
    /// the caller can sleep until the next message.
    pub fn tick(&mut self, inputs: Vec<Input>) -> Result<bool> {
        for input in inputs {
            self.handle(input);
        }
        while let Ok(report) = self.inbox.try_recv() {
            self.receive(report);
        }
        if self.curtain.is_some_and(|at| Instant::now() >= at) {
            self.curtain = None;
            let _ = unsafe { ShowWindow(self.window, SW_MINIMIZE) };
        }
        let hidden = unsafe { IsIconic(self.window) }.as_bool();
        if self.view == View::Playing && self.curtain.is_none() && (hidden || !self.focused) {
            // Leave the graphics card to the game.
            if hidden {
                self.device = None;
            }
            return Ok(false);
        }
        if hidden {
            return Ok(false);
        }

        let mut client = RECT::default();
        unsafe { GetClientRect(self.window, &mut client)? };
        let (width, height) = (client.right as u32, client.bottom as u32);
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let now = Instant::now();
        let dt = (now - self.last).as_secs_f32().min(0.05);
        self.last = now;
        self.advance(dt);
        // An export takes less time than the light, which gets to finish.
        if self.motion.progress > 0.97
            && let Some(export) = self.done.take()
        {
            self.exported(export);
        }
        match self.render(width, height) {
            Ok(visible) => {
                self.failures = 0;
                // Occluded frames return at once; do not spin on them.
                if !visible || !self.focused {
                    thread::sleep(Duration::from_millis(30));
                }
                Ok(true)
            }
            // The device went away (driver update, reset). It is already
            // dropped, so the next frame starts over with a new one.
            Err(_) if self.failures < 10 => {
                self.failures += 1;
                thread::sleep(Duration::from_millis(200));
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    /// Returns whether the frame could be seen.
    fn render(&mut self, width: u32, height: u32) -> Result<bool> {
        let scale = width as f32 / SIZE.0;
        let (mut gpu, paint) = match self.device.take() {
            Some(device) => device,
            None => self.open_device()?,
        };
        gpu.resize(width, height, scale)?;
        gpu.scene(&self.frame(&gpu, [width as f32, height as f32], scale));
        let logo = gpu.title.is_none();
        gpu.overlay(|| self.draw(&paint, logo))?;
        let visible = gpu.present()?;
        self.device = Some((gpu, paint));
        Ok(visible)
    }

    fn open_device(&mut self) -> Result<(Gpu, Paint)> {
        let gpu = Gpu::new(self.window, self.refresh)?;
        let paint = Paint::new(&gpu.canvas, self.letters.clone())?;
        self.motion.reveal = 0.0;
        self.load_title(&gpu);
        Ok((gpu, paint))
    }

    /// Fetches the mod's title art in the background, once it is known where
    /// the mod is. Until then the launcher paints its own sky.
    fn load_title(&mut self, gpu: &Gpu) {
        self.serial += 1;
        self.arrived = None;
        self.loading = self.host.is_some();
        if let Some(host) = &self.host {
            let (mail, serial) = (self.mail.clone(), self.serial);
            gpu.load_title(host.root.clone(), move |title| mail.send(Report::Title(serial, title)));
        }
    }

    // ---- finding the mod ----------------------------------------------------

    /// Works with the mod at `root` from here on.
    fn settle(&mut self, root: PathBuf) {
        if !self.places.pinned(&root)
            && let Err(e) = self.places.remember(&root)
        {
            engine::note(&self.places.vault, &format!("没能记住法魂的位置：{e}"));
        }
        self.host = Some(Arc::new(Host::at(root)));
        self.glance = None;
        if let Some(device) = self.device.take() {
            self.load_title(&device.0);
            self.device = Some(device);
        }
        self.show_menu();
    }

    fn search(&mut self) {
        let places = self.places.clone();
        self.begin("正在寻找法魂", Unit::Files, move |meter, mail| {
            mail.send(Report::Found(places.thorough(&meter)));
        });
    }

    fn lost(&mut self) {
        let looked = if self.busy.meter.stop.load(Relaxed) {
            "还没有找完就停下了。"
        } else {
            "各个 NTFS 磁盘都找过了，没有发现法魂。"
        };
        let body = format!("{looked}\n没装的话，请先用法魂官方启动器装好；装过的话，请直接指给我看。");
        let fault = Fault::new("没有找到法魂", body)
            .choice("选择文件夹", Act::Browse)
            .choice("下载法魂", Act::Visit(CONVERGENCE_PAGE))
            .choice("重新寻找", Act::Search)
            .choice("离开", Act::Leave);
        self.tell(fault, true);
    }

    fn browse(&mut self) {
        let Some(picked) = win::pick(self.window, "选择 ConvergenceER 文件夹", None) else {
            return;
        };
        match locate::around(&picked) {
            Some(root) => self.settle(root),
            None => {
                let body =
                    format!("{}\n请选择里面有 me3 和 mod 的那个 ConvergenceER 文件夹。", picked.display());
                let fault = Fault::new("这里没有法魂", body)
                    .choice("重新选择", Act::Browse)
                    .choice("返回", Act::Back);
                self.tell(fault, true);
            }
        }
    }

    // ---- ERSS ---------------------------------------------------------------

    /// Moves the switch in the settings, or leads to what it takes to have one.
    fn turn_erss(&mut self) {
        match self.form.erss.clone() {
            Standing::On(_) => {
                if self.switch_erss(None) {
                    self.look_at_erss();
                }
            }
            Standing::Off(copy) => {
                let newer = self.erss_download().filter(|download| download.version > copy.version);
                if let Some(download) = newer {
                    if self.close_form() {
                        self.offer_erss(download, Some(copy));
                    }
                } else if self.switch_erss(Some(&copy)) {
                    self.look_at_erss();
                }
            }
            Standing::Absent | Standing::Lost(_) => {
                if self.close_form() {
                    self.find_erss();
                }
            }
            Standing::Resident(game) => {
                if self.close_form() {
                    let body = "它会跟着游戏自己加载，启动器关不掉它，也不会再加载一次。\n想改由这里开关，就把 ERSS.dll 和 ERSS 文件夹移到法魂文件夹，\n再删掉游戏目录里随它附带的 dxgi.dll。\n（4.x 版是 ERSS-FG.dll、ERSS2 文件夹和 d3d12.dll）";
                    let fault = Fault::new("ERSS 装在游戏目录里", body)
                        .choice("打开游戏目录", Act::Open(game))
                        .choice("返回", Act::Settings);
                    self.tell(fault, false);
                }
            }
        }
    }

    fn look_at_erss(&mut self) {
        self.form.erss = self.host.as_ref().map(|host| host.erss()).unwrap_or_default();
    }

    /// Switches this copy on or, without one, ERSS off. Says so if that fails.
    fn switch_erss(&mut self, copy: Option<&Installed>) -> bool {
        let Some(host) = &self.host else { return false };
        let result = match copy {
            Some(copy) => erss::switch_on(&host.vault, &host.root, copy),
            None => erss::switch_off(&host.vault),
        };
        if let Err(e) = &result {
            // What was typed on that page is not to blame.
            if self.view == View::Form {
                self.close_form();
            }
            self.tell(Fault::new("ERSS 的开关没能保存", win::reason(e)).choice("返回", Act::Back), true);
        }
        result.is_ok()
    }

    /// A download of ERSS lying where downloads and mods usually do.
    fn erss_download(&self) -> Option<Download> {
        let mut shelves = self.places.shelves.clone();
        shelves.push(self.places.program.clone());
        shelves.extend(self.host.iter().map(|host| host.root.clone()));
        erss::downloaded(&shelves)
    }

    fn find_erss(&mut self) {
        if let Some(download) = self.erss_download() {
            return self.offer_erss(download, None);
        }
        let body = "可选的画面增强：DLSS、FSR、XeSS 超分辨率和帧生成，由 huutaiii 制作。\n作者只在自己的 Patreon 页面发布，免费，需要注册。\n下载后不用解压，切回这里就会自动认出来。";
        let fault = Fault::new("还没有 ERSS", body)
            .choice("打开下载页面", Act::Visit(erss::PAGE))
            .choice("选择压缩包", Act::PickErss)
            .choice("返回", Act::Settings);
        self.tell(fault, false);
    }

    /// `current` is the older copy that is already there, if any.
    fn offer_erss(&mut self, download: Download, current: Option<Installed>) {
        let title = format!("找到了 {}", erss::label(download.version));
        let path = download.path.display();
        let mut fault = match current {
            Some(copy) => {
                let now = erss::label(copy.version);
                Fault::new(title, format!("{path}\n现在装的是 {now}，换新版不会删掉它。"))
                    .choice("安装并开启", Act::InstallErss(download))
                    .choice("沿用现在的", Act::UseErss)
            }
            None => Fault::new(title, format!("{path}\n装进法魂文件夹，游戏目录不动，想关随时能关。"))
                .choice("安装并开启", Act::InstallErss(download)),
        };
        fault = fault.choice("返回", Act::Settings);
        self.tell(fault, false);
    }

    fn pick_erss(&mut self) {
        let Some(path) = win::pick(self.window, "选择 ERSS 的压缩包", Some("*.7z")) else { return };
        match Download::at(&path) {
            Some(download) => self.install_erss(download),
            None => {
                let body =
                    format!("{}\n里面没有 ERSS.dll 和它的库文件夹，也可能还没下载完。", path.display());
                let fault = Fault::new("这不是 ERSS 的压缩包", body)
                    .choice("重新选择", Act::PickErss)
                    .choice("返回", Act::Settings);
                self.tell(fault, true);
            }
        }
    }

    fn install_erss(&mut self, download: Download) {
        let Some(host) = self.host.clone() else { return };
        self.begin("正在安装 ERSS", Unit::Bytes, move |meter, mail| {
            let result = erss::install(&download, &host.root, &meter)
                .and_then(|copy| erss::switch_on(&host.vault, &host.root, &copy).map(|()| copy));
            mail.send(match result {
                Err(_) if meter.stop.load(Relaxed) => Report::Chain(Event::Cancelled),
                result => Report::Installed(result),
            });
        });
    }

    // ---- exporting the saves ------------------------------------------------

    /// Asks once where to, and nothing after that: an export harms no one.
    fn export(&mut self) {
        match self.place.clone() {
            Some(place) => self.export_to(place),
            None => self.tell(where_to(), false),
        }
    }

    fn export_to(&mut self, place: Place) {
        let Some(host) = self.host.clone() else { return };
        let detail = format!("存到 {}", place.dir.display());
        self.begin("正在导出存档", Unit::Saves, move |meter, mail| {
            let result = host.export(&place, &meter);
            mail.send(Report::Exported(place, result));
        });
        self.busy.detail = detail;
    }

    fn pick_place(&mut self) {
        if let Some(dir) = win::pick(self.window, "选择存放压缩包的文件夹", None) {
            self.export_to(Place::new(dir));
        }
    }

    fn exported(&mut self, export: Export) {
        if self.leaving {
            return self.close();
        }
        self.place = Place::recall(&self.places.vault);
        let Export { path, bytes, saves, heroes, damaged, unplug, live } = export;
        let folder = path.parent().unwrap_or(&path).display();
        let size = bytes as f64 / 1e6;
        let unplug = if unplug { "，可以拔出 U 盘了" } else { "" };
        let mut body = format!("{folder}\n{saves} 份存档，{size:.1} MB，已从盘上读回核对{unplug}");
        if live {
            body += "\n游戏还开着，这是它最近一次自动存下的进度";
        }
        if !damaged.is_empty() {
            body += &format!("\n{} 没有通过游戏自己的校验，已照原样放入", damaged.join("、"));
        }
        if heroes.len() > ROSTER {
            body += &format!("\n里面还有 {} 个角色", heroes.len() - ROSTER);
        }
        let rows = heroes.into_iter().take(ROSTER);
        let rows = rows.map(|hero| [hero.name, format!("等级 {}", hero.level), hero.played, hero.world]);
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let ledger = Ledger { rows: rows.collect(), file };
        let fault = Fault::new("存档已导出", body)
            .choice("打开文件夹", Act::Reveal(path))
            .choice("换个位置", Act::AskPlace)
            .choice("返回", Act::Back);
        self.tell(fault, false);
        self.notice.ledger = Some(ledger);
        self.motion.flash = 1.0;
    }

    fn not_exported(&mut self, place: Place, failure: Failure) {
        let grim = matches!(failure, Failure::Io(_));
        if matches!(failure, Failure::Away) {
            // Even if it was only just chosen, this is what to wait for.
            self.place = Some(place.clone());
        }
        let dir = place.dir.display();
        let fault = match failure {
            Failure::Cancelled => return self.show_menu(),
            Failure::Nothing => Fault::new("还没有存档", "进一次游戏，创建角色之后，这里才有东西可以导出。"),
            Failure::Away => {
                Fault::new("存放的磁盘不在", format!("{dir}\n插上它就会自动开始，也可以换个位置。"))
                    .choice("重试", Act::Export)
                    .choice("换个位置", Act::AskPlace)
            }
            Failure::Io(e) => Fault::new("存档没能导出", format!("{dir}\n{}", win::reason(&e)))
                .choice("重试", Act::ExportTo(place.dir))
                .choice("换个位置", Act::AskPlace),
        };
        self.tell(fault.choice("返回", Act::Back), grim);
    }

    /// Keeps up with drives that come and go.
    fn look_at_drives(&mut self) {
        if self.offers(&Act::PickPlace) {
            let fault = where_to();
            if fault != self.notice.fault {
                self.tell(fault, false);
            }
        } else if self.offers(&Act::Export)
            && let Some(place) = self.place.clone()
        {
            let mail = self.mail.clone();
            thread::spawn(move || {
                if place.find().is_some() {
                    mail.send(Report::Reachable);
                }
            });
        }
    }

    // ---- navigation ---------------------------------------------------------

    fn show(&mut self, view: View) {
        if self.view == View::Menu {
            self.menu_cursor = self.cursor;
        }
        self.view = view;
        self.shown = Instant::now();
        self.cursor = if view == View::Menu { self.menu_cursor } else { 0 };
        self.motion.age = 0.0;
        self.motion.band_on = 0.0;
        self.motion.lit = Default::default();
        let slot = self.slot(view, self.cursor);
        self.motion.band = [slot.x, slot.y, slot.half.0, slot.half.1];
    }

    fn tell(&mut self, fault: Fault, grim: bool) {
        self.notice = Notice { fault, grim, ledger: None, body: 48.0 };
        self.show(View::Notice);
    }

    /// Whether there is a message on screen with a button for this.
    fn offers(&self, act: &Act) -> bool {
        self.view == View::Notice && self.notice.fault.choices.iter().any(|(_, offered)| offered == act)
    }

    fn slots(&self) -> usize {
        match self.view {
            View::Menu => MENU.len(),
            View::Busy => 1,
            View::Notice => self.notice.fault.choices.len(),
            View::Form => DONE + 1,
            View::Playing => PLAYING.len(),
        }
    }

    fn slot(&self, view: View, index: usize) -> Slot {
        let i = index as f32;
        match view {
            View::Menu if index == 0 => Slot { x: X, y: 540.0, half: (230.0, 20.0) },
            View::Menu => Slot { x: X, y: 550.0 + i * 32.0, half: (180.0, 14.0) },
            View::Busy => Slot { x: X, y: 672.0, half: (120.0, 15.0) },
            View::Playing => Slot { x: X, y: 640.0 + i * 36.0, half: (180.0, 15.0) },
            View::Notice => {
                let step = 178.0;
                let first = X - (self.notice.fault.choices.len().max(1) - 1) as f32 * step / 2.0;
                Slot { x: first + i * step, y: self.notice_box().1 - 46.0, half: (88.0, 17.0) }
            }
            View::Form => {
                // The rules of co-op first; what concerns this machine stands apart.
                let apart = if index < ERSS { 0.0 } else { 18.0 };
                Slot { x: X, y: FORM_TOP + 118.0 + i * 41.0 + apart, half: (270.0, 17.0) }
            }
        }
    }

    /// Top and bottom of the message panel. It hangs just below the logo, or
    /// covers it if there is a lot to say.
    fn notice_box(&self) -> (f32, f32) {
        const TOP: f32 = 296.0;
        let height = 92.0 + self.ledger_height() + self.notice.body + 98.0;
        let top = if TOP + height < SIZE.1 - 24.0 { TOP } else { FORM_TOP };
        (top, top + height)
    }

    fn ledger_height(&self) -> f32 {
        self.notice.ledger.as_ref().map_or(0.0, |ledger| 60.0 + ledger.rows.len() as f32 * ROW)
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Close => self.leave(),
            Input::Focus(on) => {
                self.focused = on;
                if on && self.view == View::Menu {
                    self.look_around();
                }
                // Back from the browser, perhaps.
                if on
                    && self.offers(&Act::PickErss)
                    && let Some(download) = self.erss_download()
                {
                    self.offer_erss(download, None);
                }
            }
            Input::Drives => self.look_at_drives(),
            Input::Leave => self.pointer = None,
            Input::Move(x, y) => {
                self.pointer = Some((x, y));
                if let Some(index) = self.under(x, y) {
                    self.cursor = index;
                }
            }
            Input::Press(x, y) => {
                self.pointer = Some((x, y));
                match caption_button(x, y) {
                    Some(0) => {
                        let _ = unsafe { ShowWindow(self.window, SW_MINIMIZE) };
                    }
                    Some(_) => self.leave(),
                    None => {
                        if let Some(index) = self.under(x, y) {
                            self.cursor = index;
                            if self.typing() {
                                self.form.caret = self.form.password.len();
                                self.form.touched = Some(Instant::now());
                            } else {
                                self.choose();
                            }
                        }
                    }
                }
            }
            Input::Key(key) => self.key(key),
            Input::Char(c) => {
                if self.typing() {
                    self.type_char(c);
                }
            }
        }
    }

    /// Whether keys go into the password field.
    fn typing(&self) -> bool {
        self.view == View::Form && self.cursor == PASSWORD && self.form.settings.is_some()
    }

    /// Whether a row of the form is about Seamless Co-op while there is none.
    fn moot(&self, row: usize) -> bool {
        self.form.settings.is_none() && (row < ERSS || row == MORE)
    }

    fn under(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.slots()).find(|&index| self.slot(self.view, index).holds((x, y)))
    }

    fn key(&mut self, key: VIRTUAL_KEY) {
        let count = self.slots();
        let typing = self.typing();
        if typing && self.edit_key(key) {
            return;
        }
        let on_switch = self.view == View::Form
            && !self.moot(self.cursor)
            && match self.cursor {
                ERSS => matches!(self.form.erss, Standing::On(_) | Standing::Off(_)),
                row => (1..ERSS).contains(&row),
            };
        match key {
            VK_LEFT | VK_RIGHT if on_switch => self.choose(),
            VK_UP | VK_LEFT if count > 0 => self.cursor = (self.cursor + count - 1) % count,
            VK_DOWN | VK_RIGHT | VK_TAB if count > 0 => self.cursor = (self.cursor + 1) % count,
            VK_RETURN if typing => _ = self.close_form(),
            VK_RETURN => self.choose(),
            VK_SPACE if !typing => self.choose(),
            VK_ESCAPE => match self.view {
                View::Menu => self.cursor = MENU.len() - 1,
                View::Busy => self.halt(),
                View::Notice => self.act(Act::Back),
                View::Form => _ = self.close_form(),
                View::Playing => {}
            },
            _ => {}
        }
    }

    fn halt(&mut self) {
        self.busy.detail = "正在停下…".into();
        self.busy.meter.stop.store(true, Relaxed);
    }

    fn choose(&mut self) {
        // The second half of a double click was not meant for this view.
        if self.shown.elapsed() < Duration::from_millis(300) {
            return;
        }
        match (self.view, self.cursor) {
            (View::Menu, 0) => self.launch(fresh(Mode::Coop)),
            (View::Menu, 1) => self.launch(fresh(Mode::Solo)),
            (View::Menu, EXPORT) => self.export(),
            (View::Menu, 3) => self.open_form(),
            (View::Menu, 4) => self.audit(),
            (View::Menu, _) => self.leave(),
            (View::Busy, _) => self.halt(),
            (View::Notice, index) => {
                if let Some((_, act)) = self.notice.fault.choices.get(index) {
                    self.act(act.clone());
                }
            }
            (View::Form, row) if self.moot(row) => win::shell_open(SEAMLESS_PAGE),
            (View::Form, ERSS) => self.turn_erss(),
            (View::Form, row @ (PLACE | MORE)) => {
                if self.close_form()
                    && let Some(host) = self.host.clone()
                {
                    match row {
                        MORE => win::shell_open(host.root.join(r"SeamlessCoop\ersc_settings.ini")),
                        _ if self.places.pinned(&host.root) => win::shell_open(&host.root),
                        _ => self.browse(),
                    }
                }
            }
            (View::Form, row @ 1..ERSS) => {
                let key = SWITCHES[row - 1].0;
                if let Some(settings) = &mut self.form.settings
                    && let Some(on) = settings.flag(key)
                {
                    self.form.dirty |= settings.set(key, if on { "0" } else { "1" });
                }
            }
            (View::Form, _) => _ = self.close_form(),
            (View::Playing, 0) => {
                if let Some(window) = self.game.and_then(win::front_of) {
                    win::bring_to_front(window);
                    let _ = unsafe { ShowWindow(self.window, SW_MINIMIZE) };
                }
            }
            (View::Playing, _) => self.leave(),
        }
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::Back if self.host.is_none() => self.lost(),
            Act::Back => self.show_menu(),
            Act::Leave => self.leave(),
            Act::Search => self.search(),
            Act::Browse => self.browse(),
            Act::Visit(page) => win::shell_open(page),
            Act::Retry => self.repeat(),
            Act::Waive(risk) => {
                if let Task::Launch(request) = &mut self.task {
                    match risk {
                        Risk::Version => request.waived.version = true,
                        Risk::Offline => request.waived.offline = true,
                        Risk::Save => request.waived.save = true,
                    }
                }
                self.repeat();
            }
            Act::Trust => self.trust(),
            Act::FindErss => self.find_erss(),
            Act::PickErss => self.pick_erss(),
            Act::InstallErss(download) => self.install_erss(download),
            Act::UseErss => {
                let copy = self.host.as_ref().and_then(|host| erss::installed(&host.root));
                if copy.is_none() || self.switch_erss(copy.as_ref()) {
                    self.open_form();
                }
            }
            Act::WithoutErss => {
                if self.switch_erss(None) {
                    self.repeat();
                }
            }
            Act::Export => self.export(),
            Act::ExportTo(dir) => self.export_to(Place::new(dir)),
            Act::AskPlace => self.tell(where_to(), false),
            Act::PickPlace => self.pick_place(),
            Act::Reveal(file) => win::reveal(file),
            Act::Settings => self.open_form(),
            Act::Open(path) => win::shell_open(&path),
            Act::Focus(pid) => {
                if let Some(window) = win::front_of(pid) {
                    win::bring_to_front(window);
                }
                self.show_menu();
            }
            Act::Kill(pid) => match win::terminate(pid) {
                Ok(()) => self.show_menu(),
                Err(e) => {
                    self.tell(Fault::new("没能结束游戏进程", win::reason(&e)).choice("返回", Act::Back), true)
                }
            },
        }
    }

    fn show_menu(&mut self) {
        self.show(View::Menu);
        self.look_around();
    }

    fn leave(&mut self) {
        match self.view {
            // Stop the work first; its last report closes the window.
            View::Busy => {
                self.leaving = true;
                self.busy.meter.stop.store(true, Relaxed);
            }
            View::Form => {
                self.close_form();
                if self.view == View::Menu {
                    self.close();
                }
            }
            _ => self.close(),
        }
    }

    fn close(&self) {
        let _ = unsafe { DestroyWindow(self.window) };
    }

    // ---- work ---------------------------------------------------------------

    fn repeat(&mut self) {
        match self.task {
            Task::Launch(request) => self.launch(request),
            Task::Audit => self.audit(),
        }
    }

    /// Refreshes the status line.
    fn look_around(&self) {
        if let Some(host) = self.host.clone() {
            let mail = self.mail.clone();
            thread::spawn(move || mail.send(Report::Glance(host.glance())));
        }
    }

    fn begin(
        &mut self,
        heading: &'static str,
        unit: Unit,
        work: impl FnOnce(Arc<Meter>, Mail) + Send + 'static,
    ) {
        let meter = Arc::new(Meter::default());
        self.busy = Busy { heading, unit, meter: meter.clone(), ..Default::default() };
        self.motion.progress = 0.0;
        self.show(View::Busy);
        let mail = self.mail.clone();
        thread::spawn(move || {
            let alarm = mail.clone();
            if catch_unwind(AssertUnwindSafe(|| work(meter, mail))).is_err() {
                alarm.send(Report::Chain(Event::Fault(
                    Fault::new("启动器内部错误", "这不该发生，详情已写入 launcher.log。")
                        .choice("返回", Act::Back),
                )));
            }
        });
    }

    fn launch(&mut self, request: Request) {
        let Some(host) = self.host.clone() else { return };
        self.task = Task::Launch(request);
        self.begin("", Unit::default(), move |meter, mail| {
            host.launch(request, &meter.stop, &|event| mail.send(Report::Chain(event)));
        });
        self.busy.stage = Some((Stage::Locate, None));
    }

    fn audit(&mut self) {
        let Some(host) = self.host.clone() else { return };
        self.task = Task::Audit;
        self.begin("正在逐字节核对", Unit::Bytes, move |meter, mail| {
            let baseline = Baseline::load(&host.vault);
            let flaws = baseline.check(&host.root, Depth::Full, &meter, |_| true);
            if meter.stop.load(Relaxed) {
                return mail.send(Report::Chain(Event::Cancelled));
            }
            mail.send(match host.flawed(&baseline, &flaws, &[Mode::Coop, Mode::Solo]) {
                Some(fault) => Report::Chain(Event::Fault(fault)),
                None => {
                    let (files, size) = (baseline.entries.len(), baseline.bytes() as f64 / 1e9);
                    let body = format!("{files} 个文件、{size:.1} GB，与已知良好的版本逐字节一致。");
                    Report::Fine(Fault::new("文件完好", body).choice("返回", Act::Back))
                }
            });
        });
    }

    fn trust(&mut self) {
        let Some(host) = self.host.clone() else { return };
        self.begin("正在记录当前文件", Unit::Bytes, move |meter, mail| {
            let game = steam::find_game(&host.steam)
                .and_then(|game| win::version_of(&game.exe))
                .map(win::dotted)
                .unwrap_or_default();
            let today = win::stamp();
            let label = format!("法魂（{}-{}-{} 记录）", &today[..4], &today[4..6], &today[6..8]);
            let result = Baseline::capture(&host.root, game, label, &meter)
                .and_then(|baseline| baseline.store(&host.vault));
            mail.send(if meter.stop.load(Relaxed) {
                Report::Chain(Event::Cancelled)
            } else {
                Report::Trusted(result)
            });
        });
    }

    fn receive(&mut self, report: Report) {
        match report {
            Report::Title(serial, title) if serial == self.serial => self.arrived = Some(title),
            // Meant for a device that is gone.
            Report::Title(..) => {}
            Report::Glance(glance) => self.glance = Some(glance),
            Report::Chain(event) => self.chain(event),
            Report::Found(_)
            | Report::Fine(_)
            | Report::Trusted(_)
            | Report::Installed(_)
            | Report::Exported(..)
                if self.leaving =>
            {
                self.close();
            }
            Report::Found(Some(root)) => self.settle(root),
            Report::Found(None) => self.lost(),
            Report::Fine(news) => self.tell(news, false),
            Report::Trusted(result) => match (result, self.task) {
                (Ok(()), Task::Launch(request)) => self.launch(request),
                (Ok(()), Task::Audit) => self.tell(
                    Fault::new("已记录", "以后会以现在的文件为准来核对。").choice("返回", Act::Back),
                    false,
                ),
                (Err(e), _) => {
                    self.tell(Fault::new("没能记录当前文件", win::reason(&e)).choice("返回", Act::Back), true)
                }
            },
            Report::Installed(Ok(copy)) => {
                let title = format!("{} 已就绪", erss::label(copy.version));
                let body = "下次踏入交界地时生效，进游戏后按 Home 打开它的菜单。\n只影响你自己的画面，同伴不用装。\n画面异常或者闪退，在设置里关掉就好。";
                self.tell(Fault::new(title, body).choice("返回", Act::Back), false);
                self.motion.flash = 1.0;
            }
            Report::Installed(Err(e)) => {
                let fault = Fault::new("ERSS 没能装好", win::reason(&e))
                    .choice("重试", Act::FindErss)
                    .choice("返回", Act::Settings);
                self.tell(fault, true);
            }
            Report::Exported(_, Ok(export)) => self.done = Some(export),
            Report::Exported(place, Err(failure)) => self.not_exported(place, failure),
            Report::Reachable => {
                if self.offers(&Act::Export) {
                    self.export();
                }
            }
        }
    }

    fn chain(&mut self, event: Event) {
        match event {
            Event::Stage(stage) => {
                let heading = match stage {
                    Stage::Locate => "正在寻找交界地",
                    Stage::Steam => "正在联系 Steam",
                    Stage::Verify => "正在核对文件",
                    Stage::Save => "正在备份存档",
                    Stage::Inject => "正在载入法魂",
                    Stage::Enter => "即将踏入交界地",
                };
                self.busy.heading = heading;
                self.busy.stage = Some((stage, Some(Instant::now())));
            }
            Event::Detail(detail) => self.busy.detail = detail,
            Event::Entered { pid, erss } => {
                self.game = Some(pid);
                self.news = erss;
                self.show(View::Playing);
                self.motion.flash = 1.0;
                self.curtain = Some(Instant::now() + Duration::from_millis(1400));
                if self.leaving {
                    self.close();
                }
            }
            Event::Left => {
                self.reappear();
                self.show_menu();
            }
            Event::Cancelled if self.leaving => self.close(),
            Event::Cancelled => self.show_menu(),
            Event::Fault(_) if self.leaving => self.close(),
            Event::Fault(fault) => {
                self.reappear();
                self.tell(fault, true);
            }
        }
    }

    fn reappear(&mut self) {
        self.curtain = None;
        if unsafe { IsIconic(self.window) }.as_bool() {
            let _ = unsafe { ShowWindow(self.window, SW_RESTORE) };
        }
    }

    // ---- settings form ------------------------------------------------------

    fn open_form(&mut self) {
        let Some(host) = &self.host else { return };
        let settings = match host.settings() {
            Ok(settings) => Some(settings),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                let body =
                    format!("{}\\SeamlessCoop\\ersc_settings.ini\n{}", host.root.display(), win::reason(&e));
                let fault = Fault::new("读不到联机设置", body)
                    .choice("打开文件夹", Act::Open(host.root.clone()))
                    .choice("返回", Act::Back);
                return self.tell(fault, true);
            }
        };
        let password = settings.as_ref().and_then(|settings| settings.get("cooppassword"));
        let password = password.unwrap_or_default().to_owned();
        self.form = Form {
            caret: password.len(),
            password,
            settings,
            touched: Some(Instant::now()),
            dirty: false,
            erss: host.erss(),
        };
        self.show(View::Form);
    }

    /// Saves and goes back to the menu. If saving fails, says so and returns false.
    fn close_form(&mut self) -> bool {
        let mut saved = Ok(());
        if self.form.dirty
            && let Some(settings) = &mut self.form.settings
        {
            settings.set("cooppassword", &self.form.password);
            saved = settings.save();
        }
        match &saved {
            Ok(()) => self.show_menu(),
            Err(e) => self.tell(
                Fault::new("设置没能保存", win::reason(e))
                    .choice("重新填写", Act::Settings)
                    .choice("返回", Act::Back),
                true,
            ),
        }
        saved.is_ok()
    }

    fn type_char(&mut self, c: char) {
        const COPY: char = '\u{3}';
        const PASTE: char = '\u{16}';
        match c {
            COPY => clipboard::write(self.window, &self.form.password),
            PASTE => {
                clipboard::read(self.window).unwrap_or_default().trim().chars().for_each(|c| self.insert(c))
            }
            c => self.insert(c),
        }
    }

    fn insert(&mut self, c: char) {
        // Every accepted character is one byte, so the caret can count bytes.
        if password_char(c) && self.form.password.len() < PASSWORD_LIMIT {
            self.form.password.insert(self.form.caret, c);
            self.form.caret += 1;
            self.edited(true);
        }
    }

    fn edited(&mut self, dirty: bool) {
        self.form.dirty |= dirty;
        self.form.touched = Some(Instant::now());
    }

    fn edit_key(&mut self, key: VIRTUAL_KEY) -> bool {
        let (length, caret) = (self.form.password.len(), self.form.caret);
        match key {
            VK_LEFT => self.form.caret = caret.saturating_sub(1),
            VK_RIGHT => self.form.caret = (caret + 1).min(length),
            VK_HOME => self.form.caret = 0,
            VK_END => self.form.caret = length,
            VK_BACK if caret > 0 => {
                self.form.password.remove(caret - 1);
                self.form.caret -= 1;
                self.form.dirty = true;
            }
            VK_DELETE if caret < length => {
                self.form.password.remove(caret);
                self.form.dirty = true;
            }
            _ => return false,
        }
        self.edited(false);
        true
    }

    // ---- motion -------------------------------------------------------------

    fn advance(&mut self, dt: f32) {
        // Pictures are swapped in the dark.
        if self.motion.reveal < 0.03
            && let Some((gpu, _)) = &mut self.device
            && let Some(title) = self.arrived.take()
        {
            gpu.title = title;
            self.loading = false;
        }
        let choosing = self.slots() > 0 && self.curtain.is_none();
        let slot = choosing.then(|| self.slot(self.view, self.cursor));
        let (view, cursor) = (self.view, self.cursor);
        let launching = view == View::Busy && self.busy.stage.is_some();
        let grim = view == View::Notice && self.notice.grim;
        let progress = match (&self.busy.stage, view) {
            (_, View::Playing) => 1.0,
            (Some((stage, since)), _) => {
                // Creep on during long stages, so the light never looks stuck.
                let waited = since.map_or(0.0, |at| at.elapsed().as_secs_f32());
                (*stage as usize as f32 + 0.5 + 0.42 * (1.0 - (-waited / 7.0).exp())) / 6.0
            }
            (None, _) if self.done.is_some() => 1.0,
            (None, _) => {
                let total = self.busy.meter.total.load(Relaxed).max(1);
                (self.busy.meter.done.load(Relaxed) as f32 / total as f32).min(1.0)
            }
        };
        let haste = if self.done.is_some() { 12.0 } else { 5.0 };
        let panel = match view {
            View::Form => Some((FORM_TOP, FORM_BOTTOM)),
            View::Notice => Some(self.notice_box()),
            _ => None,
        };
        let pointer = self.pointer_offset();

        let m = &mut self.motion;
        m.time += dt;
        m.age += dt;
        m.flow += dt * (1.0 + 3.0 * m.surge);
        let (light, pace) = if self.loading { (0.0, 6.0) } else { (1.0, 2.4) };
        ease(&mut m.reveal, light, pace, dt);
        let surge = match view {
            View::Busy if launching => 0.45 + 0.55 * m.progress,
            View::Busy if self.busy.unit == Unit::Saves => 0.9,
            View::Busy => 0.25,
            View::Playing => 0.7,
            _ => 0.0,
        };
        ease(&mut m.surge, surge, 1.8, dt);
        ease(&mut m.progress, progress, haste, dt);
        let on = |yes: bool| yes as u8 as f32;
        ease(&mut m.track, on(matches!(view, View::Busy | View::Playing)), 4.0, dt);
        ease(&mut m.nodes, on(launching || view == View::Playing), 4.0, dt);
        ease(&mut m.fault, on(grim), 3.0, dt);
        ease(&mut m.flash, 0.0, 2.6, dt);
        ease(&mut m.panel_on, on(panel.is_some()), 9.0, dt);
        if let Some((top, bottom)) = panel {
            let target = [X, (top + bottom) / 2.0, 540.0, (bottom - top) / 2.0];
            let rate = if m.panel_on < 0.2 { 1e3 } else { 14.0 };
            m.panel.iter_mut().zip(target).for_each(|(v, t)| ease(v, t, rate, dt));
        }
        ease(&mut m.band_on, on(slot.is_some()), 7.0, dt);
        if let Some(slot) = slot {
            let target = [slot.x, slot.y, slot.half.0, slot.half.1];
            m.band.iter_mut().zip(target).for_each(|(v, t)| ease(v, t, 22.0, dt));
        }
        for (index, lit) in m.lit.iter_mut().enumerate() {
            ease(lit, on(index == cursor), 14.0, dt);
        }
        for (index, alpha) in m.views.iter_mut().enumerate() {
            let current = index == view as usize;
            ease(alpha, on(current), if current { 7.0 } else { 14.0 }, dt);
        }
        ease(&mut m.sway[0], pointer.0, 2.5, dt);
        ease(&mut m.sway[1], pointer.1, 2.5, dt);
    }

    /// Pointer position relative to the window's centre, for the parallax.
    fn pointer_offset(&self) -> (f32, f32) {
        let (mut at, mut client) = (POINT::default(), RECT::default());
        unsafe {
            if !self.focused
                || GetCursorPos(&mut at).is_err()
                || !ScreenToClient(self.window, &mut at).as_bool()
                || GetClientRect(self.window, &mut client).is_err()
            {
                return (0.0, 0.0);
            }
        }
        let offset = |v: i32, size: i32| (v as f32 / size.max(1) as f32 * 2.0 - 1.0).clamp(-1.0, 1.0);
        (offset(at.x, client.right), offset(at.y, client.bottom))
    }

    fn frame(&self, gpu: &Gpu, size: [f32; 2], scale: f32) -> Frame {
        let m = &self.motion;
        let (cell_a, cell_b, blend) = gpu.title.as_ref().map(|title| title.cells(m.time)).unwrap_or_default();
        Frame {
            size,
            scale,
            time: m.time,
            cell_a,
            cell_b,
            band: m.band,
            panel: m.panel,
            sway: m.sway,
            blend,
            art: gpu.title.is_some() as u8 as f32,
            reveal: m.reveal,
            surge: m.surge,
            progress: m.progress,
            track: m.track,
            fault: m.fault,
            flash: m.flash,
            band_on: m.band_on * m.reveal,
            panel_on: m.panel_on,
            flow: m.flow,
            nodes: m.nodes,
            unused: [0.0; 2],
        }
    }

    // ---- drawing ------------------------------------------------------------

    fn draw(&mut self, p: &Paint, logo: bool) {
        // Text arrives a little after the picture.
        let ui = ((self.motion.reveal - 0.35) / 0.65).clamp(0.0, 1.0);
        let shown = |view: View| self.motion.views[view as usize] * ui;
        let [menu, busy, notice, form, playing] =
            [View::Menu, View::Busy, View::Notice, View::Form, View::Playing].map(shown);
        if logo {
            self.draw_logo(p, ui * (1.0 - self.motion.panel_on));
        }
        if menu > 0.01 {
            self.draw_menu(p, menu);
        }
        if busy.max(playing) > 0.01 {
            self.draw_marks(p, busy.max(playing));
        }
        if busy > 0.01 {
            self.draw_busy(p, busy);
        }
        if playing > 0.01 {
            self.draw_playing(p, playing);
        }
        if notice > 0.01 {
            self.notice.body = p.paragraph_height(&self.notice.fault.body, &BODY, NOTICE_WIDTH);
            self.draw_notice(p, notice);
        }
        if form > 0.01 {
            self.draw_form(p, form);
        }
        self.draw_caption(p, ui);
    }

    fn lit(&self, view: View, index: usize) -> f32 {
        if self.view == view { self.motion.lit[index] } else { 0.0 }
    }

    /// A selectable line of text: dim at rest, glowing when chosen.
    fn draw_choice(&self, p: &Paint, text: &str, style: &Style, view: View, index: usize, alpha: f32) {
        let Slot { x, y, .. } = self.slot(view, index);
        let lit = self.lit(view, index);
        let glow = GOLD.toward(EMBER, self.motion.fault);
        p.halo(text, style, x, y, 3.0, NIGHT.fade(0.8 * alpha));
        p.halo(text, style, x, y, 8.0, glow.fade(0.75 * lit * alpha));
        p.text(text, style, x, y, DIM.toward(IVORY, lit).fade(alpha * (0.86 + 0.14 * lit)));
    }

    fn draw_menu(&self, p: &Paint, alpha: f32) {
        for (index, (label, _)) in MENU.iter().enumerate() {
            let style = if index == 0 { &LEAD } else { &ITEM };
            self.draw_choice(p, label, style, View::Menu, index, alpha);
        }
        let selected = if self.view == View::Menu { self.cursor } else { self.menu_cursor };
        let hint = match &self.place {
            Some(place) if selected == EXPORT => {
                let dir = shorten(p, &place.dir.to_string_lossy(), &NOTE, 300.0);
                Cow::Owned(format!("全部角色收进一个压缩包，存到 {dir}"))
            }
            _ => Cow::Borrowed(MENU[selected].1),
        };
        p.text(&hint, &NOTE, X, STATUS, DIM.toward(GOLD, 0.35).fade(alpha));

        if let Some(glance) = &self.glance {
            let (light, words) = match glance.session {
                Session::Online(_) => (CYAN, "Steam 在线"),
                Session::Offline(_) => (EMBER, "Steam 离线模式"),
                Session::SignedOut => (EMBER, "Steam 未登录"),
                Session::Absent => (DIM, "Steam 未运行，启动时会自动打开"),
            };
            p.diamond(42.0, STATUS, 4.0, light.fade(alpha));
            p.text(words, &NOTE.align(Align::Left), 56.0, STATUS, DIM.fade(alpha));
            let game = glance.game.as_deref().unwrap_or("未找到");
            let mut versions = format!("法环 {game} · {}", glance.mods);
            if let Some(erss) = &glance.erss {
                versions += &format!(" · {erss}");
            }
            p.text(&versions, &NOTE.align(Align::Right), SIZE.0 - 38.0, STATUS, DIM.fade(alpha));
        }
    }

    /// Names under the six markers on the emblem's lower arc.
    fn draw_marks(&self, p: &Paint, alpha: f32) {
        const NAMES: [&str; 6] = ["游戏", "Steam", "文件", "存档", "注入", "进入"];
        let alpha = alpha * self.motion.nodes;
        for (index, name) in NAMES.iter().enumerate() {
            let along = (index as f32 + 0.5) / 6.0;
            let x = 624.0 + 664.0 * along;
            let (x, y) = self.on_stage(x, arc(x));
            let done = ((self.motion.progress - along) * 60.0 + 0.5).clamp(0.0, 1.0);
            p.halo(name, &MARK, x, y + 21.0, 3.0, NIGHT.fade(alpha));
            p.text(name, &MARK, x, y + 21.0, DIM.fade(0.8).toward(IVORY, done).fade(alpha));
        }
    }

    /// Where a point of the title art appears. Mirrors `to_pixel` in shaders.hlsl.
    fn on_stage(&self, x: f32, y: f32) -> (f32, f32) {
        let map = |v: f32, sway: f32, centre: f32| ((v - sway - centre) / 0.985 + centre) / 1.5;
        let [sx, sy] = self.motion.sway;
        (map(x, sx * 8.0, 960.0), map(y, sy * 4.5, 540.0))
    }

    fn draw_busy(&self, p: &Paint, alpha: f32) {
        p.halo(self.busy.heading, &HEADING, X, 572.0, 10.0, GOLD.fade(0.4 * alpha));
        p.text(self.busy.heading, &HEADING, X, 572.0, IVORY.fade(alpha));
        let Busy { stage, meter, unit, .. } = &self.busy;
        let (done, total) = (meter.done.load(Relaxed), meter.total.load(Relaxed));
        let in_units = |size: f64| (done as f64 / size, total as f64 / size);
        let measured = match unit {
            _ if stage.is_some() || meter.stop.load(Relaxed) => None,
            Unit::Bytes if total < 1_000_000_000 => {
                let (done, total) = in_units(1e6);
                Some(format!("{done:.0} / {total:.0} MB"))
            }
            Unit::Bytes => {
                let (done, total) = in_units(1e9);
                Some(format!("{done:.1} / {total:.1} GB"))
            }
            Unit::Files => Some(format!("不翻文件夹，向磁盘抽样打听 · 已问过 {done} 个文件")),
            Unit::Saves => None,
        };
        let detail = measured.as_deref().unwrap_or(&self.busy.detail);
        p.text(detail, &BODY, X, 608.0, DIM.fade(alpha));
        self.draw_choice(p, "取消", &ITEM, View::Busy, 0, alpha);
    }

    fn draw_playing(&self, p: &Paint, alpha: f32) {
        p.halo("已踏入交界地", &HEADING, X, 572.0, 12.0, GOLD.fade(0.8 * alpha));
        p.text("已踏入交界地", &HEADING, X, 572.0, IVORY.fade(alpha));
        if let Some(news) = &self.news {
            p.text(news, &BODY, X, 606.0, DIM.toward(GOLD, 0.35).fade(alpha));
        }
        // Only once the player comes back to this window.
        if self.curtain.is_none() {
            for (index, label) in PLAYING.iter().enumerate() {
                self.draw_choice(p, label, &ITEM, View::Playing, index, alpha);
            }
        }
    }

    fn draw_frame(&self, p: &Paint, title: &str, tone: Tone, (top, bottom): (f32, f32), alpha: f32) {
        for y in [top, bottom] {
            p.rule(X, y, 440.0, tone, 0.8 * alpha);
        }
        let ink = if tone == Tone::Ember { EMBER } else { GOLD };
        p.diamond(X, top, 4.5, ink.fade(alpha));
        p.halo(title, &HEADING, X, top + 46.0, 10.0, ink.fade(0.45 * alpha));
        p.text(title, &HEADING, X, top + 46.0, IVORY.toward(ink, 0.45).fade(alpha));
    }

    fn draw_notice(&self, p: &Paint, alpha: f32) {
        let Notice { fault, grim, .. } = &self.notice;
        let (top, bottom) = self.notice_box();
        let tone = if *grim { Tone::Ember } else { Tone::Gold };
        self.draw_frame(p, &fault.title, tone, (top, bottom), alpha);
        let mut told = alpha;
        if let Some(ledger) = &self.notice.ledger {
            // After the last of the characters.
            told *= self.inscribed(ledger.rows.len(), 0);
            self.draw_ledger(p, ledger, top, alpha, told);
        }
        let body = top + 86.0 + self.ledger_height();
        p.paragraph(&fault.body, &BODY, NOTICE_WIDTH, X, body, IVORY.toward(DIM, 0.45).fade(told));
        for (index, (label, _)) in fault.choices.iter().enumerate() {
            self.draw_choice(p, label, &LABEL, View::Notice, index, alpha);
        }
    }

    /// Seconds since it was this word's turn to be written.
    fn turn(&self, row: usize, column: usize) -> f32 {
        self.motion.age - 0.15 - 0.09 * row as f32 - 0.05 * column as f32
    }

    /// How much of it can be seen by now.
    fn inscribed(&self, row: usize, column: usize) -> f32 {
        let t = (self.turn(row, column) / 0.35).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// The characters in an export, written one after another in gold that
    /// cools down to ivory. `told` is for what comes after them.
    fn draw_ledger(&self, p: &Paint, ledger: &Ledger, top: f32, alpha: f32, told: f32) {
        p.text("MEMORY OF GRACE", &CAPS, X, top + 76.0, DIM.fade(0.8 * alpha));
        let columns = [
            (LABEL.align(Align::Left), X - 250.0),
            (BODY.align(Align::Right), X + 30.0),
            (BODY.align(Align::Right), X + 125.0),
            (NOTE.align(Align::Right), X + 250.0),
        ];
        for (row, words) in ledger.rows.iter().enumerate() {
            let y = top + 114.0 + row as f32 * ROW;
            // What was played last stands out.
            let rest = if row == 0 { IVORY } else { DIM.toward(IVORY, 0.25) };
            for (column, (text, (style, x))) in words.iter().zip(&columns).enumerate() {
                let shown = self.inscribed(row, column);
                let heat = shown * (-2.0 * self.turn(row, column)).exp();
                p.halo(text, style, *x, y, 7.0, GOLD.fade(0.9 * heat * alpha));
                p.text(text, style, *x, y, rest.toward(GOLD, heat).fade(shown * alpha));
            }
        }
        let end = top + 86.0 + self.ledger_height();
        p.rule(X, end - 38.0, 220.0, Tone::Gold, 0.3 * told);
        p.text(&ledger.file, &BODY, X, end - 12.0, GOLD.fade(told));
    }

    fn draw_form(&self, p: &Paint, alpha: f32) {
        self.draw_frame(p, "设置", Tone::Gold, (FORM_TOP, FORM_BOTTOM), alpha);
        p.text("SEAMLESS CO-OP", &CAPS, X, FORM_TOP + 76.0, DIM.fade(0.8 * alpha));
        let (left, right) = (X - 220.0, X + 220.0);
        let row_y = |row: usize| self.slot(View::Form, row).y;
        let ink = |row: usize| DIM.toward(IVORY, self.lit(View::Form, row)).fade(alpha);

        let y = row_y(PASSWORD);
        p.text("联机密码", &LABEL.align(Align::Left), left, y, ink(PASSWORD));
        if self.form.settings.is_some() {
            self.draw_password(p, right, y, alpha);
        } else {
            p.text("未安装无缝联机", &PATH.align(Align::Right), right, y, DIM.fade(alpha));
        }

        for (index, (key, label, _)) in SWITCHES.iter().enumerate() {
            let row = index + 1;
            let y = row_y(row);
            p.text(label, &LABEL.align(Align::Left), left, y, ink(row));
            let state = self.form.settings.as_ref().and_then(|settings| settings.flag(key));
            draw_switch(p, right, y, state, alpha);
        }
        p.rule(X, (row_y(ERSS - 1) + row_y(ERSS)) / 2.0, 220.0, Tone::Gold, 0.3 * alpha);

        let y = row_y(ERSS);
        p.text("画面增强", &LABEL.align(Align::Left), left, y, ink(ERSS));
        let (words, tint, state) = match &self.form.erss {
            Standing::On(copy) => (erss::label(copy.version), GOLD, Some(true)),
            Standing::Off(copy) => (erss::label(copy.version), DIM, Some(false)),
            Standing::Absent => ("未安装".into(), DIM, None),
            Standing::Lost(_) => ("文件不见了".into(), EMBER, None),
            Standing::Resident(_) => ("随游戏目录加载".into(), GOLD, None),
        };
        let mut end = right;
        if state.is_some() {
            draw_switch(p, right, y, state, alpha);
            end -= 50.0;
        }
        p.text(&words, &PATH.align(Align::Right), end, y, tint.fade(alpha));
        let mut pinned = false;
        if let Some(host) = &self.host {
            pinned = self.places.pinned(&host.root);
            let y = row_y(PLACE);
            p.text("法魂位置", &LABEL.align(Align::Left), left, y, ink(PLACE));
            let place = shorten(p, &host.root.to_string_lossy(), &PATH, 310.0);
            p.text(&place, &PATH.align(Align::Right), right, y, GOLD.fade(alpha));
        }
        self.draw_choice(p, "打开完整配置文件", &LABEL, View::Form, MORE, alpha);
        self.draw_choice(p, "完成", &LABEL, View::Form, DONE, alpha);

        let hint = match self.cursor {
            row if self.moot(row) => "没有装无缝联机，不影响单人 · 回车打开它的下载页面",
            PASSWORD if self.form.password.is_empty() => "和朋友填一样的密码才能相遇，不能留空",
            PASSWORD => "和朋友填一样的密码才能相遇 · Ctrl+C 复制 · Ctrl+V 粘贴",
            row @ 1..ERSS => SWITCHES[row - 1].2,
            ERSS => match self.form.erss {
                Standing::Absent => "可选 · DLSS、FSR、XeSS 超分辨率和帧生成 · 回车看看怎么装",
                Standing::Off(_) => "可选 · ERSS 的超分辨率和帧生成，只影响自己的画面，同伴不用装",
                Standing::On(_) => "下次启动时生效 · 进游戏后按 Home 打开它的菜单",
                Standing::Lost(_) => "开关还开着，文件却不在了 · 回车重新安装",
                Standing::Resident(_) => "它装在游戏目录里，会自己加载 · 回车看看怎么改成由这里开关",
            },
            PLACE if pinned => "启动器就放在这个文件夹里，所以用的是它 · 回车打开",
            PLACE => "自动找到的位置 · 回车可以换成别处",
            MORE => "敌人强度、语音等更多选项，在记事本里修改",
            _ => "保存并返回",
        };
        if self.view == View::Form {
            p.text(hint, &NOTE, X, FORM_BOTTOM - 26.0, DIM.toward(GOLD, 0.35).fade(alpha));
        }
    }

    fn draw_password(&self, p: &Paint, right: f32, y: f32, alpha: f32) {
        let Form { password, caret, touched, .. } = &self.form;
        let style = LABEL.align(Align::Left);
        let editing = self.typing();
        // Long passwords scroll so the caret stays visible.
        const ROOM: f32 = 250.0;
        let (whole, before) = (p.width(password, &style), p.width(&password[..*caret], &style));
        let fits = whole <= ROOM;
        let left = if fits { right - whole } else { right - ROOM };
        let (text, caret_x) = if fits {
            (password.as_str(), left + before)
        } else {
            let mut start = 0;
            while p.width(&password[start..*caret], &style) > ROOM {
                start += 1;
            }
            let mut end = password.len();
            while p.width(&password[start..end], &style) > ROOM {
                end -= 1;
            }
            (&password[start..end], left + p.width(&password[start..*caret], &style))
        };
        p.text(text, &style, left, y, GOLD.toward(IVORY, editing as u8 as f32 * 0.6).fade(alpha));
        let under = if password.is_empty() { EMBER } else { DIM };
        p.line(
            (right - ROOM, y + 14.0),
            (right, y + 14.0),
            1.0,
            under.fade(alpha * if editing { 0.7 } else { 0.25 }),
        );
        let blink = touched.is_none_or(|at| at.elapsed().as_millis() % 1060 < 600);
        if editing && blink {
            p.line((caret_x + 1.0, y - 10.0), (caret_x + 1.0, y + 9.0), 1.4, IVORY.fade(alpha));
        }
    }

    /// Lettering for when the title art, which contains the logo, is missing.
    fn draw_logo(&self, p: &Paint, alpha: f32) {
        const NAME: Style = Style::capitals(92.0, 5.0);
        const SUB: Style = Style::capitals(31.0, 5.0);
        p.halo("ELDEN RING", &NAME, X, 236.0, 16.0, NIGHT.fade(alpha));
        p.text("ELDEN RING", &NAME, X, 236.0, Ink::hex(0xD9C08A).fade(alpha));
        p.halo("THE CONVERGENCE", &SUB, X, 322.0, 9.0, CYAN.fade(0.5 * alpha));
        p.text("THE CONVERGENCE", &SUB, X, 322.0, Ink::hex(0xA9DCE4).fade(alpha));
    }

    fn draw_caption(&self, p: &Paint, alpha: f32) {
        let hover = self.pointer.and_then(|(x, y)| caption_button(x, y));
        let ink = |index: usize| {
            if hover == Some(index) { IVORY.fade(alpha) } else { DIM.fade(0.7 * alpha) }
        };
        let (x, y) = CAPTION[0];
        p.line((x - 6.0, y), (x + 6.0, y), 1.2, ink(0));
        let (x, y) = CAPTION[1];
        p.line((x - 5.5, y - 5.5), (x + 5.5, y + 5.5), 1.2, ink(1));
        p.line((x - 5.5, y + 5.5), (x + 5.5, y - 5.5), 1.2, ink(1));
    }
}

const STATUS: f32 = 742.0;
/// Clear of the logo's tallest letter, so the edge does not cut through it.
const FORM_TOP: f32 = 156.0;
const FORM_BOTTOM: f32 = 650.0;
const NOTICE_WIDTH: f32 = 560.0;
/// Height of a line with a character.
const ROW: f32 = 31.0;
/// Centres of the minimise and close buttons.
const CAPTION: [(f32, f32); 2] = [(1200.0, 28.0), (1246.0, 28.0)];

/// Which window button, if any, is at this point.
pub fn caption_button(x: f32, y: f32) -> Option<usize> {
    CAPTION.iter().position(|(cx, cy)| (x - cx).abs() < 21.0 && (y - cy).abs() < 20.0)
}

/// On, off, or not known, ending at `right`.
fn draw_switch(p: &Paint, right: f32, y: f32, state: Option<bool>, alpha: f32) {
    let (word, tint) = match state {
        Some(true) => ("开", GOLD),
        Some(false) => ("关", DIM),
        None => ("—", DIM),
    };
    p.text(word, &LABEL.align(Align::Right), right, y, tint.fade(alpha));
    p.diamond(right - 32.0, y, 4.0, tint.fade(alpha * if state == Some(true) { 1.0 } else { 0.35 }));
}

/// The painted lower arc of the emblem. Mirrors `arc_y` in shaders.hlsl.
fn arc(x: f32) -> f32 {
    let u = (x - 956.0) / 330.0;
    658.04 - 124.133 * u * u - 23.01 * u.powi(4)
}

fn fresh(mode: Mode) -> Request {
    Request { mode, waived: Waived::default() }
}

/// Asks where exports should go, starting with the likeliest answers.
fn where_to() -> Fault {
    let body = "选一次就会记住，以后按一下就导出。\nU 盘换了盘符也认得。";
    let mut fault = Fault::new("存到哪里", body);
    if let Some(stick) = win::sticks().into_iter().next() {
        let label = format!("U 盘 {}", stick.to_string_lossy().trim_end_matches('\\'));
        fault = fault.choice(label, Act::ExportTo(stick));
    }
    if let Some(desktop) = win::known_folder(&FOLDERID_Desktop) {
        fault = fault.choice("桌面", Act::ExportTo(desktop));
    }
    fault.choice("选择文件夹", Act::PickPlace).choice("返回", Act::Back)
}

/// Cuts the middle out of a path that does not fit; its ends say the most.
fn shorten(p: &Paint, path: &str, style: &Style, room: f32) -> String {
    let whole = p.width(path, style);
    if whole <= room {
        return path.to_owned();
    }
    let letters: Vec<char> = path.chars().collect();
    let keep = ((letters.len() as f32 * room / whole) as usize).saturating_sub(3);
    let (head, tail) = (keep / 3, letters.len() - (keep - keep / 3));
    letters[..head].iter().chain(&['…']).chain(&letters[tail..]).collect()
}
