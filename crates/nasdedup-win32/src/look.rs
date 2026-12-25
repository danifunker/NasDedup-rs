//! Two files beside each other, with a picture of each where Windows can make one: it knows photos,
//! films and the covers of songs. What the user presses goes back to the controller.
//!
//! A dialog of its own with a loop of its own, like the system's. The pictures are made after it
//! is on the screen, since a drive on the network may take a while.

use std::cell::{Cell, RefCell};

use nasdedup_controller::app::beside::{Look, Looked};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{dialogs, theme};

const CLASS: PCWSTR = w!("NasDedupLook");
const WM_APP_PICTURE: u32 = WM_APP + 2;

/// Buttons under a file, three to each, and those for both.
const ID_OPEN: i32 = 100;
const ID_SHOW: i32 = 200;
const ID_PICK: i32 = 300;
const ID_SAME: i32 = 400;
const ID_OTHER: i32 = 401;

struct State<'a> {
    window: Cell<HWND>,
    look: &'a Look,
    pictures: RefCell<Vec<Option<HBITMAP>>>,
    made: Cell<usize>,
    fonts: (HFONT, HFONT),
    buttons: RefCell<Vec<(HWND, i32)>>,
    answer: Cell<Option<Looked>>,
    open: Cell<bool>,
}

/// Show them until the user closes the window or says something.
pub fn show(owner: HWND, look: &Look, fonts: (HFONT, HFONT)) -> Option<Looked> {
    let state = State {
        window: Cell::new(HWND::default()),
        look,
        pictures: RefCell::new(vec![None; look.files.len()]),
        made: Cell::new(0),
        fonts,
        buttons: RefCell::default(),
        answer: Cell::new(None),
        open: Cell::new(true),
    };
    // SAFETY: the window is gone before `state` is: the loop below ends only then, and clears the
    // pointer first.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).ok()?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        // The second time it is there already.
        RegisterClassExW(&class);
        let mut around = RECT::default();
        let _ = GetWindowRect(owner, &mut around);
        let dpi = GetDpiForWindow(owner) as i32;
        let (w, h) = (1000 * dpi / 96, 640 * dpi / 96);
        let x = around.left + (around.right - around.left - w) / 2;
        let y = around.top + (around.bottom - around.top - h) / 2;
        let window = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            CLASS,
            &HSTRING::from(look.title.as_str()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            x.max(0),
            y.max(0),
            w,
            h,
            Some(owner),
            None,
            Some(instance),
            None,
        )
        .ok()?;
        state.window.set(window);
        SetWindowLongPtrW(window, GWLP_USERDATA, &state as *const State as _);
        theme::title_bar(window);
        state.make_buttons(instance);
        state.lay_out();
        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = UpdateWindow(window);
        if let Some((first, _)) = state.buttons.borrow().first() {
            let _ = SetFocus(Some(*first));
        }
        let _ = PostMessageW(Some(window), WM_APP_PICTURE, WPARAM(0), LPARAM(0));
        let mut msg = MSG::default();
        while state.open.get() {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                // The program ends; its own loop has to hear of it too.
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if !IsDialogMessageW(window, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        // Before it is gone, or another program comes to the front.
        let _ = EnableWindow(owner, true);
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        let _ = DestroyWindow(window);
        for picture in state.pictures.take().into_iter().flatten() {
            let _ = DeleteObject(picture.into());
        }
    }
    state.answer.get()
}

impl State<'_> {
    fn px(&self, n: i32) -> i32 {
        // SAFETY: a plain query.
        n * unsafe { GetDpiForWindow(self.window.get()) } as i32 / 96
    }

    fn make_buttons(&self, instance: HINSTANCE) {
        let add = |label: &str, id: i32| {
            let label = HSTRING::from(label);
            let style = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_CHILD | WS_VISIBLE | WS_TABSTOP;
            // SAFETY: a child of our own window; the id goes where a menu would.
            let made = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    &label,
                    style,
                    0,
                    0,
                    0,
                    0,
                    Some(self.window.get()),
                    Some(HMENU(id as isize as _)),
                    Some(instance),
                    None,
                )
            };
            if let Ok(hwnd) = made {
                let font = WPARAM(self.fonts.0 .0 as usize);
                // SAFETY: our own control, and a font that outlives it.
                unsafe { SendMessageW(hwnd, WM_SETFONT, Some(font), Some(LPARAM(1))) };
                theme::button(hwnd);
                self.buttons.borrow_mut().push((hwnd, id));
            }
        };
        for (i, f) in self.look.files.iter().enumerate() {
            let i = i as i32;
            if f.open.is_some() {
                add(f.verb, ID_OPEN + i);
            }
            if f.reveal.is_some() {
                add("Show in folder", ID_SHOW + i);
            }
            if f.can_pick {
                add("Put on cleanup list", ID_PICK + i);
            }
        }
        if self.look.question {
            add("The same", ID_SAME);
            add("Not the same", ID_OTHER);
        }
    }

    fn columns(&self) -> Vec<RECT> {
        let mut all = RECT::default();
        // SAFETY: a plain query.
        let _ = unsafe { GetClientRect(self.window.get(), &mut all) };
        let (gap, n) = (self.px(20), self.look.files.len().max(1) as i32);
        let wide = (all.right - gap * (n + 1)) / n;
        let column = |i: i32| RECT {
            left: gap + i * (wide + gap),
            top: gap,
            right: gap + i * (wide + gap) + wide,
            bottom: all.bottom - gap,
        };
        (0..n).map(column).collect()
    }

    /// Where the text under a picture begins.
    fn under(&self, c: &RECT) -> i32 {
        let left = c.bottom - c.top - self.px(270);
        c.top + left.max(self.px(80))
    }

    fn lay_out(&self) {
        let columns = self.columns();
        let mut used = vec![0; columns.len()];
        let mut both = self.px(20);
        for (hwnd, id) in self.buttons.borrow().iter() {
            let (w, h) = (self.px(150), self.px(30));
            let (x, y) = if *id >= ID_SAME {
                let at = both;
                both += w + self.px(8);
                (at, columns[0].bottom - h)
            } else {
                let i = (*id % 100) as usize;
                let at = columns[i].left + used[i];
                used[i] += w + self.px(8);
                let row = if self.look.question { self.px(42) } else { 0 };
                (at, columns[i].bottom - h - row)
            };
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            // SAFETY: moving our own control.
            let _ = unsafe { SetWindowPos(*hwnd, None, x, y, w, h, flags) };
        }
        // SAFETY: repainting our own window.
        let _ = unsafe { InvalidateRect(Some(self.window.get()), None, true) };
    }

    /// The next picture, one at a time so that the window stays alive between them.
    fn make_picture(&self) {
        let i = self.made.get();
        let Some(f) = self.look.files.get(i) else {
            return;
        };
        self.made.set(i + 1);
        if let Some(path) = &f.reveal {
            let side = self.px(480);
            let size = SIZE { cx: side, cy: side };
            // SAFETY: COM is initialised on this thread; the bitmap is ours from here.
            let made = unsafe {
                let path = HSTRING::from(path.as_path());
                let item: windows::core::Result<IShellItemImageFactory> =
                    SHCreateItemFromParsingName(&path, None);
                item.and_then(|i| i.GetImage(size, SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK))
            };
            self.pictures.borrow_mut()[i] = made.ok();
        }
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(self.window.get()), None, false);
            let next = (Some(self.window.get()), WM_APP_PICTURE);
            let _ = PostMessageW(next.0, next.1, WPARAM(0), LPARAM(0));
        }
    }

    fn paint(&self) {
        let window = self.window.get();
        let mut ps = PAINTSTRUCT::default();
        let c = theme::colors();
        // SAFETY: painting our own window between Begin and EndPaint, with objects that are ours.
        unsafe {
            let hdc = BeginPaint(window, &mut ps);
            FillRect(hdc, &ps.rcPaint, theme::page_brush());
            SetBkMode(hdc, TRANSPARENT);
            for (i, (at, f)) in self.columns().iter().zip(&self.look.files).enumerate() {
                let under = self.under(at);
                let frame = RECT {
                    bottom: under - self.px(12),
                    ..*at
                };
                match (self.pictures.borrow()[i], self.made.get() > i) {
                    (Some(picture), _) => draw_picture(hdc, picture, &frame),
                    (None, made) => {
                        let why = if made { "No preview" } else { "Loading..." };
                        SetTextColor(hdc, c.faint);
                        SelectObject(hdc, self.fonts.0.into());
                        text(hdc, why, frame, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    }
                }
                let line = |n: i32, lines: i32| RECT {
                    top: under + self.px(n),
                    bottom: under + self.px(n + 20 * lines),
                    ..*at
                };
                SetTextColor(hdc, c.text);
                SelectObject(hdc, self.fonts.1.into());
                let name = match f.best {
                    true => format!("{} (best)", f.name),
                    false => f.name.clone(),
                };
                let one = DT_SINGLELINE | DT_END_ELLIPSIS;
                text(
                    hdc,
                    &name,
                    RECT {
                        bottom: under + self.px(30),
                        ..line(0, 1)
                    },
                    one,
                );
                SelectObject(hdc, self.fonts.0.into());
                let mut y = 34;
                for (what, value) in f.facts.iter().take(6) {
                    let row = line(y, 1);
                    SetTextColor(hdc, c.faint);
                    text(hdc, what, row, one);
                    SetTextColor(hdc, c.text);
                    let right = RECT {
                        left: row.left + self.px(90),
                        ..row
                    };
                    text(hdc, value, right, one);
                    y += 20;
                }
                SetTextColor(hdc, c.faint);
                text(
                    hdc,
                    &f.shown,
                    line(y + 4, 2),
                    DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS,
                );
            }
            let _ = EndPaint(window, &ps);
        }
    }

    fn pressed(&self, id: i32) {
        let i = (id % 100) as usize;
        let file = self.look.files.get(i);
        let done = match id {
            ID_SAME => Looked::Same,
            ID_OTHER => Looked::Different,
            _ if id >= ID_PICK => Looked::Pick(i),
            _ => {
                let Some(f) = file else { return };
                match (id >= ID_SHOW, &f.open, &f.reveal) {
                    (true, _, Some(path)) => dialogs::reveal(path),
                    (false, Some(path), _) => dialogs::open_file(path),
                    _ => {}
                }
                return;
            }
        };
        self.answer.set(Some(done));
        self.open.set(false);
    }
}

/// Safe for any strings; the rectangle clips.
unsafe fn text(hdc: HDC, what: &str, mut at: RECT, how: DRAW_TEXT_FORMAT) {
    let mut wide: Vec<u16> = what.encode_utf16().collect();
    if !wide.is_empty() {
        // SAFETY: the buffer is as long as it says.
        unsafe { DrawTextW(hdc, &mut wide, &mut at, how | DT_NOPREFIX) };
    }
}

/// As large as fits, in the middle.
unsafe fn draw_picture(hdc: HDC, picture: HBITMAP, at: &RECT) {
    // SAFETY: a bitmap of ours, in a memory context made and freed here.
    unsafe {
        let mut b = BITMAP::default();
        let size = std::mem::size_of::<BITMAP>() as i32;
        if GetObjectW(picture.into(), size, Some(&mut b as *mut BITMAP as _)) == 0 {
            return;
        }
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        if w <= 0 || h <= 0 || b.bmWidth <= 0 || b.bmHeight <= 0 {
            return;
        }
        let fits = (w as f64 / b.bmWidth as f64).min(h as f64 / b.bmHeight as f64);
        let to = |n: i32| (n as f64 * fits) as i32;
        let (tw, th) = (to(b.bmWidth), to(b.bmHeight));
        let memory = CreateCompatibleDC(Some(hdc));
        let old = SelectObject(memory, picture.into());
        SetStretchBltMode(hdc, HALFTONE);
        let (x, y) = (at.left + (w - tw) / 2, at.top + (h - th) / 2);
        let _ = StretchBlt(
            hdc,
            x,
            y,
            tw,
            th,
            Some(memory),
            0,
            0,
            b.bmWidth,
            b.bmHeight,
            SRCCOPY,
        );
        SelectObject(memory, old);
        let _ = DeleteDC(memory);
    }
}

extern "system" fn window_proc(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the pointer is of `show`, which clears it before its state goes.
    let state = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const State).as_ref() };
    if let Some(state) = state {
        match msg {
            WM_PAINT => {
                state.paint();
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_SIZE => state.lay_out(),
            WM_GETMINMAXINFO => {
                // SAFETY: the message carries a MINMAXINFO to fill in.
                let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                // Everything it says about two files, and three buttons under each.
                let least = (state.px(1000), state.px(440));
                (info.ptMinTrackSize.x, info.ptMinTrackSize.y) = least;
                return LRESULT(0);
            }
            WM_APP_PICTURE => state.make_picture(),
            WM_CLOSE => {
                state.open.set(false);
                return LRESULT(0);
            }
            // Escape, which a dialog's loop turns into this.
            WM_COMMAND if wp.0 & 0xFFFF == IDCANCEL.0 as usize => state.open.set(false),
            WM_COMMAND if wp.0 >> 16 == BN_CLICKED as usize => {
                state.pressed((wp.0 & 0xFFFF) as i32);
            }
            WM_CTLCOLORBTN => return LRESULT(theme::page_brush().0 as isize),
            _ => {}
        }
    }
    // SAFETY: the default for all else.
    unsafe { DefWindowProcW(window, msg, wp, lp) }
}
