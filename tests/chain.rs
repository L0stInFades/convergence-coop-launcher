//! Drives the whole launch chain with real processes.
//!
//! This binary copies itself into a throwaway install as `me3.exe`,
//! `me3-launcher.exe` and `eldenring.exe`. Which one it plays is decided by the
//! name it was started under; what goes wrong is decided by `script.txt` next
//! to the fake game. Steam is replaced through the seams in `Host`.

use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::{Command, exit},
    sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    thread,
    time::{Duration, Instant, SystemTime},
};

use convergence_coop_launcher::engine::{
    Act, Event, Fault, Host, Mode, Patience, Request, Risk, Stage, Waived,
    baseline::{Baseline, Meter},
    config::Profile,
    erss,
    export::Place,
    steam::{self, Session},
    win,
};
use windows::{
    Win32::{
        Foundation::HWND,
        System::LibraryLoader::LoadLibraryW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, SW_HIDE, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

const USER: u32 = 7;

fn main() {
    let name = std::env::current_exe().unwrap();
    match name.file_name().unwrap().to_str().unwrap() {
        "me3.exe" => play_me3(),
        "me3-launcher.exe" => play_injector(),
        "eldenring.exe" => play_game(),
        _ => run_all(),
    }
}

// ---- the fakes --------------------------------------------------------------

fn argument(flag: &str) -> PathBuf {
    let mut args = std::env::args_os().skip_while(|arg| arg != flag);
    args.nth(1).unwrap_or_else(|| exit(64)).into()
}

fn script(game: &Path) -> Vec<String> {
    let text = fs::read_to_string(game.with_file_name("script.txt")).unwrap();
    text.lines().map(str::to_owned).collect()
}

/// Like the real one, reports success no matter what its launcher did.
fn play_me3() {
    if !std::env::args().any(|arg| arg == "--online=false") {
        exit(65);
    }
    let launcher = std::env::current_exe().unwrap().with_file_name("me3-launcher.exe");
    let _ = Command::new(launcher).args(std::env::args_os().skip(1)).status();
    exit(0);
}

fn play_injector() {
    let game = argument("--exe");
    let host = std::env::current_exe().unwrap().with_file_name("me3_mod_host.dll");
    let [act, logs] = &script(&game)[..] else { exit(66) };
    if act == "refuse" {
        let dir = Path::new(logs).join(argument("--profile").file_stem().unwrap());
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("run.log"),
            "\u{1b}[31mERROR\u{1b}[0m run: error=Steam is required to run this game\n",
        )
        .unwrap();
        exit(1);
    }
    let mut start = Command::new(&game);
    let _ = start.arg("--profile").arg(argument("--profile")).arg("--host").arg(host).status();
}

fn play_game() {
    let act = &script(&std::env::current_exe().unwrap())[0];
    if act == "linger" {
        thread::sleep(Duration::from_secs(60));
    }
    if act == "crash early" {
        exit(0xC000_0005u32 as i32);
    }
    let load = |dll: &Path| unsafe { LoadLibraryW(&HSTRING::from(dll)) }.is_ok();
    let mut natives = Profile::load(&argument("--profile")).unwrap().natives;
    if act == "half" {
        natives.remove(0);
    }
    assert!(load(&argument("--host")));
    for native in natives {
        assert!(load(&native.path) || native.optional);
    }
    if act == "half" || act == "no window" {
        thread::sleep(Duration::from_secs(30));
    }
    if act == "message box first" {
        // The class every `MessageBox` has.
        open_window(w!("#32770"));
        thread::sleep(Duration::from_millis(1800));
    }
    let window = open_window(w!("STATIC"));
    thread::sleep(Duration::from_millis(900));
    if act == "clumsy exit" || act == "stay behind" {
        let _ = unsafe { ShowWindow(window, SW_HIDE) };
        thread::sleep(Duration::from_secs(if act == "stay behind" { 30 } else { 2 }));
    }
    exit(match act.as_str() {
        "crash late" => 0xC000_0409u32 as i32,
        "clumsy exit" => 0x8000_0003u32 as i32,
        _ => 0,
    });
}

fn open_window(class: PCWSTR) -> HWND {
    // Out of sight, and out of the way of whoever is using this machine.
    unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            w!("ELDEN RING"),
            WS_POPUP | WS_VISIBLE,
            -4000,
            -4000,
            300,
            200,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap()
}

// ---- the bench --------------------------------------------------------------

static SESSION: AtomicU32 = AtomicU32::new(0);
static STEAM_STARTS: AtomicU32 = AtomicU32::new(0);
const ONLINE: u32 = 0;
const OFFLINE: u32 = 1;
const SIGNED_OUT: u32 = 2;
const ABSENT: u32 = 3;
/// Absent until someone starts it.
const ASLEEP: u32 = 4;

fn session(_: &Path) -> Session {
    match SESSION.load(SeqCst) {
        ONLINE => Session::Online(USER),
        OFFLINE => Session::Offline(USER),
        SIGNED_OUT => Session::SignedOut,
        _ => Session::Absent,
    }
}

fn start_steam(_: &Path) -> std::io::Result<()> {
    STEAM_STARTS.fetch_add(1, SeqCst);
    let _ = SESSION.compare_exchange(ASLEEP, ONLINE, SeqCst, SeqCst);
    Ok(())
}

struct Bench {
    base: PathBuf,
    host: Host,
}

/// What a launch reported.
struct Run {
    stages: Vec<Stage>,
    details: Vec<String>,
    entered: bool,
    /// Whether the game's own window was up when the launcher said so.
    window: bool,
    /// What it said about ERSS then, and whether that was in the game.
    erss: (Option<String>, bool),
    end: End,
}

#[derive(Debug, PartialEq)]
enum End {
    Left,
    Cancelled,
    Fault(Fault),
}

impl Run {
    fn fault(&self) -> &Fault {
        match &self.end {
            End::Fault(fault) => fault,
            other => panic!("expected a fault, got {other:?} after {:?}", self.stages),
        }
    }

    fn offers(&self, act: &Act) -> bool {
        self.fault().choices.iter().any(|(_, offered)| offered == act)
    }
}

impl Bench {
    fn new() -> Self {
        SESSION.store(ONLINE, SeqCst);
        STEAM_STARTS.store(0, SeqCst);
        let base = base();
        let _ = fs::remove_dir_all(&base);
        let (root, game) = (base.join("ConvergenceER"), base.join(r"Steam\steamapps\common\ELDEN RING\Game"));
        for dir in [&game, &root.join(r"me3\Windows"), &root.join(r"mod\dll"), &root.join("SeamlessCoop")] {
            fs::create_dir_all(dir).unwrap();
        }
        let me = std::env::current_exe().unwrap();
        for exe in [
            game.join("eldenring.exe"),
            root.join(r"me3\Windows\me3.exe"),
            root.join(r"me3\Windows\me3-launcher.exe"),
        ] {
            fs::copy(&me, exe).unwrap();
        }
        let dll = Path::new(r"C:\Windows\System32\version.dll");
        for name in [r"me3\Windows\me3_mod_host.dll", r"SeamlessCoop\ersc.dll", r"mod\dll\ErdTools.dll"] {
            fs::copy(dll, root.join(name)).unwrap();
        }
        let tools = "[[natives]]\npath = './../mod/dll/ErdTools.dll'\n";
        fs::write(root.join(r"me3\convergence.me3"), format!("savefile = \"ER0000.cnv\"\n{tools}")).unwrap();
        fs::write(
            root.join(r"me3\convergence - seamless.me3"),
            format!("[[natives]]\npath = './../SeamlessCoop/ersc.dll'\n{tools}"),
        )
        .unwrap();
        fs::write(root.join(r"mod\regulation.bin"), "rules").unwrap();
        fs::write(root.join(r"mod\scenery.dcx"), "a lake").unwrap();
        fs::write(
            base.join(format!(r"Steam\steamapps\appmanifest_{}.acf", steam::APP_ID)),
            r#""AppState" { "StateFlags" "4" "installdir" "ELDEN RING" }"#,
        )
        .unwrap();
        let bench = Self {
            host: Host {
                vault: base.join("vault"),
                saves: base.join("saves"),
                steam: base.join("Steam"),
                me3_logs: base.join("me3 logs"),
                root,
                session,
                start_steam,
                running: game_pids,
                patience: Patience {
                    steam: Duration::from_millis(900),
                    game: Duration::from_secs(20),
                    modules: Duration::from_secs(2),
                    window: Duration::from_secs(1),
                    farewell: Duration::from_secs(4),
                },
            },
            base,
        };
        bench.settings("friends7", "cnvco2");
        bench.act("play");
        bench.record();
        bench
    }

    fn game(&self) -> PathBuf {
        self.base.join(r"Steam\steamapps\common\ELDEN RING\Game\eldenring.exe")
    }

    fn act(&self, act: &str) {
        let text = format!("{act}\n{}", self.host.me3_logs.display());
        fs::write(self.game().with_file_name("script.txt"), text).unwrap();
    }

    fn settings(&self, password: &str, extension: &str) {
        let text = format!(
            "[PASSWORD]\r\ncooppassword = {password}\r\n[SAVE]\r\nsave_file_extension = {extension}\r\n"
        );
        fs::write(self.host.root.join(r"SeamlessCoop\ersc_settings.ini"), text).unwrap();
    }

    /// Accepts the folder as it is, for the version this binary carries.
    fn record(&self) {
        let version = win::dotted(win::version_of(&self.game()).expect("version resource"));
        Baseline::capture(&self.host.root, version, "测试".into(), &Meter::default())
            .and_then(|baseline| baseline.store(&self.host.vault))
            .unwrap();
    }

    /// Puts ERSS into the mod folder, switched on.
    fn erss(&self) -> PathBuf {
        let dir = self.host.root.join("ERSS-6.2.1");
        fs::create_dir_all(dir.join(r"ERSS\bin")).unwrap();
        fs::copy(r"C:\Windows\System32\version.dll", dir.join("ERSS.dll")).unwrap();
        let copy = erss::installed(&self.host.root).unwrap();
        erss::switch_on(&self.host.vault, &self.host.root, &copy).unwrap();
        copy.dll
    }

    fn save(&self, name: &str) -> PathBuf {
        let dir = self.host.saves.join(steam::id64(USER).to_string());
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    fn launch(&self, mode: Mode, waived: Waived) -> Run {
        self.launch_while(mode, waived, |_, _| {})
    }

    /// `watch` sees every stage as it begins and may raise the stop flag.
    fn launch_while(&self, mode: Mode, waived: Waived, watch: impl Fn(Stage, &AtomicBool)) -> Run {
        let stop = AtomicBool::new(false);
        let run = RefCell::new(Run {
            stages: vec![],
            details: vec![],
            entered: false,
            window: false,
            erss: (None, false),
            end: End::Cancelled,
        });
        self.host.launch(Request { mode, waived }, &stop, &|event| {
            let mut run = run.borrow_mut();
            match event {
                Event::Stage(stage) => {
                    run.stages.push(stage);
                    watch(stage, &stop);
                }
                Event::Detail(detail) => run.details.push(detail),
                Event::Entered { pid, erss } => {
                    assert_eq!(game_pids(), [pid]);
                    run.entered = true;
                    run.window = win::window_of(pid).is_some();
                    let modules = win::Process::open(pid).unwrap().modules();
                    run.erss = (erss, modules.iter().any(|dll| dll.ends_with("ERSS.dll")));
                }
                Event::Left => run.end = End::Left,
                Event::Cancelled => run.end = End::Cancelled,
                Event::Fault(fault) => run.end = End::Fault(fault),
            }
        });
        run.into_inner()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        for pid in game_pids() {
            let _ = win::terminate(pid);
        }
        // Image files stay locked for a moment after their process ends.
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::remove_dir_all(&self.base).is_err() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn base() -> PathBuf {
    std::env::temp_dir().canonicalize().unwrap().join(format!("gate 链路 {}", std::process::id()))
}

/// Only the fakes. The real game may be running, and is none of our business.
fn pids_of(name: &str) -> Vec<u32> {
    let ours = |pid: &u32| {
        let image = win::image_of(*pid).and_then(|image| image.canonicalize().ok());
        image.is_some_and(|image| image.starts_with(base()))
    };
    win::pids_named(name).into_iter().filter(ours).collect()
}

fn game_pids() -> Vec<u32> {
    pids_of("eldenring.exe")
}

const NONE: Waived = Waived { version: false, offline: false, save: false };

// ---- the cases --------------------------------------------------------------

fn enters_and_leaves_in_both_modes() {
    let bench = Bench::new();
    let save = bench.save("ER0000.cnvco2");
    fs::write(&save, b"BND4 my hero").unwrap();
    for mode in [Mode::Coop, Mode::Solo] {
        let run = bench.launch(mode, NONE);
        assert_eq!((run.end, run.entered), (End::Left, true), "{mode:?}");
        assert_eq!(run.stages, Stage::ALL);
    }
    let shelf = bench.host.shelf().join(steam::id64(USER).to_string());
    let copy = fs::read_dir(shelf).unwrap().next().unwrap().unwrap().path().join("ER0000.cnvco2");
    assert_eq!(fs::read(copy).unwrap(), b"BND4 my hero");
}

fn me3_reporting_success_is_not_believed() {
    let bench = Bench::new();
    bench.act("refuse");
    let run = bench.launch(Mode::Coop, NONE);
    assert!(!run.entered);
    assert_eq!(run.stages.last(), Some(&Stage::Inject));
    assert!(run.fault().body.contains("Steam is required to run this game"), "{:?}", run.fault());
    assert!(run.offers(&Act::Retry));
}

fn a_crash_while_loading_is_explained() {
    let bench = Bench::new();
    bench.act("crash early");
    let run = bench.launch(Mode::Coop, NONE);
    assert!(!run.entered);
    assert!(run.fault().body.contains("内存访问冲突"), "{:?}", run.fault());
}

fn a_crash_while_playing_is_reported() {
    let bench = Bench::new();
    bench.act("crash late");
    let run = bench.launch(Mode::Coop, NONE);
    assert!(run.entered);
    assert!(run.fault().body.contains("0xc0000409"), "{:?}", run.fault());
}

/// Seamless Co-op shows one when it lacks a translation.
fn a_message_box_is_not_the_game() {
    let bench = Bench::new();
    bench.act("message box first");
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!((run.entered, run.window, run.end), (true, true, End::Left));
    assert!(run.details.iter().any(|detail| detail.contains("弹出了提示")), "{:?}", run.details);
}

/// What a modded game does when the player simply closes it.
fn stumbling_after_the_window_closed_is_not_a_crash() {
    let bench = Bench::new();
    bench.act("clumsy exit");
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!((run.entered, run.end), (true, End::Left));
}

fn a_game_that_stays_behind_can_be_ended() {
    let bench = Bench::new();
    bench.act("stay behind");
    let run = bench.launch(Mode::Coop, NONE);
    assert!(run.entered);
    assert!(run.offers(&Act::Kill(game_pids()[0])), "{:?}", run.fault());
}

fn translations_may_be_replaced() {
    let bench = Bench::new();
    let locale = bench.host.root.join(r"SeamlessCoop\locale");
    fs::create_dir_all(&locale).unwrap();
    fs::write(locale.join("schinese.json"), "{}").unwrap();
    bench.record();
    fs::write(locale.join("schinese.json"), "{ \"CREDITS\": \"someone else\" }").unwrap();
    assert_eq!(bench.launch(Mode::Coop, NONE).end, End::Left);
}

fn a_partly_modded_game_does_not_pass() {
    let bench = Bench::new();
    bench.act("half");
    let run = bench.launch(Mode::Coop, NONE);
    assert!(!run.entered);
    assert!(run.fault().body.contains("ersc.dll"), "{:?}", run.fault());
    assert!(run.offers(&Act::Kill(game_pids()[0])));
}

fn a_slow_window_is_not_a_failure() {
    let bench = Bench::new();
    bench.act("no window");
    let stopper = thread::spawn(|| {
        thread::sleep(Duration::from_secs(4));
        game_pids().into_iter().for_each(|pid| win::terminate(pid).unwrap());
    });
    let run = bench.launch(Mode::Coop, NONE);
    stopper.join().unwrap();
    assert_eq!((run.entered, run.end), (true, End::Left));
}

/// The stock script silently falls back to solo here, with a different save.
fn a_quarantined_dll_stops_the_launch() {
    let bench = Bench::new();
    fs::remove_file(bench.host.root.join(r"SeamlessCoop\ersc.dll")).unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!(run.stages.last(), Some(&Stage::Verify));
    assert!(run.fault().body.contains("SeamlessCoop/ersc.dll"), "{:?}", run.fault());
    assert!(run.fault().body.contains("杀毒软件"));
    assert!(game_pids().is_empty());
}

/// Seamless Co-op is a separate download, and not everyone wants it.
fn playing_alone_does_without_seamless() {
    let bench = Bench::new();
    fs::remove_dir_all(bench.host.root.join("SeamlessCoop")).unwrap();
    assert_eq!(bench.launch(Mode::Solo, NONE).end, End::Left);
    let run = bench.launch(Mode::Coop, NONE);
    let leads_to_it = |act: &Act| matches!(act, Act::Visit(page) if page.contains("Seamless"));
    assert!(run.fault().choices.iter().any(|(_, act)| leads_to_it(act)), "{:?}", run.fault());
}

fn a_changed_file_needs_consent() {
    let bench = Bench::new();
    let native = bench.host.root.join(r"mod\dll\ErdTools.dll");
    fs::copy(r"C:\Windows\System32\winmm.dll", &native).unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert!(run.offers(&Act::Trust), "{:?}", run.fault());
    assert!(run.fault().body.contains("mod/dll/ErdTools.dll"), "{:?}", run.fault());
    bench.record();
    assert_eq!(bench.launch(Mode::Coop, NONE).end, End::Left);
}

/// Updates change the rules, and also drop files the old version had.
fn a_new_release_is_recorded_once() {
    let bench = Bench::new();
    fs::write(bench.host.root.join(r"mod\regulation.bin"), "other rules").unwrap();
    fs::remove_file(bench.host.root.join(r"mod\scenery.dcx")).unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert!(run.offers(&Act::Trust), "{:?}", run.fault());
    assert!(run.fault().body.contains("不是同一个版本"), "{:?}", run.fault());
    bench.record();
    assert_eq!(bench.launch(Mode::Coop, NONE).end, End::Left);
}

fn a_dll_planted_beside_me3_stops_the_launch() {
    let bench = Bench::new();
    fs::write(bench.host.root.join(r"me3\Windows\version.dll"), "not from here").unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!(run.stages.last(), Some(&Stage::Verify));
    assert!(run.fault().body.contains("me3/Windows/version.dll"), "{:?}", run.fault());
}

fn checked_files_cannot_be_swapped_before_they_run() {
    let bench = Bench::new();
    let root = bench.host.root.clone();
    let refused = AtomicU32::new(0);
    let run = bench.launch_while(Mode::Coop, NONE, |stage, _| {
        if stage == Stage::Inject {
            for name in [r"me3\Windows\me3.exe", r"SeamlessCoop\ersc.dll", r"me3\convergence - seamless.me3"]
            {
                let path = root.join(name);
                let write = OpenOptions::new().write(true).open(&path);
                let moved = fs::rename(&path, path.with_extension("bak"));
                refused.fetch_add((write.is_err() && moved.is_err()) as u32, SeqCst);
            }
        }
    });
    assert_eq!(run.end, End::Left);
    assert_eq!(refused.load(SeqCst), 3);
}

fn a_running_game_is_left_alone() {
    let bench = Bench::new();
    bench.act("linger");
    let mut game = Command::new(bench.game()).spawn().unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!(run.stages, [Stage::Locate]);
    assert!(!run.offers(&Act::Kill(game.id())), "it may still be loading: {:?}", run.fault());
    assert!(game.try_wait().unwrap().is_none(), "still running");
    game.kill().unwrap();
}

fn sleeping_steam_is_started_once() {
    let bench = Bench::new();
    SESSION.store(ASLEEP, SeqCst);
    assert_eq!(bench.launch(Mode::Coop, NONE).end, End::Left);
    assert_eq!(STEAM_STARTS.load(SeqCst), 1);
}

fn steam_that_never_signs_in_gives_up() {
    let bench = Bench::new();
    for state in [SIGNED_OUT, ABSENT] {
        SESSION.store(state, SeqCst);
        let run = bench.launch(Mode::Coop, NONE);
        assert_eq!(run.stages.last(), Some(&Stage::Steam));
        assert!(run.offers(&Act::Retry));
    }
}

fn offline_steam_only_blocks_coop() {
    let bench = Bench::new();
    SESSION.store(OFFLINE, SeqCst);
    assert!(bench.launch(Mode::Coop, NONE).offers(&Act::Waive(Risk::Offline)));
    assert_eq!(bench.launch(Mode::Coop, Waived { offline: true, ..NONE }).end, End::Left);
    assert_eq!(bench.launch(Mode::Solo, NONE).end, End::Left);
}

fn settings_that_would_hurt_are_caught() {
    let bench = Bench::new();
    bench.settings("", "cnvco2");
    assert!(bench.launch(Mode::Coop, NONE).offers(&Act::Settings));
    for extension in ["sl2", "CO2"] {
        bench.settings("friends7", extension);
        assert!(bench.launch(Mode::Coop, NONE).fault().body.contains("原版"));
    }
}

fn a_new_game_version_is_asked_about_once() {
    let bench = Bench::new();
    let mut baseline = Baseline::load(&bench.host.vault);
    baseline.game = "9.9.9.9".into();
    baseline.store(&bench.host.vault).unwrap();
    assert!(bench.launch(Mode::Coop, NONE).offers(&Act::Waive(Risk::Version)));
    assert_eq!(bench.launch(Mode::Coop, Waived { version: true, ..NONE }).end, End::Left);
    assert_eq!(bench.launch(Mode::Coop, NONE).end, End::Left, "it worked, so it is known now");
}

fn a_damaged_save_is_not_played_over() {
    let bench = Bench::new();
    fs::write(bench.save("ER0000.cnvco2"), [0u8; 512]).unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!(run.stages.last(), Some(&Stage::Save));
    assert!(run.offers(&Act::Waive(Risk::Save)));
    assert_eq!(bench.launch(Mode::Coop, Waived { save: true, ..NONE }).end, End::Left);
}

fn an_updating_game_is_not_started() {
    let bench = Bench::new();
    let manifest = bench.base.join(format!(r"Steam\steamapps\appmanifest_{}.acf", steam::APP_ID));
    fs::write(manifest, r#""AppState" { "StateFlags" "1030" "installdir" "ELDEN RING" }"#).unwrap();
    assert!(bench.launch(Mode::Coop, NONE).fault().title.contains("正在更新"));
}

/// Unpacking it is not consent.
fn erss_stays_out_until_switched_on() {
    let bench = Bench::new();
    bench.erss();
    erss::switch_off(&bench.host.vault).unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!((run.end, run.erss), (End::Left, (None, false)));
}

fn erss_comes_along_when_switched_on() {
    let bench = Bench::new();
    let dll = bench.erss();
    for mode in [Mode::Coop, Mode::Solo] {
        let run = bench.launch_while(mode, NONE, |stage, _| {
            if stage == Stage::Inject {
                assert!(fs::remove_file(&dll).is_err(), "sealed like the rest of the chain");
            }
        });
        assert_eq!((run.end, run.stages.len()), (End::Left, Stage::ALL.len()), "{mode:?}");
        assert!(run.erss.1 && run.erss.0.unwrap().contains("ERSS 6.2.1 已载入"));
    }
}

fn an_erss_that_does_not_load_costs_only_erss() {
    let bench = Bench::new();
    fs::write(bench.erss(), "not a library").unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!((run.end, run.entered), (End::Left, true));
    assert!(!run.erss.1 && run.erss.0.unwrap().contains("没能载入"));
}

fn a_crash_with_erss_offers_to_leave_it_out() {
    let bench = Bench::new();
    bench.erss();
    for act in ["crash early", "crash late"] {
        bench.act(act);
        let run = bench.launch(Mode::Coop, NONE);
        assert!(run.offers(&Act::WithoutErss), "{act}: {:?}", run.fault());
    }
    erss::switch_off(&bench.host.vault).unwrap();
    assert!(!bench.launch(Mode::Coop, NONE).offers(&Act::WithoutErss));
}

/// Antivirus software likes neither injectors nor packed libraries.
fn an_erss_that_vanished_is_asked_about() {
    let bench = Bench::new();
    fs::remove_file(bench.erss()).unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!(run.stages.last(), Some(&Stage::Verify));
    assert!(run.offers(&Act::WithoutErss) && run.offers(&Act::FindErss), "{:?}", run.fault());
    assert!(game_pids().is_empty());
}

/// There it has a loader of its own.
fn erss_in_the_games_folder_is_not_loaded_twice() {
    let bench = Bench::new();
    bench.erss();
    fs::write(bench.game().with_file_name("ERSS.dll"), "").unwrap();
    let run = bench.launch(Mode::Coop, NONE);
    assert_eq!((run.end, run.erss), (End::Left, (None, false)));
}

/// Nobody has to stop playing first, and the game does not notice.
fn saves_are_exported_in_the_middle_of_a_game() {
    let bench = Bench::new();
    fs::write(bench.save("ER0000.cnvco2"), b"BND4 my hero").unwrap();
    let place = Place::new(bench.base.join("memory stick"));
    let (export, end) = (RefCell::new(None), RefCell::new(End::Cancelled));
    let request = Request { mode: Mode::Coop, waived: NONE };
    bench.host.launch(request, &AtomicBool::new(false), &|event| match event {
        Event::Entered { .. } => *export.borrow_mut() = bench.host.export(&place, &Meter::default()).ok(),
        Event::Left => *end.borrow_mut() = End::Left,
        Event::Fault(fault) => *end.borrow_mut() = End::Fault(fault),
        _ => {}
    });
    let export = export.into_inner().expect("an archive");
    assert_eq!((end.into_inner(), export.live, export.saves), (End::Left, true, 1));
    assert!(export.path.is_file());
    assert_eq!(Place::recall(&bench.host.vault), Some(place), "the next one goes there too");
}

fn cancelling_leaves_nothing_behind() {
    let bench = Bench::new();
    bench.act("half");
    let flag = AtomicBool::new(false);
    let run = thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = SystemTime::now() + Duration::from_secs(10);
            while game_pids().is_empty() && SystemTime::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            flag.store(true, SeqCst);
        });
        let end = RefCell::new(End::Left);
        bench.host.launch(Request { mode: Mode::Coop, waived: NONE }, &flag, &|event| match event {
            Event::Cancelled => *end.borrow_mut() = End::Cancelled,
            Event::Fault(fault) => *end.borrow_mut() = End::Fault(fault),
            _ => {}
        });
        end.into_inner()
    });
    assert_eq!(run, End::Cancelled);
    thread::sleep(Duration::from_millis(300));
    assert!(game_pids().is_empty() && pids_of("me3-launcher.exe").is_empty());
}

fn run_all() {
    let wanted = std::env::args().skip(1).find(|arg| !arg.starts_with('-')).unwrap_or_default();
    macro_rules! cases {
        ($($case:ident),* $(,)?) => { [$((stringify!($case), $case as fn())),*] };
    }
    let cases = cases![
        enters_and_leaves_in_both_modes,
        me3_reporting_success_is_not_believed,
        a_crash_while_loading_is_explained,
        a_crash_while_playing_is_reported,
        a_message_box_is_not_the_game,
        stumbling_after_the_window_closed_is_not_a_crash,
        a_game_that_stays_behind_can_be_ended,
        translations_may_be_replaced,
        a_partly_modded_game_does_not_pass,
        a_slow_window_is_not_a_failure,
        a_quarantined_dll_stops_the_launch,
        playing_alone_does_without_seamless,
        a_changed_file_needs_consent,
        a_new_release_is_recorded_once,
        a_dll_planted_beside_me3_stops_the_launch,
        checked_files_cannot_be_swapped_before_they_run,
        a_running_game_is_left_alone,
        sleeping_steam_is_started_once,
        steam_that_never_signs_in_gives_up,
        offline_steam_only_blocks_coop,
        settings_that_would_hurt_are_caught,
        a_new_game_version_is_asked_about_once,
        a_damaged_save_is_not_played_over,
        an_updating_game_is_not_started,
        erss_stays_out_until_switched_on,
        erss_comes_along_when_switched_on,
        an_erss_that_does_not_load_costs_only_erss,
        a_crash_with_erss_offers_to_leave_it_out,
        an_erss_that_vanished_is_asked_about,
        erss_in_the_games_folder_is_not_loaded_twice,
        saves_are_exported_in_the_middle_of_a_game,
        cancelling_leaves_nothing_behind,
    ];
    let mut failed = 0;
    for (name, case) in cases.into_iter().filter(|(name, _)| name.contains(&wanted)) {
        let begun = Instant::now();
        let passed = std::panic::catch_unwind(case).is_ok();
        failed += !passed as u32;
        println!("{} {name} ({:.1}s)", if passed { "ok  " } else { "FAIL" }, begun.elapsed().as_secs_f32());
    }
    exit((failed > 0) as i32);
}
