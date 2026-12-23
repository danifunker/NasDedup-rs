//! The system's own dialogs: the folder picker and task dialogs.

use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, POINT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Controls::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON, TDCBF_OK_BUTTON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TD_ERROR_ICON,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, ShellExecuteExW, ShellExecuteW, FOS_FORCEFILESYSTEM,
    FOS_PICKFOLDERS, SEE_MASK_ASYNCOK, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, MessageBoxW, TrackPopupMenu,
    MB_ICONERROR, MF_STRING, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};

/// The buttons of a question are numbered from here, clear of the system's own.
const FIRST_CHOICE: i32 = 100;

/// Before there is a window, or when there cannot be one.
pub fn fatal(text: &str) {
    // SAFETY: a plain message box over live strings.
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("NasDedup"), MB_ICONERROR) };
}

/// The folder the user picked, or `None` when they cancelled.
pub fn pick_folder(owner: HWND, title: &str) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: COM is initialised on this thread; the returned path is freed once copied.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        dialog.SetOkButtonLabel(w!("Scan this folder"))?;
        // Cancelling is reported as an error and is not one.
        if dialog.Show(Some(owner)).is_err() {
            return Ok(None);
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(name.to_hstring().to_os_string());
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(Some(path))
    }
}

pub fn alert(owner: HWND, title: &str, text: &str) {
    let (title, text) = (HSTRING::from(title), HSTRING::from(text));
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        dwCommonButtons: TDCBF_OK_BUTTON,
        pszWindowTitle: w!("NasDedup"),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_ERROR_ICON,
        },
        ..Default::default()
    };
    // SAFETY: every string outlives the call.
    let _ = unsafe { TaskDialogIndirect(&config, None, None, None) };
}

/// Ask a question with a button for each choice. The place of the one pressed, or `None` when
/// the dialog was dismissed.
pub fn ask(
    owner: HWND,
    title: &str,
    text: &str,
    choices: &[&str],
    default: usize,
) -> Option<usize> {
    let (title, text) = (HSTRING::from(title), HSTRING::from(text));
    let labels: Vec<HSTRING> = choices.iter().map(|c| HSTRING::from(*c)).collect();
    let button = |(i, label): (usize, &HSTRING)| TASKDIALOG_BUTTON {
        nButtonID: FIRST_CHOICE + i as i32,
        pszButtonText: PCWSTR(label.as_ptr()),
    };
    let buttons: Vec<TASKDIALOG_BUTTON> = labels.iter().enumerate().map(button).collect();
    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
        pszWindowTitle: w!("NasDedup"),
        pszMainInstruction: PCWSTR(title.as_ptr()),
        pszContent: PCWSTR(text.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: FIRST_CHOICE + default as i32,
        ..Default::default()
    };
    let mut pressed = 0;
    // SAFETY: every string and the button array outlive the call.
    let shown = unsafe { TaskDialogIndirect(&config, Some(&mut pressed), None, None) };
    let place = usize::try_from(pressed - FIRST_CHOICE).ok()?;
    (shown.is_ok() && place < choices.len()).then_some(place)
}

/// Open a web page in the user's browser. Nothing but a web address is opened.
pub fn open_page(owner: HWND, address: &str) -> bool {
    if !(address.starts_with("http://") || address.starts_with("https://")) {
        return false;
    }
    let address = HSTRING::from(address);
    // SAFETY: every string outlives the call.
    let done =
        unsafe { ShellExecuteW(Some(owner), w!("open"), &address, None, None, SW_SHOWNORMAL) };
    // More than 32 is success, whatever else it says.
    done.0 as usize > 32
}

/// Show a file in its folder. The Explorer does it by itself, so that a network drive that does not
/// answer keeps nobody waiting here.
pub fn reveal(path: &Path) {
    use std::os::windows::process::CommandExt;
    let path = path.display().to_string();
    // No name on Windows has one, and it would end the argument.
    if path.contains('"') {
        return;
    }
    let mut explorer = std::process::Command::new("explorer.exe");
    let _ = explorer.raw_arg(format!("/select,\"{path}\"")).spawn();
}

/// Open a file with the program the user has for it.
pub fn open_file(path: &Path) {
    let path = HSTRING::from(path);
    let mut what = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_ASYNCOK,
        lpVerb: w!("open"),
        lpFile: PCWSTR(path.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the struct and the string outlive the call. Windows itself says what went wrong.
    let _ = unsafe { ShellExecuteExW(&mut what) };
}

/// Put a text on the clipboard.
pub fn copy_text(owner: HWND, text: &str) {
    let text = crate::text::wide(text);
    // SAFETY: the clipboard owns the memory once it took it; until then it is ours and as large
    // as what is written.
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2) {
            let to = GlobalLock(memory) as *mut u16;
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(text.as_ptr(), to, text.len());
                let _ = GlobalUnlock(memory);
                let _ = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0)));
            }
        }
        let _ = CloseClipboard();
    }
}

/// A menu at the mouse; which line was chosen.
pub fn menu(owner: HWND, labels: &[String]) -> Option<usize> {
    // SAFETY: the menu is made, shown and destroyed here.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, label) in labels.iter().enumerate() {
            // An "&" would underline the next letter.
            let label = HSTRING::from(label.replace('&', "&&"));
            let _ = AppendMenuW(menu, MF_STRING, i + 1, &label);
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON;
        let chosen = TrackPopupMenu(menu, flags, at.x, at.y, None, owner, None);
        let _ = DestroyMenu(menu);
        usize::try_from(chosen.0).ok()?.checked_sub(1)
    }
}
