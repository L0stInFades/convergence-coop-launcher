//! Safe wrappers over the few Win32 calls the launch chain needs.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use windows::{
    Win32::{
        Foundation::{FILETIME, HANDLE, HMODULE, HWND, LPARAM, RECT, SYSTEMTIME, WAIT_OBJECT_0},
        Storage::FileSystem::{
            GetDriveTypeW, GetFileVersionInfoSizeW, GetFileVersionInfoW, GetLogicalDrives,
            GetVolumeInformationW, MOVEFILE_WRITE_THROUGH, MoveFileExW, VS_FIXEDFILEINFO, VerQueryValueW,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoTaskMemFree, CoUninitialize,
            },
            Diagnostics::{
                Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode, THREAD_ERROR_MODE},
                ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                    TH32CS_SNAPPROCESS,
                },
            },
            ProcessStatus::{EnumProcessModulesEx, GetModuleFileNameExW, LIST_MODULES_64BIT},
            Registry::{HKEY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW},
            SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime},
            Threading::{
                GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
                PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                PROCESS_TERMINATE, PROCESS_VM_READ, QueryFullProcessImageNameW, TerminateProcess,
                WaitForSingleObject,
            },
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        },
        UI::{
            Shell::{
                Common::COMDLG_FILTERSPEC, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog,
                IFileOpenDialog, ILCreateFromPathW, ILFree, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
                SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteW,
            },
            WindowsAndMessaging::{
                EnumWindows, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
                IsWindowVisible, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
            },
        },
    },
    core::{BOOL, GUID, HSTRING, PCWSTR, PWSTR, w},
};

pub fn raw(handle: &impl AsRawHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

/// Takes ownership of a handle returned by a successful Win32 call.
pub fn own(handle: HANDLE) -> OwnedHandle {
    unsafe { OwnedHandle::from_raw_handle(handle.0) }
}

pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn from_wide(buf: &[u16]) -> OsString {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
}

// ---- registry ---------------------------------------------------------------

pub fn reg_u32(root: HKEY, path: &str, name: &str) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    let status = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(path),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

pub fn reg_str(root: HKEY, path: &str, name: &str) -> Option<OsString> {
    let (path, name) = (HSTRING::from(path), HSTRING::from(name));
    let mut size = 0u32;
    unsafe {
        RegGetValueW(root, &path, &name, RRF_RT_REG_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; size as usize / 2 + 1];
        size = (buf.len() * 2) as u32;
        RegGetValueW(root, &path, &name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
            .ok()
            .ok()?;
        Some(from_wide(&buf))
    }
}

// ---- processes --------------------------------------------------------------

pub fn pids_named(name: &str) -> Vec<u32> {
    let mut found = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let snapshot = own(snapshot);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(raw(&snapshot), &mut entry).is_ok();
        while more {
            if from_wide(&entry.szExeFile).eq_ignore_ascii_case(name) {
                found.push(entry.th32ProcessID);
            }
            more = Process32NextW(raw(&snapshot), &mut entry).is_ok();
        }
    }
    found
}

fn open(pid: u32, rights: PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    unsafe { OpenProcess(rights, false, pid) }.ok().map(own)
}

/// Full image path; works across integrity levels (an elevated Steam, say).
pub fn image_of(pid: u32) -> Option<PathBuf> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(raw(&process), PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    }
    .ok()?;
    Some(OsString::from_wide(&buf[..len as usize]).into())
}

pub fn terminate(pid: u32) -> io::Result<()> {
    let process = open(pid, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE).ok_or_else(io::Error::last_os_error)?;
    unsafe {
        TerminateProcess(raw(&process), 1)?;
        WaitForSingleObject(raw(&process), 5000);
    }
    Ok(())
}

pub struct Process {
    handle: OwnedHandle,
    pub pid: u32,
}

impl Process {
    pub fn open(pid: u32) -> Option<Self> {
        let rights = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE;
        open(pid, rights).map(|handle| Self { handle, pid })
    }

    /// Exit code once the process has ended.
    pub fn exited(&self) -> Option<u32> {
        self.ended_within(Duration::ZERO)
    }

    /// Exit code if the process ends within `time`.
    pub fn ended_within(&self, time: Duration) -> Option<u32> {
        unsafe {
            if WaitForSingleObject(raw(&self.handle), time.as_millis() as u32) != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0;
            GetExitCodeProcess(raw(&self.handle), &mut code).ok()?;
            Some(code)
        }
    }

    pub fn age(&self) -> Duration {
        let mut times = [FILETIME::default(); 4];
        let [born, exit, kernel, user] = &mut times;
        if unsafe { GetProcessTimes(raw(&self.handle), born, exit, kernel, user) }.is_err() {
            return Duration::ZERO;
        }
        let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
        let now = ticks(unsafe { GetSystemTimeAsFileTime() });
        Duration::from_nanos(now.saturating_sub(ticks(times[0])) * 100)
    }

    /// Full paths of every loaded module. Empty while the loader is still busy.
    pub fn modules(&self) -> Vec<PathBuf> {
        let mut handles = vec![HMODULE::default(); 512];
        loop {
            let bytes = size_of_val(&handles[..]) as u32;
            let mut needed = 0;
            let listed = unsafe {
                EnumProcessModulesEx(
                    raw(&self.handle),
                    handles.as_mut_ptr(),
                    bytes,
                    &mut needed,
                    LIST_MODULES_64BIT,
                )
            };
            if listed.is_err() {
                return Vec::new();
            }
            let count = needed as usize / size_of::<HMODULE>();
            if count > handles.len() {
                handles.resize(count + 64, HMODULE::default());
                continue;
            }
            let mut buf = [0u16; 1024];
            return handles[..count]
                .iter()
                .filter_map(|&module| {
                    let len = unsafe { GetModuleFileNameExW(Some(raw(&self.handle)), Some(module), &mut buf) }
                        as usize;
                    (len > 0).then(|| OsString::from_wide(&buf[..len]).into())
                })
                .collect();
        }
    }
}

// ---- windows ----------------------------------------------------------------

/// The main window of a process. Message boxes do not count: mods put up their
/// own, sometimes before the game has a window at all.
pub fn window_of(pid: u32) -> Option<HWND> {
    visible_window(pid, false)
}

/// A message box the process is showing.
pub fn dialog_of(pid: u32) -> Option<HWND> {
    visible_window(pid, true)
}

/// What to show someone who asks for the game: its window, or else the message
/// box that is holding it up.
pub fn front_of(pid: u32) -> Option<HWND> {
    window_of(pid).or_else(|| dialog_of(pid))
}

fn visible_window(pid: u32, dialog: bool) -> Option<HWND> {
    /// Class of every standard dialog, `MessageBox` included.
    const DIALOG: &str = "#32770";
    struct Search {
        pid: u32,
        dialog: bool,
        hit: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> BOOL {
        unsafe {
            let search = &mut *(param.0 as *mut Search);
            let (mut owner, mut rect, mut class) = (0, RECT::default(), [0u16; 32]);
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner == search.pid
                && IsWindowVisible(hwnd).as_bool()
                && GetWindowRect(hwnd, &mut rect).is_ok()
                && rect.right - rect.left > 100
            {
                GetClassNameW(hwnd, &mut class);
                if (from_wide(&class) == DIALOG) == search.dialog {
                    search.hit = Some(hwnd);
                }
            }
            search.hit.is_none().into()
        }
    }
    let mut search = Search { pid, dialog, hit: None };
    // EnumWindows reports an error when the callback stops it early; that is the hit.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    search.hit
}

pub fn bring_to_front(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Opens a file, folder or web address with its default handler.
pub fn shell_open(target: impl AsRef<OsStr>) {
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(target.as_ref()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
}

/// Shows a file in its folder. Explorer takes a moment to come up, so this
/// happens aside.
pub fn reveal(file: PathBuf) {
    thread::spawn(move || unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() {
            let item = ILCreateFromPathW(&HSTRING::from(&*file));
            if !item.is_null() {
                let _ = SHOpenFolderAndSelectItems(item, None, 0);
                ILFree(Some(item));
            }
            CoUninitialize();
        }
    });
}

/// Lets the user point at a file of one kind, such as `*.7z`, or at a folder
/// when no kind is given. `None` when they change their mind.
pub fn pick(owner: HWND, title: &str, kind: Option<&str>) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        if let Some(kind) = kind.map(HSTRING::from) {
            let kind = PCWSTR(kind.as_ptr());
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: kind, pszSpec: kind }]).ok()?;
        } else {
            options |= FOS_PICKFOLDERS;
        }
        dialog.SetOptions(options).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.Show(Some(owner)).ok()?;
        Some(take_path(dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?))
    }
}

// ---- folders ----------------------------------------------------------------

/// Where Windows keeps a well-known folder, even if the user moved it.
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok().map(|path| take_path(path)) }
}

/// Copies a path that Windows allocated, and frees the original.
unsafe fn take_path(path: PWSTR) -> PathBuf {
    unsafe {
        let copy = OsString::from_wide(path.as_wide()).into();
        CoTaskMemFree(Some(path.0.cast()));
        copy
    }
}

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

fn drives_of(kinds: &[u32]) -> Vec<PathBuf> {
    let present = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(bit, _)| present >> bit & 1 == 1)
        .map(|(_, letter)| format!("{letter}:\\"))
        .filter(|root| kinds.contains(&unsafe { GetDriveTypeW(&HSTRING::from(root)) }))
        .map(PathBuf::from)
        .collect()
}

/// Roots of all built-in and permanently attached drives.
pub fn fixed_drives() -> Vec<PathBuf> {
    drives_of(&[DRIVE_FIXED])
}

/// Roots of the memory sticks and cards that are plugged in.
pub fn sticks() -> Vec<PathBuf> {
    // A card reader keeps its letter while it is empty.
    drives_of(&[DRIVE_REMOVABLE]).into_iter().filter(|root| volume_id(root).is_some()).collect()
}

/// Roots of everything local that can be written to.
pub fn drives() -> Vec<PathBuf> {
    drives_of(&[DRIVE_REMOVABLE, DRIVE_FIXED])
}

/// Whether a path leads to something that gets unplugged.
pub fn on_a_stick(path: &Path) -> bool {
    let Some(root) = path.ancestors().last() else { return false };
    sticks().iter().any(|stick| stick.as_os_str().eq_ignore_ascii_case(root))
}

/// The number that a volume was given when it was formatted, and that it keeps
/// under every letter. `None` if there is no such drive, or nothing in it.
pub fn volume_id(path: &Path) -> Option<u32> {
    let root = HSTRING::from(path.ancestors().last()?);
    let (mut id, mut before) = (0, THREAD_ERROR_MODE::default());
    unsafe {
        // An empty drive would otherwise ask for a disk, in a message box.
        let _ = SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&mut before));
        let known = GetVolumeInformationW(&root, None, Some(&mut id), None, None, None);
        let _ = SetThreadErrorMode(before, None);
        known.ok()?;
    }
    Some(id)
}

// ---- files ------------------------------------------------------------------

/// Renames a file, on the disk itself. Fails if the name is taken.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    unsafe { MoveFileExW(&HSTRING::from(from), &HSTRING::from(to), MOVEFILE_WRITE_THROUGH) }
        // The code of the Win32 error is in the lower half.
        .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

pub type Version = [u16; 4];

pub fn dotted(v: Version) -> String {
    format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3])
}

pub fn version_of(path: &Path) -> Option<Version> {
    let name = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&name, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&name, None, size, data.as_mut_ptr().cast()).ok()?;
        let (mut fixed, mut len) = (std::ptr::null_mut(), 0);
        if !VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut fixed, &mut len).as_bool() {
            return None;
        }
        let info = fixed.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let (high, low) = (info.dwFileVersionMS, info.dwFileVersionLS);
        Some([(high >> 16) as u16, high as u16, (low >> 16) as u16, low as u16])
    }
}

/// The system's own words for an error, without Rust's numeric suffix.
pub fn reason(error: &io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or_default().trim_end().to_owned()
}

/// Whether two paths name the same file, whatever their spelling.
pub fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

// ---- time -------------------------------------------------------------------

/// Local time as `20261224-153012`, which also sorts chronologically.
pub fn stamp() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// What clocks and calendars here showed at a certain moment.
pub fn local(time: SystemTime) -> SYSTEMTIME {
    /// From 1601, where Windows starts counting, to 1970.
    const HEAD_START: Duration = Duration::from_secs(11_644_473_600);
    let ticks = (time.duration_since(UNIX_EPOCH).unwrap_or_default() + HEAD_START).as_nanos() as u64 / 100;
    let ticks = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut universal, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        let _ = FileTimeToSystemTime(&ticks, &mut universal);
        let _ = SystemTimeToTzSpecificLocalTime(None, &universal, &mut local);
    }
    local
}

pub fn clock() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}
