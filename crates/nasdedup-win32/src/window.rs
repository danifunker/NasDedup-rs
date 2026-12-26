//! The main window: the pages on the left, the open page on the right (its
//! title, commands and table) and a status line below.
//!
//! Or, first of all, one of the simple screens (`draw_screen`): a list of lines, each with at most
//! one control, and buttons below. Every kind of control is made for each line, and shown as needed.
//! The lines are in a window that scrolls (`scroll.rs`); a table and the pages scroll by themselves.
//!
//! No borrow of the controller or the view is held across a call into Windows:
//! those calls can send messages straight back to [`window_proc`]. While
//! [`State::draw`] changes controls, `drawing` is set and their notifications
//! are ignored, since they report our own changes.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;

use nasdedup_controller::app::{
    AppAction, AppController, AppEffect, Command, Control, FileKind, FilesView, Key, Line, Listing,
    Page, Screen, View, KEYS, SIZES,
};
use nasdedup_controller::table::{Locale, Table};
use nasdedup_controller::{default_db_path, Controller, Notify};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreateFontIndirectW, CreateFontW,
    CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, GetDC,
    GetTextExtentPoint32W, InvalidateRect, RedrawWindow, ReleaseDC, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, SetWindowRgn, TextOutW, UpdateWindow, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE,
    TRANSPARENT,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::{
    SS_CENTER, SS_ENDELLIPSIS, SS_LEFT, SS_NOPREFIX, SS_PATHELLIPSIS, SS_RIGHT,
};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, GetSystemMetricsForDpi, SystemParametersInfoForDpi,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_CONTROL, VK_END, VK_ESCAPE,
    VK_F5, VK_HOME, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::scroll::{self, Scroll};
use crate::text::{from_wide, wide, UserLocale};
use crate::{dialogs, theme};

const WM_APP_WAKE: u32 = WM_APP + 1;
const ID_NAV: i32 = 100;
const ID_LIST: i32 = 101;
/// Command buttons are numbered from here, in the order of [`COMMANDS`].
const ID_COMMANDS: i32 = 200;

/// The field of a screen, and the buttons below.
const ID_FIELD: i32 = 400;
const ID_FOOT: i32 = 410;
/// Whatever is pressed on a line of a screen. Lines are made as they are needed, but Windows gives a
/// program only so many windows, and an ID has 16 bits.
const ID_LINES: i32 = 1000;
const LINES: usize = 1000;
const FOOT: usize = 8;
/// Around the list of files: a tick box for each type, the filters, and the copies of one file.
const ID_KINDS: i32 = 420;
const KINDS: usize = FileKind::ALL.len();
const ID_FILTER: i32 = 440;
const ID_SIZES: i32 = 441;
const ID_FULL: i32 = 442;
const ID_COPIES: i32 = 443;

/// Every command, in tab order.
const COMMANDS: [Command; 23] = [
    Command::Home,
    Command::ScanFolder,
    Command::Stop,
    Command::ScanVolume,
    Command::ToggleMark,
    Command::ToggleReference,
    Command::ScanAgain,
    Command::ShowProblems,
    Command::FindCopies,
    Command::ConfirmCopies,
    Command::SyncHub,
    Command::SortOut,
    Command::CompareWith,
    Command::SameSong,
    Command::OtherSong,
    Command::Look,
    Command::PutOnList,
    Command::PutAllOnList,
    Command::OpenList,
    Command::Refresh,
    Command::Everywhere,
    Command::Quick,
    Command::FullSpeed,
];

/// Each page's picture in Segoe Fluent Icons, which Segoe MDL2 Assets shares.
fn glyph(page: Page) -> char {
    match page {
        Page::Volumes => '\u{EDA2}',
        Page::Space => '\u{EB05}',
        Page::Usage => '\u{E716}',
        Page::Folders => '\u{E8B7}',
        Page::Duplicates => '\u{E8C8}',
        Page::Reference => '\u{E73E}',
        Page::Extracted => '\u{E7B8}',
        Page::Siblings => '\u{E9D5}',
        Page::Songs => '\u{E8D6}',
        Page::MediaFolders => '\u{E93C}',
        Page::SongVersions => '\u{E8CB}',
        Page::Videos => '\u{E714}',
        Page::VideoVersions => '\u{E8B2}',
        Page::Photos => '\u{E91B}',
        Page::PhotoVersions => '\u{E8B9}',
        Page::SortOut => '\u{E9D9}',
        Page::Documents => '\u{E8A5}',
        Page::Junk => '\u{E74D}',
        Page::Only => '\u{E72E}',
        Page::Damaged => '\u{EA39}',
        Page::Scans => '\u{E81C}',
        Page::Problems => '\u{E7BA}',
    }
}

/// The same for a type of file.
fn kind_glyph(kind: FileKind) -> char {
    match kind {
        FileKind::Photos => '\u{E91B}',
        FileKind::Videos => '\u{E714}',
        FileKind::Music => '\u{E8D6}',
        FileKind::Documents => '\u{E8A5}',
        FileKind::Archives => '\u{E7B8}',
        FileKind::Images => '\u{E958}',
        FileKind::Programs => '\u{E756}',
        FileKind::Other => '\u{E7C3}',
    }
}

/// Posts one tick to the window however many wakes come before it runs.
#[derive(Default)]
struct Wake {
    /// The window as an integer, since an `HWND` may not cross threads.
    window: AtomicIsize,
    pending: AtomicBool,
}

impl Notify for Wake {
    fn wake(&self) {
        let hwnd = self.window.load(Ordering::Acquire);
        if hwnd == 0 || self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let hwnd = Some(HWND(hwnd as _));
        // SAFETY: posting is allowed from any thread, and to a window that is gone.
        if unsafe { PostMessageW(hwnd, WM_APP_WAKE, WPARAM(0), LPARAM(0)) }.is_err() {
            self.pending.store(false, Ordering::Release);
        }
    }
}

struct Fonts {
    body: HFONT,
    title: HFONT,
}

/// The controls of one line of a screen.
#[derive(Clone, Copy, Default)]
struct LineControls {
    title: HWND,
    detail: HWND,
    amount: HWND,
    push: HWND,
    tick: HWND,
    radio: HWND,
}

impl LineControls {
    fn all(&self) -> [HWND; 6] {
        [
            self.title,
            self.detail,
            self.amount,
            self.push,
            self.tick,
            self.radio,
        ]
    }
}

struct State {
    window: HWND,
    instance: HINSTANCE,
    nav: HWND,
    title: HWND,
    about: HWND,
    buttons: [HWND; COMMANDS.len()],
    list: HWND,
    empty: HWND,
    status: HWND,
    progress: HWND,
    app: RefCell<AppController>,
    view: RefCell<Rc<View>>,
    /// The page whose columns the table has now.
    columns_of: Cell<Option<Listing>>,
    /// The controls of the simple screens.
    big: HWND,
    scroll: Scroll,
    lines: RefCell<Vec<LineControls>>,
    field: HWND,
    foot: [HWND; FOOT],
    kinds: [HWND; KINDS],
    filter: HWND,
    sizes: HWND,
    full: HWND,
    copies: HWND,
    /// The bar of types, and the squares that say which colour is which.
    colors: RefCell<Vec<(RECT, u32)>>,
    kind_icons: Cell<HIMAGELIST>,
    /// Where the lines of the screen begin when it is not scrolled, for what is drawn between them.
    between: RefCell<Vec<RECT>>,
    drawing: Cell<bool>,
    fonts: Cell<Option<(HFONT, HFONT)>>,
    icons: Cell<HIMAGELIST>,
    dpi: Cell<i32>,
    locale: UserLocale,
    wake: Arc<Wake>,
}

pub const VERSION: &str = env!("APP_VERSION");

pub fn database() -> PathBuf {
    std::env::var_os("NASDEDUP_DB").map_or_else(default_db_path, PathBuf::from)
}

pub fn run() -> windows::core::Result<()> {
    // SAFETY: start-up calls on the program's only UI thread.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let classes = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES | ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
        };
        let _ = InitCommonControlsEx(&classes);
        theme::adopt();

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            // Resource 1 is the program's icon (app.rc).
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("NasDedupMain"),
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class.lpszClassName,
            w!("NasDedup"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance),
            None,
        )?;
        let state = State::new(window, instance)?;
        // The window owns the state from here; WM_NCDESTROY frees it.
        let state = Box::into_raw(Box::new(state));
        SetWindowLongPtrW(window, GWLP_USERDATA, state as _);
        let state = &*state;
        state
            .wake
            .window
            .store(window.0 as isize, Ordering::Release);

        let dpi = state.dpi.get();
        let (width, height) = (1120 * dpi / 96, (700 * dpi / 96).min(tallest()));
        let resize = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
        SetWindowPos(window, None, 0, 0, width, height, resize)?;
        state.restyle();
        state.draw();
        let _ = ShowWindow(window, SW_SHOWDEFAULT);
        let _ = UpdateWindow(window);
        let _ = SetFocus(Some(match state.view().screen {
            Some(_) => state.foot[0],
            None => state.nav,
        }));
        // No focus boxes until the keyboard is used, as in any window.
        let hide = (UISF_HIDEFOCUS << 16 | UIS_SET) as usize;
        send(window, WM_CHANGEUISTATE, hide, 0);
        // Wakes from the first load may have come before there was a window to post to.
        state.wake.wake();

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if shortcut(&msg) {
                continue;
            }
            if IsDialogMessageW(window, &msg).as_bool() {
                // Not after a click, or the button would move away under the mouse.
                if let (WM_KEYDOWN, Some(state)) = (msg.message, state_of(window)) {
                    state.scroll.show(GetFocus(), state.px(18));
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

/// How high a window can be on this screen.
fn tallest() -> i32 {
    // SAFETY: a plain query.
    unsafe { GetSystemMetrics(SM_CYFULLSCREEN) }
}

/// Offer a key press to the controller's key table. True when it was one of its keys.
fn shortcut(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    // SAFETY: plain keyboard queries.
    let (ctrl, alt, focus) = unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0,
            GetFocus(),
        )
    };
    let Some(state) = state_of(root_of(msg.hwnd)) else {
        return false;
    };
    let code = msg.wParam.0 as u16;
    if code == VK_RETURN.0 && focus == state.list {
        state.act(AppAction::Activate);
        return true;
    }
    if code == VK_RETURN.0 && focus == state.field {
        let view = state.view();
        let buttons = view.screen.iter().flat_map(|s| &s.buttons);
        if let Some(at) = buttons.into_iter().position(|b| b.primary) {
            state.act(AppAction::Press(at));
        }
        return true;
    }
    if state.scrolls_with(focus, code) && state.scroll.key(code, state.px(20)) {
        return true;
    }
    let key = match code {
        c if c == VK_F5.0 => Key::F5,
        c if c == VK_ESCAPE.0 => Key::Escape,
        c @ 0x41..=0x5A if ctrl && !alt => Key::Primary(c as u8 as char),
        _ => return false,
    };
    if !KEYS.iter().any(|(k, _)| *k == key) {
        return false;
    }
    state.act(AppAction::Key(key));
    true
}

fn root_of(hwnd: HWND) -> HWND {
    // SAFETY: a plain query.
    unsafe { GetAncestor(hwnd, GA_ROOT) }
}

fn state_of(window: HWND) -> Option<&'static State> {
    let mut class = [0u16; 32];
    // SAFETY: the pointer is only read from our own window class, and is set by `run` and
    // cleared by WM_NCDESTROY; everything runs on the one thread that owns it.
    unsafe {
        GetClassNameW(window, &mut class);
        if from_wide(&class) != "NasDedupMain" {
            return None;
        }
        (GetWindowLongPtrW(window, GWLP_USERDATA) as *const State).as_ref()
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: forwarding to the default procedure, and freeing the state exactly once.
    unsafe {
        let Some(state) = state_of(hwnd) else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        if msg == WM_NCDESTROY {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            state.free_drawing();
            drop(Box::from_raw(state as *const State as *mut State));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        state
            .message(msg, wp, lp)
            .unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
    }
}

/// The window the lines are in.
unsafe extern "system" fn lines_proc(pane: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(state) = state_of(root_of(pane)) else {
        return scroll::forward(pane, msg, wp, lp);
    };
    match msg {
        WM_PAINT => state.paint_lines(),
        WM_VSCROLL => state.scroll.bar(wp, state.px(20)),
        WM_MOUSEWHEEL => state.scroll.wheel(wp, state.px(20)),
        _ => return scroll::forward(pane, msg, wp, lp),
    }
    LRESULT(0)
}

/// Every kind of control for a line.
fn make_line(pane: HWND, instance: HINSTANCE, at: usize) -> windows::core::Result<LineControls> {
    let make = |class, style, id| child(pane, instance, class, "", style, id);
    let (tab, id) = (WS_TABSTOP.0, ID_LINES + at as i32);
    let plain = SS_LEFT.0 | SS_NOPREFIX.0 | SS_ENDELLIPSIS.0;
    Ok(LineControls {
        title: make(w!("STATIC"), plain, 0)?,
        detail: make(w!("STATIC"), plain, 0)?,
        amount: make(w!("STATIC"), SS_RIGHT.0 | SS_NOPREFIX.0, 0)?,
        push: make(w!("BUTTON"), tab | BS_PUSHBUTTON as u32, id)?,
        tick: make(w!("BUTTON"), tab | BS_CHECKBOX as u32, id)?,
        radio: make(w!("BUTTON"), tab | BS_RADIOBUTTON as u32, id)?,
    })
}

fn child(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: u32,
    id: i32,
) -> windows::core::Result<HWND> {
    let text = HSTRING::from(text);
    // SAFETY: creating a child of our own window; the id goes where a menu would.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            &text,
            WINDOW_STYLE(style) | WS_CHILD,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(id as isize as _)),
            Some(instance),
            None,
        )
    }
}

fn send(hwnd: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    // SAFETY: callers pass what the message documents; pointers are to live locals.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
}

fn text_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: reading into a live buffer.
    unsafe { GetWindowTextW(hwnd, &mut buf) };
    from_wide(&buf)
}

fn set_text(hwnd: HWND, text: &str) {
    let mut now = vec![0u16; text.len() + 2];
    // SAFETY: reading into and writing from live buffers. Unchanged text would only flicker.
    unsafe {
        GetWindowTextW(hwnd, &mut now);
        if from_wide(&now) != text {
            let _ = SetWindowTextW(hwnd, &HSTRING::from(text));
        }
    }
}

/// Another background for every other row.
fn stripe(draw: &mut NMLVCUSTOMDRAW) -> LRESULT {
    let answer = match draw.nmcd.dwDrawStage {
        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
        CDDS_ITEMPREPAINT => {
            let c = theme::colors();
            draw.clrTextBk = if draw.nmcd.dwItemSpec % 2 == 1 {
                c.stripe
            } else {
                c.page
            };
            CDRF_NEWFONT
        }
        _ => CDRF_DODEFAULT,
    };
    LRESULT(answer as isize)
}

impl State {
    fn new(window: HWND, instance: HINSTANCE) -> windows::core::Result<State> {
        let make = |class, text, style, id| child(window, instance, class, text, style, id);
        let (visible, tab) = (WS_VISIBLE.0, WS_TABSTOP.0);
        let label = visible | SS_LEFT.0 | SS_NOPREFIX.0;
        let rows = LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS;

        // A list's accessible name is the text just before it, so each has a label there.
        make(w!("STATIC"), "Pages", SS_LEFT.0, 0)?;
        let nav_style = visible | tab | rows | LVS_NOCOLUMNHEADER;
        let nav = make(w!("SysListView32"), "Pages", nav_style, ID_NAV)?;
        let title = make(w!("STATIC"), "", label, 0)?;
        let about = make(w!("STATIC"), "", label | SS_ENDELLIPSIS.0, 0)?;
        let mut buttons = [HWND::default(); COMMANDS.len()];
        for (i, command) in COMMANDS.iter().enumerate() {
            let kind = match command {
                Command::Everywhere | Command::Quick | Command::FullSpeed => BS_CHECKBOX,
                _ => BS_PUSHBUTTON,
            };
            buttons[i] = make(w!("BUTTON"), "", tab | kind as u32, ID_COMMANDS + i as i32)?;
        }
        make(w!("STATIC"), "Report", SS_LEFT.0, 0)?;
        let mut kinds = [HWND::default(); KINDS];
        for (i, kind) in kinds.iter_mut().enumerate() {
            let style = tab | BS_CHECKBOX as u32;
            *kind = make(w!("BUTTON"), "", style, ID_KINDS + i as i32)?;
        }
        make(w!("STATIC"), "Name or folder", SS_LEFT.0, 0)?;
        let edit = tab | WS_BORDER.0 | ES_AUTOHSCROLL as u32;
        let filter = make(w!("EDIT"), "", edit, ID_FILTER)?;
        let hint = wide("Filter by name or folder");
        send(filter, EM_SETCUEBANNER, 1, hint.as_ptr() as isize);
        make(w!("STATIC"), "Smallest size", SS_LEFT.0, 0)?;
        let style = tab | (CBS_DROPDOWNLIST | CBS_HASSTRINGS) as u32;
        let sizes = make(w!("COMBOBOX"), "", style, ID_SIZES)?;
        for (label, _) in SIZES {
            let label = wide(label);
            send(sizes, CB_ADDSTRING, 0, label.as_ptr() as isize);
        }
        let full = make(
            w!("BUTTON"),
            "Full paths",
            tab | BS_CHECKBOX as u32,
            ID_FULL,
        )?;
        make(w!("STATIC"), "Files", SS_LEFT.0, 0)?;
        let list_style = visible | tab | rows | LVS_OWNERDATA;
        let list = make(w!("SysListView32"), "Report", list_style, ID_LIST)?;
        make(w!("STATIC"), "Copies of the selected file", SS_LEFT.0, 0)?;
        let copies_style = tab | rows | LVS_OWNERDATA;
        let copies = make(w!("SysListView32"), "Copies", copies_style, ID_COPIES)?;
        send(list, LVM_SETCALLBACKMASK, LVIS_STATEIMAGEMASK.0 as usize, 0);
        let empty = make(w!("STATIC"), "", SS_CENTER.0 | SS_NOPREFIX.0, 0)?;
        let big = make(w!("STATIC"), "", SS_LEFT.0 | SS_NOPREFIX.0, 0)?;
        let scroll = Scroll::new(window, instance, Some(lines_proc))?;
        let edit = tab | WS_BORDER.0 | ES_AUTOHSCROLL as u32;
        let field = child(scroll.pane, instance, w!("EDIT"), "", edit, ID_FIELD)?;
        let mut foot = [HWND::default(); FOOT];
        for (i, button) in foot.iter_mut().enumerate() {
            let kind = tab | BS_PUSHBUTTON as u32;
            *button = make(w!("BUTTON"), "", kind, ID_FOOT + i as i32)?;
        }
        let status = make(w!("STATIC"), "", label | SS_PATHELLIPSIS.0, 0)?;
        let progress = make(w!("msctls_progress32"), "Scanning", PBS_MARQUEE, 0)?;

        let wide_rows = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        for (hwnd, extra) in [
            (nav, 0),
            (copies, LVS_EX_LABELTIP),
            (list, LVS_EX_HEADERDRAGDROP | LVS_EX_LABELTIP),
        ] {
            let style = (wide_rows | extra) as isize;
            send(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, style);
        }
        let column = LVCOLUMNW::default();
        send(nav, LVM_INSERTCOLUMNW, 0, &column as *const _ as isize);
        for (i, page) in Page::ALL.iter().enumerate() {
            let mut text = wide(page.title());
            let item = LVITEMW {
                mask: LVIF_TEXT | LVIF_IMAGE,
                iItem: i as i32,
                iImage: i as i32,
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            send(nav, LVM_INSERTITEMW, 0, &item as *const _ as isize);
        }

        let wake = Arc::new(Wake::default());
        let app = AppController::new(wake.clone(), database(), VERSION);
        let view = Rc::new(app.view());
        // SAFETY: a plain query.
        let dpi = unsafe { GetDpiForWindow(window) }.max(96) as i32;
        Ok(State {
            window,
            instance,
            nav,
            title,
            about,
            buttons,
            list,
            empty,
            status,
            progress,
            app: RefCell::new(app),
            view: RefCell::new(view),
            columns_of: Cell::new(None),
            big,
            scroll,
            lines: RefCell::default(),
            field,
            foot,
            kinds,
            filter,
            sizes,
            full,
            copies,
            colors: RefCell::default(),
            kind_icons: Cell::new(HIMAGELIST::default()),
            between: RefCell::default(),
            drawing: Cell::new(false),
            fonts: Cell::new(None),
            icons: Cell::new(HIMAGELIST::default()),
            dpi: Cell::new(dpi),
            locale: UserLocale::new(),
            wake,
        })
    }

    fn px(&self, at_96: i32) -> i32 {
        at_96 * self.dpi.get() / 96
    }

    fn view(&self) -> Rc<View> {
        Rc::clone(&self.view.borrow())
    }

    // --- doing ------------------------------------------------------------

    fn act(&self, action: AppAction) {
        let effects = self.app.borrow_mut().apply(action);
        self.carry_out(effects);
    }

    fn tick(&self) {
        self.wake.pending.store(false, Ordering::Release);
        let effects = self.app.borrow_mut().tick();
        self.carry_out(effects);
    }

    fn carry_out(&self, effects: Vec<AppEffect>) {
        // A dialog runs a message loop of its own, in which the window may be closed: then this
        // state is freed, and not even `self` may be touched.
        let window = self.window;
        let gone = || state_of(window).is_none();
        for effect in effects {
            if gone() {
                return;
            }
            match effect {
                AppEffect::Redraw => self.draw(),
                AppEffect::PickFolder { title } => match dialogs::pick_folder(window, title) {
                    Ok(_) if gone() => return,
                    Ok(folder) => {
                        let many = || self.view().screen.as_ref().map_or(0, |s| s.lines.len());
                        let before = many();
                        self.act(AppAction::FolderPicked(folder));
                        // It comes last, and is to be seen.
                        if !gone() && many() > before {
                            self.scroll.to_end();
                        }
                    }
                    Err(e) => dialogs::alert(
                        window,
                        "The folder picker could not be opened",
                        &e.message(),
                    ),
                },
                AppEffect::Alert { title, text } => dialogs::alert(window, &title, &text),
                AppEffect::Menu(labels) => {
                    let chosen = dialogs::menu(window, &labels);
                    if gone() {
                        return;
                    }
                    self.act(AppAction::Menu(chosen));
                }
                AppEffect::Look(what) => {
                    let fonts = self.fonts.get().unwrap_or_default();
                    let said = crate::look::show(window, &what, fonts);
                    if gone() {
                        return;
                    }
                    if let Some(said) = said {
                        self.act(AppAction::Looked(said));
                    }
                }
                AppEffect::OpenFile(path) => dialogs::open_file(&path),
                AppEffect::Reveal(path) => dialogs::reveal(&path),
                AppEffect::CopyText(text) => dialogs::copy_text(window, &text),
                AppEffect::OpenPage(address) => {
                    if !dialogs::open_page(window, &address) {
                        let text = format!("Open it in your browser: {address}");
                        dialogs::alert(window, "The page could not be opened", &text);
                    }
                }
                AppEffect::AllowAccess => {}
                AppEffect::Ask {
                    title,
                    text,
                    choices,
                    default,
                } => {
                    let answer = dialogs::ask(window, &title, &text, &choices, default);
                    if gone() {
                        return;
                    }
                    self.act(AppAction::Answer(answer));
                }
                AppEffect::Quit => {
                    // SAFETY: our own window. It frees this state, so nothing may follow.
                    let _ = unsafe { DestroyWindow(window) };
                    return;
                }
            }
        }
    }

    fn message(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        const DONE: LRESULT = LRESULT(0);
        match msg {
            WM_APP_WAKE => self.tick(),
            WM_SIZE => self.lay_out(),
            WM_MOUSEWHEEL => self.scroll.wheel(wp, self.px(20)),
            WM_CLOSE => self.act(AppAction::Close),
            WM_DESTROY => {
                self.wake.window.store(0, Ordering::Release);
                // SAFETY: ends the message loop.
                unsafe { PostQuitMessage(0) };
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(),
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as i32;
                let clicked = wp.0 >> 16 == BN_CLICKED as usize;
                if id == ID_FIELD && wp.0 >> 16 == EN_CHANGE as usize && !self.drawing.get() {
                    self.act(AppAction::Typed(text_of(self.field)));
                }
                if id == ID_FILTER && wp.0 >> 16 == EN_CHANGE as usize && !self.drawing.get() {
                    self.act(AppAction::Filter(text_of(self.filter)));
                }
                if id == ID_SIZES && wp.0 >> 16 == CBN_SELCHANGE as usize {
                    let which = send(self.sizes, CB_GETCURSEL, 0, 0);
                    self.act(AppAction::LeastSize(which.max(0) as usize));
                }
                if !clicked {
                    return Some(DONE);
                }
                if id == ID_FULL {
                    self.act(AppAction::FullPaths);
                }
                let of = |first: i32, many: usize| {
                    let at = usize::try_from(id - first).ok();
                    at.filter(|at| *at < many)
                };
                if let Some(at) = of(ID_COMMANDS, COMMANDS.len()) {
                    self.act(AppAction::Command(COMMANDS[at]));
                } else if let Some(at) = of(ID_LINES, LINES) {
                    self.act(AppAction::Line(at));
                } else if let Some(at) = of(ID_KINDS, KINDS) {
                    self.act(AppAction::Kind(at));
                } else if let Some(at) = of(ID_FOOT, FOOT) {
                    self.act(AppAction::Press(at));
                }
            }
            WM_NOTIFY => return self.notify(lp),
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                return Some(self.control_color(wp, lp))
            }
            WM_GETMINMAXINFO => {
                // SAFETY: the message carries a MINMAXINFO to fill in.
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                info.ptMinTrackSize = POINT {
                    // The longest row of buttons, and a list of files with all that is around it.
                    x: self.px(980),
                    y: self.px(600).min(tallest()),
                };
            }
            WM_DPICHANGED => {
                self.dpi.set((wp.0 & 0xFFFF) as i32);
                self.restyle();
                // SAFETY: the message carries the rectangle Windows suggests.
                let to = unsafe { &*(lp.0 as *const RECT) };
                let (w, h) = (to.right - to.left, to.bottom - to.top);
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                // SAFETY: moving our own window.
                let _ = unsafe { SetWindowPos(self.window, None, to.left, to.top, w, h, flags) };
                self.columns_of.set(None);
                self.draw();
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
                let was = theme::dark();
                theme::adopt();
                if msg != WM_THEMECHANGED || was != theme::dark() {
                    self.restyle();
                    self.draw();
                }
            }
            _ => return None,
        }
        Some(DONE)
    }

    fn notify(&self, lp: LPARAM) -> Option<LRESULT> {
        // SAFETY: WM_NOTIFY carries an NMHDR, and each code below the struct it documents.
        unsafe {
            let hdr = &*(lp.0 as *const NMHDR);
            let table = hdr.hwndFrom == self.list || hdr.hwndFrom == self.copies;
            if hdr.code == NM_CUSTOMDRAW && table {
                return Some(stripe(&mut *(lp.0 as *mut NMLVCUSTOMDRAW)));
            }
            if hdr.code == LVN_GETDISPINFOW && hdr.hwndFrom == self.copies {
                let view = self.view();
                let info = &mut *(lp.0 as *mut NMLVDISPINFOW);
                let rows = view.files.as_ref().map(|f| &f.copies.rows);
                let row = rows.and_then(|r| r.get(info.item.iItem as usize));
                let cell = row.and_then(|r| r.cells.get(info.item.iSubItem as usize));
                self.fill_text(info, cell.map_or(String::new(), |c| c.text(&self.locale)));
                return Some(LRESULT(0));
            }
            if hdr.code == LVN_GETDISPINFOW && hdr.hwndFrom == self.list {
                self.fill_cell(&mut *(lp.0 as *mut NMLVDISPINFOW));
                return Some(LRESULT(0));
            }
            if self.drawing.get() {
                return None;
            }
            match hdr.code {
                LVN_ITEMCHANGED => {
                    let change = &*(lp.0 as *const NMLISTVIEW);
                    let is = |state: u32| state & LVIS_SELECTED.0 != 0;
                    if is(change.uNewState) == is(change.uOldState) {
                        return None;
                    }
                    let row = usize::try_from(change.iItem).ok();
                    if hdr.hwndFrom == self.copies {
                        let selected = send(self.copies, LVM_GETNEXTITEM, usize::MAX, 2);
                        self.act(AppAction::SelectCopy(usize::try_from(selected).ok()));
                    } else if hdr.hwndFrom == self.list {
                        let selected = send(self.list, LVM_GETNEXTITEM, usize::MAX, 2);
                        self.act(AppAction::Select(usize::try_from(selected).ok()));
                    } else if is(change.uNewState) {
                        if let Some(page) = row.and_then(|i| Page::ALL.get(i)) {
                            self.act(AppAction::Open(*page));
                        }
                    }
                }
                LVN_COLUMNCLICK if hdr.hwndFrom == self.list => {
                    let click = &*(lp.0 as *const NMLISTVIEW);
                    self.act(AppAction::Sort(click.iSubItem.max(0) as usize));
                }
                NM_DBLCLK if hdr.hwndFrom == self.copies => self.act(AppAction::ActivateCopy),
                NM_RCLICK if hdr.hwndFrom == self.copies => {
                    self.act(AppAction::Context { copy: true })
                }
                NM_RCLICK if hdr.hwndFrom == self.list && self.lists_files() => {
                    self.act(AppAction::Context { copy: false })
                }
                NM_CLICK | NM_DBLCLK if hdr.hwndFrom == self.list && self.can_pick() => {
                    let click = &*(lp.0 as *const NMITEMACTIVATE);
                    let mut at = LVHITTESTINFO {
                        pt: click.ptAction,
                        ..Default::default()
                    };
                    let hit = &mut at as *mut _ as isize;
                    let row = send(self.list, LVM_SUBITEMHITTEST, 0, hit);
                    let on_box = at.flags.0 & LVHT_ONITEMSTATEICON.0 != 0;
                    match usize::try_from(row) {
                        Ok(row) if on_box => self.act(AppAction::Pick(row)),
                        _ if hdr.code == NM_DBLCLK => self.act(AppAction::Activate),
                        _ => return None,
                    }
                }
                LVN_KEYDOWN if hdr.hwndFrom == self.list && self.can_pick() => {
                    let key = (*(lp.0 as *const NMLVKEYDOWN)).wVKey;
                    let selected = send(self.list, LVM_GETNEXTITEM, usize::MAX, 2);
                    match usize::try_from(selected) {
                        Ok(row) if key == VK_SPACE.0 => self.act(AppAction::Pick(row)),
                        _ => return None,
                    }
                }
                NM_DBLCLK if hdr.hwndFrom == self.list => self.act(AppAction::Activate),
                _ => return None,
            }
        }
        Some(LRESULT(0))
    }

    // The table is virtual: Windows asks for the cells it is about to draw.
    fn fill_cell(&self, info: &mut NMLVDISPINFOW) {
        let view = self.view();
        let (row, column) = (info.item.iItem as usize, info.item.iSubItem as usize);
        if view.files.is_none() {
            let row = view.table.rows.get(row);
            let cell = row.and_then(|r| r.cells.get(column));
            let text = cell.map_or(String::new(), |c| c.text(&self.locale as &dyn Locale));
            return self.fill_text(info, text);
        }
        // The controller is only read, and nobody changes it while Windows draws.
        let Some(file) = self.app.try_borrow().ok().and_then(|a| a.file_row(row)) else {
            return self.fill_text(info, String::new());
        };
        if info.item.mask.contains(LVIF_IMAGE) {
            let kind = FileKind::ALL.iter().position(|k| *k == file.kind);
            info.item.iImage = kind.unwrap_or(0) as i32;
        }
        if info.item.mask.contains(LVIF_STATE) {
            // The first picture of a box is the empty one.
            info.item.state = LIST_VIEW_ITEM_STATE_FLAGS((1 + file.picked as u32) << 12);
        }
        let cell = file.cells.get(column);
        let text = cell.map_or(String::new(), |c| c.text(&self.locale as &dyn Locale));
        self.fill_text(info, text);
    }

    fn fill_text(&self, info: &mut NMLVDISPINFOW, text: String) {
        let item = &mut info.item;
        if !item.mask.contains(LVIF_TEXT) || item.cchTextMax <= 0 {
            return;
        }
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.truncate(item.cchTextMax as usize - 1);
        units.push(0);
        // SAFETY: `pszText` is the list's own buffer of `cchTextMax` units.
        unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), item.pszText.0, units.len()) };
    }

    fn lists_files(&self) -> bool {
        self.view().files.is_some()
    }

    fn can_pick(&self) -> bool {
        self.view().files.as_ref().is_some_and(|f| f.can_pick)
    }

    // --- drawing ----------------------------------------------------------

    /// Make every control show the controller's view.
    fn draw(&self) {
        let view = Rc::new(self.app.borrow().view());
        let before = self.view.replace(Rc::clone(&view));
        self.drawing.set(true);
        let title = |v: &View| v.screen.as_ref().map(|s| s.title.clone());
        let moved = title(&before) != title(&view);
        if moved {
            self.scroll.reset();
        }

        self.draw_screen(view.screen.as_ref());
        self.show(self.nav, view.screen.is_none());
        if view.screen.is_none() {
            let page = Page::ALL.iter().position(|p| *p == view.page).unwrap_or(0);
            self.select(self.nav, Some(page));
            set_text(self.title, view.page.title());
            set_text(self.about, view.about);
        }
        set_text(self.status, &view.status);
        self.draw_buttons(&view);

        let new_page = self.columns_of.get() != Some(view.listing);
        if new_page {
            self.draw_columns(self.list, &view.table);
            self.columns_of.set(Some(view.listing));
        }
        self.draw_sort_arrow(&view);
        let files = view.files.as_ref();
        let count = files.map_or(view.table.rows.len(), |f| f.count);
        self.draw_files(files, new_page);
        let version = |v: &View| v.files.as_ref().map(|f| f.version);
        if new_page || before.table != view.table || version(&before) != version(&view) {
            let keep_place = if new_page {
                0
            } else {
                LVSICF_NOSCROLL as isize
            };
            send(self.list, LVM_SETITEMCOUNT, count, keep_place);
            // SAFETY: repainting our own control.
            let _ = unsafe { InvalidateRect(Some(self.list), None, false) };
        }
        let selected = files.map_or(view.selected, |f| f.selected);
        self.select(self.list, selected);

        set_text(self.empty, view.empty);
        // An empty table's lines would run through the message, so it steps aside.
        let table = view.screen.as_ref().is_none_or(|s| s.table);
        let empty = count == 0 && !view.empty.is_empty();
        // SAFETY: plain focus calls on our own controls.
        unsafe {
            if empty && GetFocus() == self.list {
                let _ = SetFocus(Some(self.nav));
            }
        }
        self.show(self.list, table && !empty);
        self.show(self.empty, table && empty);
        if before.busy != view.busy || new_page {
            send(self.progress, PBM_SETMARQUEE, view.busy as usize, 0);
        }
        self.show(self.progress, view.busy);
        self.lay_out();
        self.keep_focus(&view, moved);
        self.drawing.set(false);
    }

    /// The keyboard must not be left on something that is gone, nor on a button that is another one
    /// on this screen than where it was pressed.
    fn keep_focus(&self, view: &View, moved: bool) {
        // SAFETY: plain focus calls on our own controls.
        unsafe {
            let now = GetFocus();
            let ours = GetAncestor(now, GA_ROOT) == self.window;
            let other = moved && self.foot.contains(&now);
            if !ours || now == self.window || (IsWindowVisible(now).as_bool() && !other) {
                return;
            }
            let field = IsWindowVisible(self.field).as_bool();
            let to = match &view.screen {
                None => self.nav,
                Some(_) if field => self.field,
                Some(s) if s.table => self.list,
                Some(_) => self.foot[0],
            };
            let _ = SetFocus(Some(to));
        }
    }

    /// What is around the list of files, or none of it.
    fn draw_files(&self, files: Option<&FilesView>, new_page: bool) {
        let kinds = files.map_or(&[][..], |f| &f.kinds);
        for (i, hwnd) in self.kinds.iter().enumerate() {
            if let Some(k) = kinds.get(i) {
                set_text(*hwnd, &k.label);
                send(*hwnd, BM_SETCHECK, k.shown as usize, 0);
            }
            self.show(*hwnd, i < kinds.len());
        }
        for hwnd in [self.filter, self.sizes, self.full, self.copies] {
            self.show(hwnd, files.is_some());
        }
        let boxes = files.is_some_and(|f| f.can_pick);
        let style = if boxes { LVS_EX_CHECKBOXES as isize } else { 0 };
        send(
            self.list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            LVS_EX_CHECKBOXES as usize,
            style,
        );
        if !boxes {
            // Else room for the boxes stays in front of every row.
            send(self.list, LVM_SETIMAGELIST, LVSIL_STATE as usize, 0);
        }
        if new_page {
            let icons = files.map_or(HIMAGELIST::default(), |_| self.kind_icons.get());
            send(self.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, icons.0);
        }
        let Some(f) = files else {
            return;
        };
        set_text(self.filter, &f.filter);
        if send(self.sizes, CB_GETCURSEL, 0, 0) != f.least as isize {
            send(self.sizes, CB_SETCURSEL, f.least, 0);
        }
        send(self.full, BM_SETCHECK, f.full_paths as usize, 0);
        if new_page {
            self.draw_columns(self.copies, &f.copies);
        }
        send(self.copies, LVM_SETITEMCOUNT, f.copies.rows.len(), 0);
        self.select(self.copies, f.copy);
        // SAFETY: repainting our own control.
        let _ = unsafe { InvalidateRect(Some(self.copies), None, false) };
    }

    /// Whether a key is for the lines. Lists, pulldowns and what is typed in need their own.
    fn scrolls_with(&self, focus: HWND, code: u16) -> bool {
        let view = self.view();
        let lines = view.screen.as_ref().is_some_and(|s| !s.table);
        let page = code == VK_PRIOR.0 || code == VK_NEXT.0;
        let ends = code == VK_HOME.0 || code == VK_END.0;
        lines && (page || (ends && focus != self.field))
    }

    /// Make the controls for so many lines, and keep them.
    fn have_lines(&self, many: usize) {
        let before = self.lines.borrow().len();
        for at in before..many.min(LINES) {
            let Ok(l) = make_line(self.scroll.pane, self.instance, at) else {
                break;
            };
            self.style_line(&l);
            self.lines.borrow_mut().push(l);
        }
        if before < many {
            // Behind them for the Tab key.
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            // SAFETY: our own control.
            let _ = unsafe { SetWindowPos(self.field, Some(HWND_BOTTOM), 0, 0, 0, 0, flags) };
        }
    }

    fn style_line(&self, l: &LineControls) {
        let (body, _) = self.fonts.get().unwrap_or_default();
        for hwnd in l.all() {
            send(hwnd, WM_SETFONT, body.0 as usize, 1);
        }
        theme::button(l.push);
        theme::tick_box(l.tick);
        theme::radio(l.radio);
    }

    fn draw_screen(&self, screen: Option<&Screen>) {
        let none = Screen::default();
        let s = screen.unwrap_or(&none);
        if screen.is_some() {
            set_text(self.title, &s.title);
            set_text(self.about, &s.about);
        }
        set_text(self.big, s.big.as_deref().unwrap_or_default());
        self.show(self.big, s.big.is_some());
        let mut field = false;
        self.have_lines(s.lines.len());
        let lines = self.lines.borrow().clone();
        for (i, c) in lines.iter().enumerate() {
            let Some(l) = s.lines.get(i) else {
                for hwnd in c.all() {
                    self.show(hwnd, false);
                }
                continue;
            };
            let boxed = matches!(l.control, Control::Tick(_) | Control::Choice(_));
            set_text(c.title, &l.title);
            set_text(c.detail, &l.detail);
            set_text(c.amount, &l.amount);
            self.show(c.title, !boxed);
            self.show(c.detail, !l.detail.is_empty());
            self.show(c.amount, !l.amount.is_empty());
            for (hwnd, on) in [
                (c.push, matches!(l.control, Control::Button(_))),
                (c.tick, matches!(l.control, Control::Tick(_))),
                (c.radio, matches!(l.control, Control::Choice(_))),
            ] {
                self.show(hwnd, on);
            }
            match &l.control {
                Control::Nothing => {}
                Control::Button(label) => set_text(c.push, label),
                Control::Tick(on) | Control::Choice(on) => {
                    let hwnd = match l.control {
                        Control::Tick(_) => c.tick,
                        _ => c.radio,
                    };
                    set_text(hwnd, &l.title);
                    send(hwnd, BM_SETCHECK, *on as usize, 0);
                }
                Control::Field(text) => {
                    field = true;
                    set_text(self.field, text);
                }
            }
        }
        self.show(self.field, field);
        self.show(self.scroll.pane, !s.lines.is_empty());
        for (i, hwnd) in self.foot.iter().enumerate() {
            let button = s.buttons.get(i);
            if let Some(b) = button {
                set_text(*hwnd, b.label);
                // SAFETY: a plain change of our own control.
                let _ = unsafe { EnableWindow(*hwnd, b.enabled) };
                let style = match b.primary {
                    true => BS_DEFPUSHBUTTON,
                    false => BS_PUSHBUTTON,
                };
                send(*hwnd, BM_SETSTYLE, style as usize, 1);
            }
            self.show(*hwnd, button.is_some());
        }
    }

    fn draw_buttons(&self, view: &View) {
        for (hwnd, command) in self.buttons.iter().zip(COMMANDS) {
            let mut buttons = view.buttons.iter().filter(|_| view.screen.is_none());
            let button = buttons.find(|b| b.command == command);
            // SAFETY: plain queries and changes on our own controls.
            unsafe {
                if let Some(b) = button {
                    set_text(*hwnd, b.label);
                    if IsWindowEnabled(*hwnd).as_bool() != b.enabled {
                        let _ = EnableWindow(*hwnd, b.enabled);
                    }
                    if let Some(ticked) = b.ticked {
                        send(*hwnd, BM_SETCHECK, ticked as usize, 0);
                    }
                }
                // The keyboard must not be left on a button that has gone or gone grey.
                if GetFocus() == *hwnd && !button.is_some_and(|b| b.enabled) {
                    let _ = SetFocus(Some(self.list));
                }
            }
            self.show(*hwnd, button.is_some());
        }
    }

    fn draw_columns(&self, list: HWND, table: &Table) {
        while send(list, LVM_DELETECOLUMN, 0, 0) != 0 {}
        for (i, column) in table.columns.iter().enumerate() {
            let mut title = wide(column.title);
            // The first column of a list is always on the left, whatever it is asked for.
            let format = if column.right {
                LVCFMT_RIGHT
            } else {
                LVCFMT_LEFT
            };
            let column = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt: format,
                cx: self.column_width(column.width),
                pszText: PWSTR(title.as_mut_ptr()),
                ..Default::default()
            };
            send(list, LVM_INSERTCOLUMNW, i, &column as *const _ as isize);
        }
    }

    fn draw_sort_arrow(&self, view: &View) {
        let Some(header) = theme::header_of(self.list) else {
            return;
        };
        for i in 0..view.table.columns.len() {
            let mut item = HDITEMW {
                mask: HDI_FORMAT,
                ..Default::default()
            };
            send(header, HDM_GETITEMW, i, &mut item as *mut _ as isize);
            let plain = item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
            let arrow = match view.sort.filter(|s| s.column == i) {
                Some(s) if s.descending => HDF_SORTDOWN.0,
                Some(_) => HDF_SORTUP.0,
                None => 0,
            };
            if item.fmt.0 != plain | arrow {
                item.fmt = HEADER_CONTROL_FORMAT_FLAGS(plain | arrow);
                send(header, HDM_SETITEMW, i, &item as *const _ as isize);
            }
        }
    }

    fn select(&self, list: HWND, row: Option<usize>) {
        let now = usize::try_from(send(list, LVM_GETNEXTITEM, usize::MAX, 2)).ok();
        if now == row {
            return;
        }
        let set = |index: usize, state: LIST_VIEW_ITEM_STATE_FLAGS| {
            let item = LVITEMW {
                state,
                stateMask: LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
                ..Default::default()
            };
            send(list, LVM_SETITEMSTATE, index, &item as *const _ as isize);
        };
        set(usize::MAX, LIST_VIEW_ITEM_STATE_FLAGS(0));
        if let Some(row) = row {
            set(
                row,
                LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0),
            );
            send(list, LVM_ENSUREVISIBLE, row, 0);
        }
    }

    fn show(&self, hwnd: HWND, on: bool) {
        // SAFETY: plain calls on our own control.
        unsafe {
            let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
            if style.contains(WS_VISIBLE) != on {
                let _ = ShowWindow(hwnd, if on { SW_SHOWNA } else { SW_HIDE });
            }
        }
    }

    /// Where the page starts, to the right of the navigation.
    fn page_left(&self) -> i32 {
        match self.view().screen {
            Some(_) => 0,
            None => self.px(196),
        }
    }

    /// The bar of types with its legend, and the filters. Returns where the list begins.
    fn lay_out_files(&self, f: &FilesView, x: i32, top: i32, inner: i32) -> i32 {
        let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS;
            // SAFETY: moving our own control.
            let _ = unsafe { SetWindowPos(hwnd, None, x, y, w.max(0), h.max(0), flags) };
        };
        let color = |kind: FileKind| {
            let (r, g, b) = kind.color();
            r as u32 | (g as u32) << 8 | (b as u32) << 16
        };
        let mut colors = self.colors.borrow_mut();
        let mut y = top;
        let shown = f.kinds.iter().filter(|k| k.shown);
        let all: u64 = shown.clone().map(|k| k.bytes).sum();
        let mut from = x;
        let mut sum = 0u64;
        for k in shown {
            sum += k.bytes;
            let to = x + (inner as f64 * (sum as f64 / all.max(1) as f64)) as i32;
            let part = RECT {
                left: from,
                top: y,
                right: to.max(from + self.px(2)).min(x + inner),
                bottom: y + self.px(12),
            };
            from = part.right;
            colors.push((part, color(k.kind)));
        }
        y += self.px(20);
        let mut at = x;
        for (k, hwnd) in f.kinds.iter().zip(self.kinds) {
            let square = self.px(12);
            let w = square + self.px(6) + self.text_width(&k.label) + self.px(28);
            if at > x && at + w > x + inner {
                at = x;
                y += self.px(26);
            }
            let top = y + self.px(5);
            let legend = RECT {
                left: at,
                top,
                right: at + square,
                bottom: top + square,
            };
            colors.push((legend, color(k.kind)));
            place(
                hwnd,
                at + square + self.px(6),
                y,
                w - square - self.px(6),
                self.px(22),
            );
            at += w + self.px(12);
        }
        y += self.px(30);
        let (filter, sizes) = (self.px(260), self.px(130));
        place(self.filter, x, y, filter, self.px(26));
        // Of a pulldown the height is that of the open one.
        place(self.sizes, x + filter + self.px(12), y, sizes, self.px(200));
        let full = x + filter + sizes + self.px(28);
        place(self.full, full, y + self.px(2), self.px(140), self.px(22));
        y + self.px(36)
    }

    /// The simple screens: a column in the middle, or all of the width for a table.
    fn lay_out_screen(&self, s: &Screen, width: i32, bottom: i32) {
        let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS;
            // SAFETY: moving our own control.
            let _ = unsafe { SetWindowPos(hwnd, None, x, y, w.max(0), h.max(0), flags) };
        };
        let gap = self.px(24);
        let all = width - 2 * gap;
        let inner = if s.table { all } else { all.min(self.px(760)) };
        let x = (width - inner) / 2;
        let top = if s.table { gap } else { self.px(40) };
        place(self.title, x, top, inner, self.px(34));
        place(self.about, x, top + self.px(38), inner, self.px(20));
        let mut y = top + self.px(74);
        if s.big.is_some() {
            place(self.big, x, y, inner, self.px(34));
            y += self.px(46);
        }
        let foot = bottom - self.px(50);
        let view = self.view();
        self.colors.borrow_mut().clear();
        if let Some(files) = &view.files {
            y = self.lay_out_files(files, x, y, inner);
        }
        let mut between = Vec::new();
        // All sizes end at one edge, whether their line has a button or not.
        let push = self.px(100);
        let pushes = s
            .lines
            .iter()
            .any(|l| matches!(l.control, Control::Button(_)));
        let right = x + inner - if pushes { push + self.px(16) } else { 0 };
        let is_boxed = |l: &Line| matches!(l.control, Control::Tick(_) | Control::Choice(_));
        let height_of = |l: &Line| match (l.detail.is_empty(), is_boxed(l)) {
            (false, _) => self.px(56),
            (true, true) => self.px(36),
            (true, false) => self.px(48),
        };
        let lines = self.lines.borrow().clone();
        let shown = || s.lines.iter().zip(&lines);
        let content: i32 = shown().map(|(l, _)| height_of(l)).sum();
        // A table below them keeps some room.
        let below = self.px(if s.table { 180 } else { 12 });
        let room = content.min((foot - below - y).max(self.px(56)));
        self.scroll.fit(content, room);
        place(self.scroll.pane, 0, y, width, room);
        let end = y + room;
        let mut y = 0;
        for (l, c) in shown() {
            let boxed = is_boxed(l);
            let height = height_of(l);
            between.push(RECT {
                left: x,
                top: y,
                right: x + inner,
                bottom: y + 1,
            });
            let row = self.px(20);
            let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
                place(hwnd, x, y - self.scroll.at(), w, h);
            };
            let text = if l.detail.is_empty() {
                (height - row) / 2
            } else {
                self.px(9)
            };
            let amount = self.px(110);
            let field = self.px(280);
            let room = match (&l.control, l.amount.is_empty()) {
                (Control::Field(_), _) => inner - field - self.px(16),
                (_, false) => right - x - amount - self.px(12),
                (_, true) => right - x,
            };
            place(c.title, x, y + text, room, row);
            place(c.tick, x, y + text - self.px(2), room, row + self.px(1));
            place(c.radio, x, y + text - self.px(2), room, row + self.px(1));
            let indent = if boxed { self.px(20) } else { 0 };
            place(
                c.detail,
                x + indent,
                y + text + row,
                room - indent,
                self.px(20),
            );
            place(
                c.amount,
                right - amount,
                y + (height - row) / 2,
                amount,
                row,
            );
            let h = self.px(30);
            place(c.push, x + inner - push, y + (height - h) / 2, push, h);
            if let Control::Field(_) = l.control {
                let h = self.px(26);
                place(
                    self.field,
                    x + inner - field,
                    y + (height - h) / 2,
                    field,
                    h,
                );
            }
            y += height;
        }
        let y = end;
        self.between.replace(between);
        self.scroll.redraw();
        if s.table {
            let table = x - self.px(6);
            let wide = width - table - self.px(8);
            let mut end = foot - self.px(12);
            if let Some(files) = &view.files {
                let copies = self.px(132);
                place(self.copies, table, end - copies, wide, copies);
                self.fill_width(self.copies, &files.copies, wide);
                end -= copies + self.px(10);
            }
            place(self.list, table, y, wide, end - y);
            self.fill_width(self.list, &view.table, wide);
            place(self.empty, x, y + self.px(40), inner, self.px(44));
        }
        let mut at = x;
        for (b, hwnd) in s.buttons.iter().zip(self.foot) {
            let w = (self.text_width(b.label) + self.px(36)).max(self.px(104));
            let under = if s.table {
                foot
            } else {
                (y + self.px(20)).min(foot)
            };
            place(hwnd, at, under, w, self.px(32));
            at += w + self.px(8);
        }
    }

    fn status_top(&self, height: i32) -> i32 {
        height - self.px(32)
    }

    fn lay_out(&self) {
        let mut rc = RECT::default();
        // SAFETY: a plain query.
        let _ = unsafe { GetClientRect(self.window, &mut rc) };
        let (width, height) = (rc.right, rc.bottom);
        if width == 0 {
            return; // Minimised.
        }
        let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS;
            // SAFETY: moving our own control.
            let _ = unsafe { SetWindowPos(hwnd, None, x, y, w.max(0), h.max(0), flags) };
        };
        let (gap, left, bottom) = (self.px(16), self.page_left(), self.status_top(height));
        let inner = width - left - 2 * gap;

        let view = self.view();
        let bar = self.px(140);
        let room = if view.busy { bar + 2 * gap } else { gap };
        let line = bottom + self.px(7);
        place(self.status, gap, line, width - gap - room, self.px(18));
        place(
            self.progress,
            width - bar - gap,
            line + self.px(4),
            bar,
            self.px(10),
        );
        // SAFETY: repainting our own window.
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
        if let Some(screen) = &view.screen {
            return self.lay_out_screen(screen, width, bottom);
        }
        self.between.borrow_mut().clear();
        self.colors.borrow_mut().clear();

        let nav_width = left - self.px(12);
        let mut before = RECT::default();
        // SAFETY: a plain query.
        let _ = unsafe { GetClientRect(self.nav, &mut before) };
        place(
            self.nav,
            self.px(6),
            self.px(12),
            nav_width,
            bottom - self.px(12),
        );
        // Beside its scroll bar, when the pages do not all fit.
        let fits = send(self.nav, LVM_GETCOUNTPERPAGE, 0, 0) >= Page::ALL.len() as isize;
        let bar = if fits { 0 } else { self.px(18) };
        send(self.nav, LVM_SETCOLUMNWIDTH, 0, (nav_width - bar) as isize);
        if before.bottom != bottom - self.px(12) {
            // Chosen while the list was lower, it may be out of sight now.
            let page = Page::ALL.iter().position(|p| *p == view.page);
            send(self.nav, LVM_ENSUREVISIBLE, page.unwrap_or(0), 0);
        }
        // Cut off the divider the list draws after its last column. The window owns the region.
        // SAFETY: a region made here and handed over.
        unsafe {
            let seen = CreateRectRgn(0, 0, nav_width - self.px(2), height);
            SetWindowRgn(self.nav, Some(seen), true);
        }

        place(self.title, left + gap, self.px(12), inner, self.px(34));
        place(self.about, left + gap, self.px(48), inner, self.px(20));
        let (mut x, mut y) = (left + gap, self.px(78));
        for (hwnd, command) in self.buttons.iter().zip(COMMANDS) {
            let Some(button) = view.buttons.iter().find(|b| b.command == command) else {
                continue;
            };
            let extra = if button.ticked.is_some() { 26 } else { 28 };
            let w = self.text_width(button.label) + self.px(extra);
            let w = if button.ticked.is_some() {
                w
            } else {
                w.max(self.px(68))
            };
            if x > left + gap && x + w > width - gap {
                (x, y) = (left + gap, y + self.px(36));
            }
            place(*hwnd, x, y, w, self.px(30));
            x += w + self.px(8);
        }
        let top = y + self.px(42);
        // A cell's text starts six pixels in, so this lines it up with the heading.
        let table = left + gap - self.px(6);
        place(self.list, table, top, width - table, bottom - top);
        self.fill_width(self.list, &view.table, width - table);
        place(
            self.empty,
            left + gap,
            top + self.px(72),
            inner,
            self.px(44),
        );
    }

    /// Let the last column of text take what is left, when the user has not made others wider. A
    /// number far from its title is hard to follow.
    fn fill_width(&self, list: HWND, table: &Table, width: i32) {
        let columns = &table.columns;
        let Some(wide) = columns.iter().rposition(|c| !c.right) else {
            return;
        };
        let others = (0..columns.len()).filter(|i| *i != wide);
        let others: isize = others.map(|i| send(list, LVM_GETCOLUMNWIDTH, i, 0)).sum();
        // SAFETY: a plain query. Room is kept for the scroll bar, so it never causes another.
        let bar = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, self.dpi.get() as u32) };
        let rest = width as isize - others - bar as isize;
        let least = self.column_width(columns[wide].width) as isize;
        // On a narrow window that column keeps a readable width, and the table scrolls.
        let wanted = rest.max(least.min(self.px(160) as isize));
        if send(list, LVM_GETCOLUMNWIDTH, wide, 0) != wanted {
            send(list, LVM_SETCOLUMNWIDTH, wide, wanted);
        }
    }

    fn column_width(&self, characters: u16) -> i32 {
        self.px(characters as i32 * 6 + 18)
    }

    fn text_width(&self, text: &str) -> i32 {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let Some((body, _)) = self.fonts.get() else {
            return 0;
        };
        // SAFETY: measuring with our font in the window's DC, which is given back.
        unsafe {
            let hdc = GetDC(Some(self.window));
            let old = SelectObject(hdc, body.into());
            let _ = GetTextExtentPoint32W(hdc, &units, &mut size);
            SelectObject(hdc, old);
            ReleaseDC(Some(self.window), hdc);
        }
        size.cx
    }

    fn paint(&self) {
        let (mut ps, mut rc) = (PAINTSTRUCT::default(), RECT::default());
        // SAFETY: the paint cycle of our own window.
        unsafe {
            let hdc = BeginPaint(self.window, &mut ps);
            let _ = GetClientRect(self.window, &mut rc);
            let page = RECT {
                left: self.page_left(),
                bottom: self.status_top(rc.bottom),
                ..rc
            };
            FillRect(
                hdc,
                &RECT {
                    right: page.left,
                    ..rc
                },
                theme::window_brush(),
            );
            FillRect(
                hdc,
                &RECT {
                    top: page.bottom,
                    ..rc
                },
                theme::window_brush(),
            );
            FillRect(hdc, &page, theme::page_brush());
            for (rc, color) in self.colors.borrow().iter() {
                let brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(*color));
                FillRect(hdc, rc, brush);
                let _ = DeleteObject(brush.into());
            }
            let _ = EndPaint(self.window, &ps);
        }
    }

    fn paint_lines(&self) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: the paint cycle of our own window.
        unsafe {
            let hdc = BeginPaint(self.scroll.pane, &mut ps);
            FillRect(hdc, &ps.rcPaint, theme::page_brush());
            let line = CreateSolidBrush(theme::colors().line);
            let at = self.scroll.at();
            for rc in self.between.borrow().iter() {
                let rc = RECT {
                    top: rc.top - at,
                    bottom: rc.bottom - at,
                    ..*rc
                };
                FillRect(hdc, &rc, line);
            }
            let _ = DeleteObject(line.into());
            let _ = EndPaint(self.scroll.pane, &ps);
        }
    }

    fn control_color(&self, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let hwnd = HWND(lp.0 as _);
        let c = theme::colors();
        if hwnd == self.field || hwnd == self.filter {
            // SAFETY: as below.
            unsafe {
                SetTextColor(HDC(wp.0 as _), c.text);
                SetBkColor(HDC(wp.0 as _), c.window);
            }
            return LRESULT(theme::window_brush().0 as isize);
        }
        let detail = self.lines.borrow().iter().any(|l| l.detail == hwnd);
        let faint = hwnd == self.about || hwnd == self.empty || detail;
        let on_page = hwnd != self.status;
        // SAFETY: the DC the control handed us for this paint.
        unsafe {
            SetTextColor(HDC(wp.0 as _), if faint { c.faint } else { c.text });
            SetBkMode(HDC(wp.0 as _), TRANSPARENT);
        }
        let brush = if on_page {
            theme::page_brush()
        } else {
            theme::window_brush()
        };
        LRESULT(brush.0 as isize)
    }

    // --- fonts, icons and colours -----------------------------------------

    fn free_drawing(&self) {
        // SAFETY: our own objects; the controls that used them are given new ones or are gone.
        unsafe {
            if let Some((body, title)) = self.fonts.take() {
                let _ = DeleteObject(body.into());
                let _ = DeleteObject(title.into());
            }
            for icons in [&self.icons, &self.kind_icons] {
                let icons = icons.replace(HIMAGELIST::default());
                if !icons.is_invalid() {
                    let _ = ImageList_Destroy(Some(icons));
                }
            }
        }
    }

    /// Fonts, icons and colours for the current scale and mode.
    fn restyle(&self) {
        let old_fonts = self.fonts.take();
        let old_icons = self.icons.replace(HIMAGELIST::default());
        let fonts = make_fonts(self.dpi.get());
        self.fonts.set(Some((fonts.body, fonts.title)));
        let c = theme::colors();

        theme::title_bar(self.window);
        let labels = [self.about, self.empty, self.status, self.nav, self.list];
        for hwnd in labels.into_iter().chain(self.buttons) {
            send(hwnd, WM_SETFONT, fonts.body.0 as usize, 1);
        }
        let lines = self.lines.borrow().clone();
        for l in &lines {
            self.style_line(l);
        }
        // Its scroll bar.
        theme::button(self.scroll.pane);
        for hwnd in self.foot {
            send(hwnd, WM_SETFONT, fonts.body.0 as usize, 1);
            theme::button(hwnd);
        }
        for hwnd in self.kinds.into_iter().chain([self.full]) {
            send(hwnd, WM_SETFONT, fonts.body.0 as usize, 1);
            theme::tick_box(hwnd);
        }
        for hwnd in [self.filter, self.sizes, self.copies] {
            send(hwnd, WM_SETFONT, fonts.body.0 as usize, 1);
        }
        theme::button(self.filter);
        theme::pulldown(self.sizes);
        theme::list(self.copies, c.page);
        send(self.field, WM_SETFONT, fonts.body.0 as usize, 1);
        theme::button(self.field);
        send(self.big, WM_SETFONT, fonts.title.0 as usize, 1);
        send(self.title, WM_SETFONT, fonts.title.0 as usize, 1);
        for (hwnd, command) in self.buttons.iter().zip(COMMANDS) {
            match command {
                Command::Everywhere | Command::Quick | Command::FullSpeed => theme::tick_box(*hwnd),
                _ => theme::button(*hwnd),
            }
        }
        theme::list(self.nav, c.window);
        theme::list(self.list, c.page);
        let pages: Vec<(char, u32)> = Page::ALL.map(|p| (glyph(p), c.text.0)).to_vec();
        let icons = make_icons(&pages, self.px(18), self.px(34));
        send(self.nav, LVM_SETIMAGELIST, LVSIL_SMALL as usize, icons.0);
        let kinds = FileKind::ALL.map(|k| {
            let (r, g, b) = k.color();
            (kind_glyph(k), r as u32 | (g as u32) << 8 | (b as u32) << 16)
        });
        let small = make_icons(&kinds, self.px(15), self.px(24));
        let old_small = self.kind_icons.replace(small);
        // The list gets it with its columns.
        self.columns_of.set(None);
        send(self.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, 0);
        if !old_small.is_invalid() {
            // SAFETY: the list was just told to use it no more.
            let _ = unsafe { ImageList_Destroy(Some(old_small)) };
        }
        self.icons.set(icons);

        // SAFETY: nothing uses the old objects any more; then everything is drawn again.
        unsafe {
            if let Some((body, title)) = old_fonts {
                let _ = DeleteObject(body.into());
                let _ = DeleteObject(title.into());
            }
            if !old_icons.is_invalid() {
                let _ = ImageList_Destroy(Some(old_icons));
            }
            let all = RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN;
            let _ = RedrawWindow(Some(self.window), None, None, all);
        }
    }
}

/// The user's message font, and the same face larger for the page title.
fn make_fonts(dpi: i32) -> Fonts {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let size = metrics.cbSize;
    // SAFETY: a query into a struct of the size passed; then two fonts from it.
    unsafe {
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            size,
            Some(&mut metrics as *mut _ as *mut _),
            0,
            dpi as u32,
        );
        let body = metrics.lfMessageFont;
        let mut title = body;
        title.lfHeight = body.lfHeight * 5 / 3;
        title.lfWeight = 600;
        Fonts {
            body: CreateFontIndirectW(&body),
            title: CreateFontIndirectW(&title),
        }
    }
}

/// Pictures drawn from the system's icon font, each in its colour. Each sits in
/// a taller image, which is what gives the list its row height.
fn make_icons(which: &[(char, u32)], size: i32, height: i32) -> HIMAGELIST {
    let width = height * 5 / 6;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: every object made here is freed here, except the list, which the caller owns;
    // `bits` points at width * height pixels for as long as its bitmap lives.
    unsafe {
        let list = ImageList_Create(width, height, ILC_COLOR32, which.len() as i32, 0);
        let hdc = CreateCompatibleDC(None);
        let font = icon_font(hdc, size);
        for (glyph, ink) in which {
            let (r, g, b) = (ink & 0xFF, ink >> 8 & 0xFF, ink >> 16 & 0xFF);
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                continue;
            };
            let old = (
                SelectObject(hdc, bitmap.into()),
                SelectObject(hdc, font.into()),
            );
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, windows::Win32::Foundation::COLORREF(0xFF_FFFF));
            let text = [*glyph as u16];
            let mut extent = SIZE::default();
            let _ = GetTextExtentPoint32W(hdc, &text, &mut extent);
            let (x, y) = ((width - extent.cx) / 2, (height - extent.cy) / 2);
            let _ = TextOutW(hdc, x, y, &text);
            SelectObject(hdc, old.1);
            SelectObject(hdc, old.0);
            // White on black is the coverage: turn it into the ink with that much alpha.
            let pixels =
                std::slice::from_raw_parts_mut(bits as *mut u32, (width * height) as usize);
            for p in pixels {
                let a = *p & 0xFF;
                *p = a << 24 | (r * a / 255) << 16 | (g * a / 255) << 8 | (b * a / 255);
            }
            ImageList_Add(list, bitmap, None);
            let _ = DeleteObject(bitmap.into());
        }
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(hdc);
        list
    }
}

/// Windows 11's icon font, else Windows 10's.
fn icon_font(hdc: HDC, size: i32) -> HFONT {
    use windows::Win32::Graphics::Gdi::GetTextFaceW;
    let make = |face: PCWSTR| {
        // SAFETY: a font the caller frees.
        unsafe {
            CreateFontW(
                -size,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                face,
            )
        }
    };
    let font = make(w!("Segoe Fluent Icons"));
    let mut face = [0u16; 32];
    // SAFETY: asking which face was really chosen, then putting the DC back.
    unsafe {
        let old = SelectObject(hdc, font.into());
        GetTextFaceW(hdc, Some(&mut face));
        SelectObject(hdc, old);
        if from_wide(&face) == "Segoe Fluent Icons" {
            return font;
        }
        let _ = DeleteObject(font.into());
    }
    make(w!("Segoe MDL2 Assets"))
}
