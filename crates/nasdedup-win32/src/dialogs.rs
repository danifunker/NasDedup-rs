//! The system's own dialogs: the folder picker and task dialogs.

use std::path::PathBuf;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON, TDCBF_OK_BUTTON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TD_ERROR_ICON,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, ShellExecuteW, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, SW_SHOWNORMAL};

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
