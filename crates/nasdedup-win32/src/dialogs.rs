//! The system's own dialogs: the folder picker and task dialogs.

use std::path::PathBuf;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::{
    TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON, TDCBF_OK_BUTTON,
    TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TD_ERROR_ICON,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, ShellExecuteW, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DialogBoxIndirectParamW, EndDialog, GetDlgItemTextW, GetWindowLongPtrW, MessageBoxW,
    SetDlgItemTextW, SetWindowLongPtrW, BS_DEFPUSHBUTTON, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME,
    DS_SETFONT, ES_AUTOHSCROLL, GWLP_USERDATA, IDCANCEL, IDOK, MB_ICONERROR, SW_SHOWNORMAL,
    WM_COMMAND, WM_INITDIALOG, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_TABSTOP,
    WS_VISIBLE,
};

use crate::text::from_wide;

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

/// The field of [`ask_text`].
const FIELD: i32 = 200;

/// What goes in and out of the dialog.
struct Line {
    given: HSTRING,
    taken: Option<String>,
}

/// Builds a dialog in memory, as the system wants it: 16-bit units, each control on an even 32.
struct Template(Vec<u16>);

impl Template {
    fn long(&mut self, n: u32) {
        self.0.extend([n as u16, (n >> 16) as u16]);
    }

    fn text(&mut self, text: &str) {
        self.0.extend(text.encode_utf16().chain([0]));
    }

    /// `class` is the number the system has for it.
    fn control(&mut self, class: u16, style: u32, place: [u16; 4], id: i32, text: &str) {
        if self.0.len() % 2 == 1 {
            self.0.push(0);
        }
        self.long(style | WS_CHILD.0 | WS_VISIBLE.0);
        self.long(0);
        self.0.extend(place);
        self.0.push(id as u16);
        self.0.extend([0xFFFF, class]);
        self.text(text);
        self.0.push(0);
    }
}

/// Ask for a line of text; `None` when the user cancelled.
pub fn ask_text(owner: HWND, title: &str, text: &str, given: &str, ok: &str) -> Option<String> {
    const BUTTON: u16 = 0x80;
    const EDIT: u16 = 0x81;
    const STATIC: u16 = 0x82;
    let mut t = Template(Vec::new());
    let frame = WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0;
    t.long(frame | (DS_MODALFRAME | DS_SETFONT | DS_CENTER) as u32);
    t.long(0);
    // Four controls, then place and size in the units of the font.
    t.0.extend([4, 0, 0, 240, 82, 0, 0]);
    t.text(title);
    t.0.push(9);
    t.text("Segoe UI");
    t.control(STATIC, 0, [8, 8, 224, 24], -1, text);
    let field = WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    t.control(EDIT, field, [8, 36, 224, 14], FIELD, "");
    let button = WS_TABSTOP.0;
    let first = button | BS_DEFPUSHBUTTON as u32;
    t.control(BUTTON, first, [126, 60, 50, 14], IDOK.0, ok);
    t.control(BUTTON, button, [182, 60, 50, 14], IDCANCEL.0, "Cancel");
    // The template has to begin on an even 32 bits, which a Vec<u16> does not promise.
    let words: Vec<u32> =
        t.0.chunks(2)
            .map(|c| c[0] as u32 | (c.get(1).copied().unwrap_or(0) as u32) << 16)
            .collect();
    let mut line = Line {
        given: HSTRING::from(given),
        taken: None,
    };
    // SAFETY: the template and `line` outlive the call, which returns when the dialog is closed;
    // only `text_dialog` uses the pointer, on this thread.
    unsafe {
        DialogBoxIndirectParamW(
            None,
            words.as_ptr().cast::<DLGTEMPLATE>(),
            Some(owner),
            Some(text_dialog),
            LPARAM(&raw mut line as isize),
        )
    };
    line.taken
}

unsafe extern "system" fn text_dialog(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    // SAFETY: the window is the live dialog; its user data is the `Line` that `ask_text` holds
    // until the dialog is closed, or 0 before the first message.
    unsafe {
        match msg {
            WM_INITDIALOG => {
                SetWindowLongPtrW(window, GWLP_USERDATA, lp.0 as _);
                let line = &*(lp.0 as *const Line);
                let _ = SetDlgItemTextW(window, FIELD, &line.given);
                // The system puts the cursor into the field, the first that can have it.
                1
            }
            WM_COMMAND => {
                let line = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut Line;
                let id = (wp.0 & 0xFFFF) as i32;
                if id == IDOK.0 && !line.is_null() {
                    let mut buf = [0; 512];
                    GetDlgItemTextW(window, FIELD, &mut buf);
                    (*line).taken = Some(from_wide(&buf));
                }
                if id == IDOK.0 || id == IDCANCEL.0 {
                    let _ = EndDialog(window, 0);
                    return 1;
                }
                0
            }
            _ => 0,
        }
    }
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
