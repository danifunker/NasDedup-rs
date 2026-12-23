//! Light or dark, following the system's app theme. Cut down from
//! rusty-backup's Win32 shell (`frontends/win32/src/theme.rs`), which explains
//! the method: the dark title bar is documented; dark lists, buttons and scroll
//! bars come from the `DarkMode_*` styles and a few `uxtheme` ordinals that every
//! dark Win32 program uses (Windows 10 1809 and later, ignored before). Task
//! dialogs have no dark form.

use std::cell::Cell;

use windows::core::{w, BOOL, PCSTR, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, DrawFocusRect, DrawTextW, EndPaint, FillRect,
    GetSysColor, InvalidateRect, SelectObject, SetBkMode, SetTextColor, COLOR_3DFACE,
    COLOR_GRAYTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, DT_CALCRECT, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC, HFONT, HGDIOBJ, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::{
    CloseThemeData, DrawThemeBackground, GetThemePartSize, OpenThemeData, SetWindowTheme,
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, LVM_GETHEADER,
    LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, NMCUSTOMDRAW, NMHDR, NM_CUSTOMDRAW,
    TS_DRAW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowTextW, SendMessageW, BM_GETCHECK, BM_GETSTATE, BM_SETCHECK,
    BM_SETSTATE, WM_ENABLE, WM_ERASEBKGND, WM_GETFONT, WM_KILLFOCUS, WM_NOTIFY, WM_PAINT,
    WM_SETFOCUS, WM_SETTEXT, WM_UPDATEUISTATE,
};

thread_local! {
    static DARK: Cell<bool> = const { Cell::new(false) };
    /// The window and page brushes of the current mode.
    static BRUSHES: Cell<Option<(HBRUSH, HBRUSH)>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
pub struct Colors {
    /// Behind the navigation and the status line.
    pub window: COLORREF,
    /// Behind the page and its table.
    pub page: COLORREF,
    pub text: COLORREF,
    /// Behind every other row of a table.
    pub stripe: COLORREF,
    /// Between the lines of a screen.
    pub line: COLORREF,
    /// Descriptions, and text that cannot be used now.
    pub faint: COLORREF,
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

pub fn colors() -> Colors {
    if dark() {
        return Colors {
            window: rgb(0x20, 0x20, 0x20),
            page: rgb(0x19, 0x19, 0x19),
            text: rgb(0xf0, 0xf0, 0xf0),
            stripe: rgb(0x23, 0x23, 0x23),
            line: rgb(0x33, 0x33, 0x33),
            faint: rgb(0xa0, 0xa0, 0xa0),
        };
    }
    // SAFETY: plain system colour reads, which also follow a high-contrast theme.
    unsafe {
        Colors {
            window: COLORREF(GetSysColor(COLOR_3DFACE)),
            page: COLORREF(GetSysColor(COLOR_WINDOW)),
            text: COLORREF(GetSysColor(COLOR_WINDOWTEXT)),
            // Another background would not go with the text of a high-contrast theme.
            stripe: match GetSysColor(COLOR_WINDOW) {
                0xff_ffff => rgb(0xf3, 0xf5, 0xf7),
                other => COLORREF(other),
            },
            line: COLORREF(GetSysColor(COLOR_3DFACE)),
            faint: COLORREF(GetSysColor(COLOR_GRAYTEXT)),
        }
    }
}

pub fn dark() -> bool {
    DARK.get()
}

fn wanted() -> bool {
    match std::env::var("NASDEDUP_THEME").as_deref() {
        Ok("dark") => return true,
        Ok("light") => return false,
        _ => {}
    }
    let mut light = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: a DWORD read into a local of that size.
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    found.is_ok() && light == 0
}

fn uxtheme(ordinal: u16) -> Option<unsafe extern "system" fn() -> isize> {
    // SAFETY: a system library; a missing ordinal answers None.
    unsafe {
        let lib = LoadLibraryW(w!("uxtheme.dll")).ok()?;
        GetProcAddress(lib, PCSTR(ordinal as usize as *const u8))
    }
}

/// Take the mode the system asks for now.
pub fn adopt() {
    let dark = wanted();
    DARK.set(dark);
    if let Some((a, b)) = BRUSHES.take() {
        for brush in [a, b] {
            // SAFETY: our own brushes; every paint asks for them again.
            let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
        }
    }
    // SAFETY: the known signatures of 135 SetPreferredAppMode and 104 RefreshImmersiveColorPolicyState.
    unsafe {
        if let Some(f) = uxtheme(135) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set(if dark { 2 } else { 3 });
        }
        if let Some(f) = uxtheme(104) {
            f();
        }
    }
}

fn brushes() -> (HBRUSH, HBRUSH) {
    BRUSHES.get().unwrap_or_else(|| {
        let c = colors();
        // SAFETY: solid brushes we own until the mode changes.
        let made = unsafe { (CreateSolidBrush(c.window), CreateSolidBrush(c.page)) };
        BRUSHES.set(Some(made));
        made
    })
}

pub fn window_brush() -> HBRUSH {
    brushes().0
}

pub fn page_brush() -> HBRUSH {
    brushes().1
}

pub fn title_bar(hwnd: HWND) {
    let on = BOOL::from(dark());
    // SAFETY: a documented attribute; older systems ignore it.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &on as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        )
    };
}

fn style(hwnd: HWND, dark_style: PCWSTR, light_style: PCWSTR) {
    // SAFETY: theming our own control; ordinal 133 is AllowDarkModeForWindow.
    unsafe {
        if let Some(f) = uxtheme(133) {
            let allow: unsafe extern "system" fn(HWND, BOOL) -> BOOL = std::mem::transmute(f);
            let _ = allow(hwnd, BOOL::from(dark()));
        }
        let wanted = if dark() { dark_style } else { light_style };
        let _ = SetWindowTheme(hwnd, wanted, PCWSTR::null());
    }
}

pub fn button(hwnd: HWND) {
    style(hwnd, w!("DarkMode_Explorer"), w!("Explorer"));
}

/// A tick box: the dark style draws its label black, so in dark mode it is painted here.
pub fn tick_box(hwnd: HWND) {
    box_of(hwnd, CHECKBOX);
}

/// The same for one of several.
pub fn radio(hwnd: HWND) {
    box_of(hwnd, RADIO);
}

/// The parts of a button in the system's theme.
const RADIO: i32 = 2;
const CHECKBOX: i32 = 3;

fn box_of(hwnd: HWND, part: i32) {
    button(hwnd);
    // SAFETY: subclassing our own control; doing it again only replaces the same entry.
    let _ = unsafe { SetWindowSubclass(hwnd, Some(tick_proc), 1, part as usize) };
}

/// A pulldown.
pub fn pulldown(hwnd: HWND) {
    style(hwnd, w!("DarkMode_CFD"), w!("CFD"));
}

/// A list on `background`.
pub fn list(hwnd: HWND, background: COLORREF) {
    style(hwnd, w!("DarkMode_Explorer"), w!("Explorer"));
    let send = |msg, color: COLORREF| {
        // SAFETY: a colour message to our own list.
        unsafe { SendMessageW(hwnd, msg, None, Some(LPARAM(color.0 as isize))) };
    };
    send(LVM_SETBKCOLOR, background);
    send(LVM_SETTEXTBKCOLOR, background);
    send(LVM_SETTEXTCOLOR, colors().text);
    if let Some(header) = header_of(hwnd) {
        style(header, w!("DarkMode_ItemsView"), w!("ItemsView"));
        // The header reports its drawing to the list, so the list answers for it.
        // SAFETY: as in `tick_box`.
        let _ = unsafe { SetWindowSubclass(hwnd, Some(list_proc), 1, 0) };
    }
}

pub fn header_of(list: HWND) -> Option<HWND> {
    // SAFETY: a query to our own list.
    let header = unsafe { SendMessageW(list, LVM_GETHEADER, None, None) };
    (header.0 != 0).then_some(HWND(header.0 as _))
}

/// Draws the column titles in the mode's text colour; the header's dark style does not.
unsafe extern "system" fn list_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if msg == WM_NOTIFY && dark() {
        // SAFETY: WM_NOTIFY carries an NMHDR, and NM_CUSTOMDRAW's is an NMCUSTOMDRAW.
        unsafe {
            let hdr = &*(lp.0 as *const NMHDR);
            if hdr.code == NM_CUSTOMDRAW && Some(hdr.hwndFrom) == header_of(hwnd) {
                let cd = &*(lp.0 as *const NMCUSTOMDRAW);
                if cd.dwDrawStage == CDDS_PREPAINT {
                    return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
                }
                if cd.dwDrawStage == CDDS_ITEMPREPAINT {
                    SetTextColor(cd.hdc, colors().text);
                    return LRESULT(CDRF_DODEFAULT as isize);
                }
            }
        }
    }
    // SAFETY: everything else goes on to the list.
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn tick_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    if dark() && msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if dark() && msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: the paint cycle of our own control.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            paint_tick(hwnd, hdc, data as i32);
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    // SAFETY: everything else goes on to the button.
    let result = unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    let changes_face = matches!(
        msg,
        WM_SETFOCUS
            | WM_KILLFOCUS
            | WM_ENABLE
            | WM_SETTEXT
            | WM_UPDATEUISTATE
            | BM_SETCHECK
            | BM_SETSTATE
    );
    if dark() && changes_face {
        // SAFETY: invalidating our own control.
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
    result
}

fn paint_tick(hwnd: HWND, hdc: HDC, part: i32) {
    let mut rc = RECT::default();
    // SAFETY: drawing our own control into its paint DC; the theme handle is closed here.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        FillRect(hdc, &rc, page_brush());
        let enabled = IsWindowEnabled(hwnd).as_bool();
        let state = SendMessageW(hwnd, BM_GETSTATE, None, None).0;
        let ticked = SendMessageW(hwnd, BM_GETCHECK, None, None).0 == 1;
        // The theme's states: 1 to 4 clear, 5 to 8 ticked; normal, hot, pressed, disabled.
        let look = match (enabled, state & 4 != 0, state & 0x200 != 0) {
            (false, ..) => 3,
            (_, true, _) => 2,
            (_, _, true) => 1,
            _ => 0,
        };
        let state_id = look + if ticked { 5 } else { 1 };
        let theme = OpenThemeData(Some(hwnd), w!("Button"));
        let size =
            GetThemePartSize(theme, Some(hdc), part, state_id, None, TS_DRAW).unwrap_or_default();
        let top = (rc.bottom - size.cy) / 2;
        let tick = RECT {
            left: 0,
            top,
            right: size.cx,
            bottom: top + size.cy,
        };
        let _ = DrawThemeBackground(theme, hdc, part, state_id, &tick, None);
        let _ = CloseThemeData(theme);

        let mut label = [0u16; 128];
        let len = GetWindowTextW(hwnd, &mut label).max(0) as usize;
        let font = HFONT(SendMessageW(hwnd, WM_GETFONT, None, None).0 as _);
        let old = SelectObject(hdc, font.into());
        SetBkMode(hdc, TRANSPARENT);
        let c = colors();
        SetTextColor(hdc, if enabled { c.text } else { c.faint });
        let mut area = RECT {
            left: size.cx + size.cx / 3,
            ..rc
        };
        let flags = DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_NOPREFIX;
        DrawTextW(hdc, &mut label[..len], &mut area, flags);
        if GetFocus() == hwnd {
            let mut around = area;
            DrawTextW(hdc, &mut label[..len], &mut around, flags | DT_CALCRECT);
            let height = around.bottom - around.top;
            around.top = (rc.bottom - height) / 2;
            around.bottom = around.top + height;
            around.left -= 1;
            around.right += 1;
            let _ = DrawFocusRect(hdc, &around);
        }
        SelectObject(hdc, old);
    }
}
