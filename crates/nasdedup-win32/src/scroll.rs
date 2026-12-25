//! The part of a simple screen that scrolls: a window of its own for the lines, so that they are cut
//! off at its edges and the title above and the buttons below stay where they are.
//!
//! What its controls have to say goes on to the main window. Positions are in pixels from the
//! top of the first line; `at` is the one at the upper edge.

use std::cell::Cell;

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, UpdateWindow};
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_END, VK_HOME, VK_NEXT, VK_PRIOR,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Scroll {
    pub pane: HWND,
    at: Cell<i32>,
    all: Cell<i32>,
    room: Cell<i32>,
    /// What a slow wheel turned and is not a pixel yet.
    turned: Cell<i32>,
}

/// The nearest place that shows no empty space below the last line.
fn clamped(at: i32, all: i32, room: i32) -> i32 {
    at.min(all - room).max(0)
}

/// Where to scroll so that `top` to `bottom` is seen, moving no more than needed.
fn into_view(at: i32, room: i32, top: i32, bottom: i32) -> i32 {
    at.max(bottom - room).min(top)
}

impl Scroll {
    /// `answer` is the window procedure, which passes on what is not its own to [`forward`].
    pub fn new(parent: HWND, instance: HINSTANCE, answer: WNDPROC) -> windows::core::Result<Self> {
        let class = w!("NasDedupLines");
        // SAFETY: a class of our own, and a child of our own window.
        let pane = unsafe {
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: answer,
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&class);
            CreateWindowExW(
                // The Tab key finds what is inside.
                WS_EX_CONTROLPARENT,
                class.lpszClassName,
                None,
                WS_CHILD | WS_CLIPCHILDREN | WS_VSCROLL,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                Some(instance),
                None,
            )?
        };
        Ok(Scroll {
            pane,
            at: Cell::new(0),
            all: Cell::new(0),
            room: Cell::new(0),
            turned: Cell::new(0),
        })
    }

    pub fn at(&self) -> i32 {
        self.at.get()
    }

    /// Another screen begins at its top. The lines have to be placed after this.
    pub fn reset(&self) {
        self.at.set(0);
    }

    pub fn needed(&self) -> bool {
        self.all.get() > self.room.get()
    }

    /// The lines are `all` high and `room` of it is seen. They have to be placed after this.
    pub fn fit(&self, all: i32, room: i32) {
        self.all.set(all);
        self.room.set(room);
        self.at.set(clamped(self.at.get(), all, room));
        let info = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: (all - 1).max(0),
            nPage: room.max(0) as u32,
            nPos: self.at.get(),
            nTrackPos: 0,
        };
        // SAFETY: the scroll bar of our own window, which is hidden when all of it is seen.
        unsafe { SetScrollInfo(self.pane, SB_VERT, &info, true) };
    }

    /// Move the lines, with all that is in them.
    pub fn to(&self, at: i32) {
        let before = self.at.get();
        let at = clamped(at, self.all.get(), self.room.get());
        if at == before {
            return;
        }
        self.at.set(at);
        self.fit(self.all.get(), self.room.get());
        let how = SW_SCROLLCHILDREN | SW_INVALIDATE | SW_ERASE;
        // SAFETY: our own window and its children.
        unsafe {
            ScrollWindowEx(self.pane, 0, before - at, None, None, None, None, how);
            let _ = UpdateWindow(self.pane);
        }
    }

    pub fn to_end(&self) {
        self.to(self.all.get());
    }

    /// The scroll bar was used. `row` is the step of its arrows.
    pub fn bar(&self, wp: WPARAM, row: i32) {
        let (at, page) = (self.at.get(), (self.room.get() - row).max(row));
        self.to(match SCROLLBAR_COMMAND((wp.0 & 0xFFFF) as i32) {
            SB_LINEUP => at - row,
            SB_LINEDOWN => at + row,
            SB_PAGEUP => at - page,
            SB_PAGEDOWN => at + page,
            SB_TOP => 0,
            SB_BOTTOM => self.all.get(),
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                let mut info = SCROLLINFO {
                    cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                // SAFETY: a query, since the message has room for 16 bits only.
                let _ = unsafe { GetScrollInfo(self.pane, SB_VERT, &mut info) };
                info.nTrackPos
            }
            _ => at,
        });
    }

    /// The mouse wheel, as far as the user has set it to go.
    pub fn wheel(&self, wp: WPARAM, row: i32) {
        let mut lines = 3u32;
        let to = Some(&mut lines as *mut u32 as *mut _);
        // SAFETY: a query into a local of the size it has.
        let _ =
            unsafe { SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, to, Default::default()) };
        // u32::MAX stands for a page.
        let step = (lines.min(1000) as i32).saturating_mul(row);
        let step = step.min(self.room.get().max(0));
        let turned = self.turned.get() + (wp.0 >> 16) as u16 as i16 as i32 * step;
        self.turned.set(turned % WHEEL_DELTA as i32);
        self.to(self.at.get() - turned / WHEEL_DELTA as i32);
    }

    /// A key that scrolls. False when it is another, or there is nothing to scroll.
    pub fn key(&self, code: u16, row: i32) -> bool {
        let command = match VIRTUAL_KEY(code) {
            VK_PRIOR => SB_PAGEUP,
            VK_NEXT => SB_PAGEDOWN,
            VK_HOME => SB_TOP,
            VK_END => SB_BOTTOM,
            _ => return false,
        };
        if self.needed() {
            self.bar(WPARAM(command.0 as usize), row);
        }
        self.needed()
    }

    /// Bring a control in it into view, with `around` above and below.
    pub fn show(&self, control: HWND, around: i32) {
        let mut rc = RECT::default();
        let mut top = POINT::default();
        // SAFETY: plain queries.
        unsafe {
            if !IsChild(self.pane, control).as_bool() {
                return;
            }
            let _ = GetWindowRect(control, &mut rc);
            top.y = rc.top;
            let _ = ScreenToClient(self.pane, &mut top);
        }
        let from = top.y + self.at.get();
        let to = from + rc.bottom - rc.top;
        let (from, to) = (from - around, to + around);
        self.to(into_view(self.at.get(), self.room.get(), from, to));
    }

    pub fn redraw(&self) {
        // SAFETY: repainting our own window.
        let _ = unsafe { InvalidateRect(Some(self.pane), None, false) };
    }
}

/// What the lines' controls tell their parent is for the main window.
pub fn forward(pane: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: passing on a message as it came.
    unsafe {
        match msg {
            WM_COMMAND | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT => {
                let main = GetParent(pane).unwrap_or_default();
                SendMessageW(main, msg, Some(wp), Some(lp))
            }
            WM_ERASEBKGND => LRESULT(1),
            _ => DefWindowProcW(pane, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Milestone 7: a screen with more lines than fit can be scrolled to its last one.
    #[test]
    fn a_long_screen_scrolls_to_its_end_and_no_further() {
        assert_eq!(clamped(500, 1000, 300), 500);
        assert_eq!(clamped(5000, 1000, 300), 700);
        assert_eq!(clamped(-20, 1000, 300), 0);
        // All of it is seen.
        assert_eq!(clamped(50, 200, 300), 0);
    }

    // Milestone 7: the keyboard is never on something that is out of sight.
    #[test]
    fn what_has_the_keyboard_is_brought_into_view() {
        assert_eq!(into_view(0, 300, 400, 450), 150);
        assert_eq!(into_view(400, 300, 100, 150), 100);
        assert_eq!(into_view(100, 300, 150, 200), 100);
    }
}
