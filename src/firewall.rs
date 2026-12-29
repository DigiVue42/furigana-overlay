//! Windows only: lets phones on the same network through Windows Firewall.
//! Windows asks about a new program only once, and what it then allows doesn't
//! cover networks it calls "public", which is how it sets up most Wi-Fi.

use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// Starts this program only to change the firewall.
pub const ARGUMENT: &str = "--allow-phones";
const NO_WINDOW: u32 = 0x0800_0000;

/// Asks Windows for permission, and waits until the firewall is changed.
pub fn allow() -> io::Result<()> {
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        text.encode_wide().chain([0]).collect()
    };
    let program = wide(std::env::current_exe()?.as_os_str());
    let (verb, argument) = (wide("runas".as_ref()), wide(ARGUMENT.as_ref()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: program.as_ptr(),
        lpParameters: argument.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    let mut code = 1;
    // SAFETY: the texts end in a zero and outlive the call, and the process
    // handle is closed once, after its last use.
    unsafe {
        if ShellExecuteExW(&mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        if !info.hProcess.is_null() {
            WaitForSingleObject(info.hProcess, INFINITE);
            GetExitCodeProcess(info.hProcess, &mut code);
            CloseHandle(info.hProcess);
        }
    }
    if code == 0 { Ok(()) } else { Err(io::Error::other("Windows Firewall refused the change")) }
}

/// Does the change; needs administrator rights.
pub fn change(ports: std::ops::Range<u16>) -> bool {
    let Ok(program) = std::env::current_exe() else { return false };
    // An earlier "no" to the question of Windows would win over a new rule.
    netsh("delete rule name=all dir=in", &program, "");
    netsh(
        "add rule name=\"Furigana Overlay (phones on this network)\" dir=in action=allow",
        &program,
        &format!("protocol=TCP localport={}-{} profile=any remoteip=localsubnet", ports.start, ports.end - 1),
    )
}

fn netsh(rule: &str, program: &Path, rest: &str) -> bool {
    let folder = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    Command::new(Path::new(&folder).join(r"System32\netsh.exe"))
        // A path can't contain quotation marks.
        .raw_arg(format!("advfirewall firewall {rule} program=\"{}\" {rest}", program.display()))
        .creation_flags(NO_WINDOW)
        .status()
        .is_ok_and(|status| status.success())
}
