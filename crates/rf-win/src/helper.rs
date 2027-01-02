//! A private helper (rclone) must not keep listening after the file manager exits.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;
use std::sync::OnceLock;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
use windows::Win32::System::JobObjects::*;

/// Draw the username and password separately. Never fall back to a predictable value.
pub fn secret() -> Option<[u8; 24]> {
    let mut bytes = [0; 24];
    // SAFETY: the system provider writes only the supplied slice.
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok().then_some(bytes)
}

/// Keep the returned handle for the child's lifetime. Windows closes it even on a crash.
pub fn private_job(child: &Child) -> windows::core::Result<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // A browser opened for sign-in must be free to outlive the helper.
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    job_with(child, &limits)
}

/// Like [`private_job`], but for the child and every process it starts: all of them end when the handle is closed, and together they
/// get at most half of the PC's memory.
///
/// WHY (issue 8072): a thumbnail provider can start a program of its own. F3D's does, and gives it 8 seconds; the thumbnail helper that
/// holds the provider is ended after 5. The program went on with nobody left to end it, and a 3D model took all the memory.
pub fn family_job(child: &Child) -> windows::core::Result<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if let Some(bytes) = half_of_memory() {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
        limits.JobMemoryLimit = bytes;
    }
    job_with(child, &limits)
}

fn half_of_memory() -> Option<usize> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the structure is ours and carries its own size.
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    usize::try_from(m.ullTotalPhys / 2).ok().filter(|b| *b > 0)
}

fn job_with(child: &Child, limits: &JOBOBJECT_EXTENDED_LIMIT_INFORMATION) -> windows::core::Result<OwnedHandle> {
    // SAFETY: the new handle has one owner, the process handle is borrowed, and the
    // information class and byte count describe the live structure passed here.
    unsafe {
        let job = CreateJobObjectW(None, None)?;
        let owner = OwnedHandle::from_raw_handle(job.0);
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, std::ptr::from_ref(limits).cast(), std::mem::size_of_val(limits) as u32)?;
        AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))?;
        Ok(owner)
    }
}

// Windows needs a synchronous answer on the thread owning the window.
// A hidden top-level window on its own worker keeps that wait out of both
// the file manager and the tray, including after the last tab closes.
type SessionCheck = Box<dyn Fn(bool) -> Option<String> + Send + Sync>;
static CHECK: OnceLock<SessionCheck> = OnceLock::new();
static WINDOW: OnceLock<isize> = OnceLock::new();

pub fn set_session_check(check: impl Fn(bool) -> Option<String> + Send + Sync + 'static) {
    let _ = CHECK.set(Box::new(check));
}

/// Called on the mount worker before the first drive can accept writes.
pub fn watch_session() -> bool {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;
    if CHECK.get().is_none() { return false; }
    *WINDOW.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new().name("rf-drive-session".into()).spawn(move || unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let class = w!("rustyfiles.DriveSession");
            let wc = WNDCLASSW { lpfnWndProc: Some(session_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let Ok(hwnd) = CreateWindowExW(WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance.into()), None) else { return };
            if tx.send(hwnd.0 as isize).is_err() { return; }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        });
        if worker.is_err() { return 0; }
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(0)
    }) != 0
}

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub fn clear_session_reason() {
    if let Some(&raw) = WINDOW.get().filter(|&&h| h != 0) {
        unsafe { let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_APP, WPARAM(0), LPARAM(0)); }
    }
}

unsafe extern "system" fn session_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
    use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_ENDSESSION, WM_QUERYENDSESSION};
    unsafe {
        match msg {
            WM_QUERYENDSESSION => {
                let _ = ShutdownBlockReasonDestroy(hwnd);
                if let Some(reason) = CHECK.get().and_then(|check| check(false)) {
                    let reason = crate::wide::wide(reason);
                    let _ = ShutdownBlockReasonCreate(hwnd, windows::core::PCWSTR(reason.as_ptr()));
                    return LRESULT(0);
                }
                LRESULT(1)
            }
            WM_ENDSESSION if wp.0 != 0 => {
                if let Some(check) = CHECK.get() { let _ = check(true); }
                LRESULT(0)
            }
            WM_APP => {
                let _ = ShutdownBlockReasonDestroy(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    /// The program a child starts ends with the job too (issue 8072). It holds the pipe open, so the pipe's end shows that it is gone.
    #[test]
    fn a_program_started_by_the_child_ends_with_the_job() {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        let mut child = Command::new("cmd")
            .args(["/d", "/c", "set /p x= & ping -n 30 127.0.0.1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let job = super::family_job(&child).unwrap();
        // (it starts its program only now, when it is in the job)
        child.stdin.take().unwrap().write_all(b"\r\n").unwrap();
        let mut out = child.stdout.take().unwrap();
        out.read_exact(&mut [0; 8]).unwrap();
        let closed = std::time::Instant::now();
        drop(job);
        out.read_to_end(&mut Vec::new()).unwrap();
        let _ = child.wait();
        assert!(closed.elapsed() < std::time::Duration::from_secs(10), "the program went on without its parent");
    }
}
