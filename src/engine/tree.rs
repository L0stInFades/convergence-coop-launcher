//! Starts a process inside a job object, so every descendant is tracked by the
//! kernel instead of being guessed from process names.
//!
//! me3 starts me3-launcher, which starts the game. me3 exits with code 0 even
//! when its launcher fails, so exit codes prove nothing; the job's birth and
//! death notifications do.

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::windows::{ffi::OsStrExt, io::OwnedHandle},
    path::Path,
    ptr,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
        System::{
            IO::{CreateIoCompletionPort, GetQueuedCompletionStatus},
            JobObjects::{
                CreateJobObjectW, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
                JobObjectAssociateCompletionPortInformation, SetInformationJobObject, TerminateJobObject,
            },
            SystemServices::{
                JOB_OBJECT_MSG_ABNORMAL_EXIT_PROCESS, JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO,
                JOB_OBJECT_MSG_EXIT_PROCESS, JOB_OBJECT_MSG_NEW_PROCESS,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
                EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
                LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
                STARTUPINFOW, UpdateProcThreadAttribute,
            },
        },
    },
    core::{HSTRING, PCWSTR, PWSTR},
};

use super::win::{own, raw};

#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Born(u32),
    Died(u32),
    /// The last process of the tree is gone.
    Empty,
    /// Nothing happened within the timeout.
    Quiet,
}

pub struct Tree {
    job: OwnedHandle,
    port: OwnedHandle,
}

impl Tree {
    /// `output` receives the child's stdout and stderr. A file rather than a
    /// pipe: the child outlives this launcher and must never write to a closed end.
    ///
    /// The job carries no kill-on-close limit, so closing the launcher leaves
    /// the game running.
    pub fn spawn(exe: &Path, args: &[&OsStr], cwd: &Path, output: &File) -> io::Result<Self> {
        unsafe {
            let job = own(CreateJobObjectW(None, PCWSTR::null())?);
            let port = own(CreateIoCompletionPort(INVALID_HANDLE_VALUE, None, 0, 1)?);
            let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
                CompletionKey: ptr::null_mut(),
                CompletionPort: raw(&port),
            };
            SetInformationJobObject(
                raw(&job),
                JobObjectAssociateCompletionPortInformation,
                (&raw const link).cast(),
                size_of_val(&link) as u32,
            )?;
            SetHandleInformation(raw(output), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;

            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(None, 2, None, &mut size);
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
            InitializeProcThreadAttributeList(Some(list), 2, None, &mut size)?;

            // The kernel puts the child into the job at birth, before it can run
            // a single instruction, and it inherits this one handle only.
            let jobs = [raw(&job)];
            let inherited = [raw(output)];
            let attribute = |key: u32, value: &[windows::Win32::Foundation::HANDLE]| {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    key as usize,
                    Some(value.as_ptr().cast()),
                    size_of_val(value),
                    None,
                    None,
                )
            };
            let ready = attribute(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)
                .and_then(|()| attribute(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited));

            let startup = STARTUPINFOEXW {
                StartupInfo: STARTUPINFOW {
                    cb: size_of::<STARTUPINFOEXW>() as u32,
                    dwFlags: STARTF_USESTDHANDLES,
                    hStdOutput: inherited[0],
                    hStdError: inherited[0],
                    ..Default::default()
                },
                lpAttributeList: list,
            };
            let mut line = command_line(exe, args);
            let env = environment(std::env::vars_os());
            let mut info = PROCESS_INFORMATION::default();
            let made = ready.and_then(|()| {
                CreateProcessW(
                    &HSTRING::from(exe),
                    Some(PWSTR(line.as_mut_ptr())),
                    None,
                    None,
                    true,
                    CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                    Some(env.as_ptr().cast()),
                    &HSTRING::from(cwd),
                    &startup.StartupInfo,
                    &mut info,
                )
            });
            DeleteProcThreadAttributeList(list);
            made?;
            let _ = CloseHandle(info.hThread);
            let _ = CloseHandle(info.hProcess);
            Ok(Self { job, port })
        }
    }

    pub fn next(&self, timeout: Duration) -> Change {
        let (mut message, mut key, mut subject) = (0u32, 0usize, ptr::null_mut());
        loop {
            let got = unsafe {
                GetQueuedCompletionStatus(
                    raw(&self.port),
                    &mut message,
                    &mut key,
                    &mut subject,
                    timeout.as_millis() as u32,
                )
            };
            if got.is_err() {
                return Change::Quiet;
            }
            // For job messages the "overlapped" pointer carries the process id.
            let pid = subject as usize as u32;
            match message {
                JOB_OBJECT_MSG_NEW_PROCESS => return Change::Born(pid),
                JOB_OBJECT_MSG_EXIT_PROCESS | JOB_OBJECT_MSG_ABNORMAL_EXIT_PROCESS => {
                    return Change::Died(pid);
                }
                JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO => return Change::Empty,
                _ => {}
            }
        }
    }

    /// Ends every process of the tree.
    pub fn kill(&self) {
        let _ = unsafe { TerminateJobObject(raw(&self.job), 1) };
    }
}

fn command_line(exe: &Path, args: &[&OsStr]) -> Vec<u16> {
    let mut line = Vec::new();
    quote(exe.as_os_str(), &mut line);
    for arg in args {
        line.push(b' ' as u16);
        quote(arg, &mut line);
    }
    line.push(0);
    line
}

/// Quotes one argument the way `CommandLineToArgvW` undoes it.
fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    line.push(QUOTE);
    let mut slashes = 0;
    for unit in arg.encode_wide() {
        if unit == SLASH {
            slashes += 1;
        } else {
            if unit == QUOTE {
                // Double the backslashes that precede a quote, then escape it.
                line.extend(std::iter::repeat_n(SLASH, slashes + 1));
            }
            slashes = 0;
        }
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(SLASH, slashes));
    line.push(QUOTE);
}

/// This process's environment minus anything that could steer me3 or Steam.
fn environment(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<u16> {
    let mut block = Vec::new();
    for (name, value) in vars {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if ["ME3_", "STEAM", "RUST_"].iter().any(|p| upper.starts_with(p)) {
            continue;
        }
        block.extend(name.encode_wide().chain([b'=' as u16]));
        block.extend(value.encode_wide().chain([0]));
    }
    block.extend(OsStr::new("ME3_CONSOLE_LOG_LEVEL=warn").encode_wide().chain([0, 0]));
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::c_void, os::windows::ffi::OsStringExt};
    use windows::Win32::{Foundation::HLOCAL, UI::Shell::CommandLineToArgvW};

    fn round_trip(args: &[&str]) -> Vec<String> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let line = command_line(Path::new(r"D:\a b\me3.exe"), &args);
        unsafe {
            let mut count = 0;
            let argv = CommandLineToArgvW(PCWSTR(line.as_ptr()), &mut count);
            let parsed = (0..count as usize).map(|i| (*argv.add(i)).to_string().unwrap()).collect();
            windows::Win32::Foundation::LocalFree(Some(HLOCAL(argv as *mut c_void)));
            parsed
        }
    }

    #[test]
    fn arguments_survive_the_command_line() {
        let args = [r"D:\法魂\convergence - seamless.me3", r"C:\trailing\", r#"a"b\"c"#, "", "x"];
        let parsed = round_trip(&args);
        assert_eq!(parsed[0], r"D:\a b\me3.exe");
        assert_eq!(&parsed[1..], &args);
    }

    #[test]
    fn child_environment_drops_loader_overrides() {
        let vars = [("Path", "C:\\x"), ("ME3_FILE_LOG_LEVEL", "off"), ("SteamAppId", "1")]
            .map(|(k, v)| (k.into(), v.into()));
        let block = OsString::from_wide(&environment(vars.into_iter()));
        assert_eq!(block.to_str().unwrap(), "Path=C:\\x\0ME3_CONSOLE_LOG_LEVEL=warn\0\0");
    }
}
