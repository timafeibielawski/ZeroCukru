//! A notification-area (tray) icon, so closing the window can keep the app
//! running: calls, downloads and messages carry on, and a click on the icon
//! brings the window back. Windows only; elsewhere [`Tray::new`] fails and
//! closing quits as before.
//!
//! The icon lives on its own thread with a hidden window that receives its
//! clicks. Showing and hiding the app's window go straight through Win32,
//! because a hidden window gets no frames to act on messages itself.

/// The app's main window, as a plain number so it can cross threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowId(pub isize);

#[cfg(windows)]
mod imp {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, GetWindowRgnBox,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, SetWindowRgn,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_LARGE_ICON, NIIF_RESPECT_QUIET_TIME,
        NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    use super::WindowId;

    const CALLBACK: u32 = WM_APP + 1;
    /// From our own `Drop`: remove the icon and stop. A plain WM_CLOSE comes
    /// from outside (an installer closing running copies) and means quit.
    const STOP: u32 = WM_APP + 2;
    /// From a second copy started by hand: bring this one's window up.
    const SHOW: u32 = WM_APP + 3;
    const MENU_OPEN: usize = 1;
    const MENU_QUIT: usize = 2;
    const CLASS: &str = "ZeroCukruTray";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn copy_into(dst: &mut [u16], s: &str) {
        let room = dst.len() - 1;
        for (d, c) in dst
            .iter_mut()
            .zip(s.encode_utf16().take(room).chain(Some(0)))
        {
            *d = c;
        }
    }

    /// Everything the hidden window's procedure needs, per tray thread.
    struct State {
        click: Arc<Click>,
        app: HWND,
        tip: String,
        quitting: Arc<AtomicBool>,
        taskbar_created: u32,
    }

    /// What a click on a note should open, shared with the `Tray` handle.
    #[derive(Default)]
    pub struct Click {
        target: std::sync::Mutex<Option<String>>,
        clicked: AtomicBool,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    fn icon_data(hwnd: HWND, tip: &str) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: CALLBACK,
            ..Default::default()
        };
        // SAFETY: plain Win32 lookups; resource 1 is the app's own icon
        // (app/build.rs links it), with the stock icon as a fallback.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let cx = GetSystemMetrics(SM_CXSMICON);
            let icon = LoadImageW(module, 1 as _, IMAGE_ICON, cx, cx, LR_DEFAULTCOLOR);
            d.hIcon = if icon.is_null() {
                LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
            } else {
                icon as HICON
            };
        }
        copy_into(&mut d.szTip, tip);
        d
    }

    /// Gives the window the exe's own icon at the big and small sizes the
    /// taskbar and title bar want, so they stay crisp at any DPI.
    pub fn set_window_icons(app: WindowId) {
        // SAFETY: loads the app's icon resource (linked by app/build.rs) and
        // hands it to the window, which keeps using it.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            for (kind, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
                let cx = GetSystemMetrics(metric);
                let icon = LoadImageW(
                    module,
                    1 as _,
                    IMAGE_ICON,
                    cx,
                    cx,
                    LR_DEFAULTCOLOR | LR_SHARED,
                );
                if !icon.is_null() {
                    SendMessageW(app.0 as HWND, WM_SETICON, kind as usize, icon as LPARAM);
                }
            }
        }
    }

    /// Brings the app's window back and to the front.
    pub fn show(app: WindowId) {
        let hwnd = app.0 as HWND;
        // SAFETY: Win32 calls on a window handle; harmless if it is gone.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }

    /// Lets the process `pid`, just started by us, come to the front.
    pub fn let_front(pid: u32) {
        // SAFETY: takes any number; fails harmlessly.
        unsafe { AllowSetForegroundWindow(pid) };
    }

    /// Whether the window is on screen or minimised, not hidden in the tray.
    pub fn shown(app: WindowId) -> bool {
        // SAFETY: only asks about a window handle.
        unsafe { IsWindowVisible(app.0 as HWND) != 0 }
    }

    /// Puts the window in the middle of the main screen without showing it.
    pub fn centre(app: WindowId) {
        let hwnd = app.0 as HWND;
        // SAFETY: Win32 calls on our own window, with valid out pointers.
        unsafe {
            let (mut r, mut area) = (RECT::default(), RECT::default());
            GetWindowRect(hwnd, &mut r);
            SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0);
            let x = area.left + ((area.right - area.left) - (r.right - r.left)) / 2;
            let y = area.top + ((area.bottom - area.top) - (r.bottom - r.top)) / 2;
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x.max(area.left),
                y.max(area.top),
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Makes the window no bigger than the free part of its screen, and puts
    /// it inside: a laptop at 125% or more has less than it opens with.
    pub fn fit(app: WindowId) {
        let hwnd = app.0 as HWND;
        // SAFETY: Win32 calls on our own window, with valid out pointers.
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(hwnd, &mut r);
            let mut screen = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut screen) == 0 {
                return;
            }
            let (x, y, w, h) = inside(
                (r.left, r.top, r.right - r.left, r.bottom - r.top),
                (
                    screen.rcWork.left,
                    screen.rcWork.top,
                    screen.rcWork.right - screen.rcWork.left,
                    screen.rcWork.bottom - screen.rcWork.top,
                ),
            );
            if (x, y, w, h) == (r.left, r.top, r.right - r.left, r.bottom - r.top) {
                return;
            }
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Width and height of the free part of the window's screen, in pixels.
    pub fn room(app: WindowId) -> Option<(i32, i32)> {
        let mut screen = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: Win32 calls on our own window, with valid out pointers.
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(app.0 as HWND, &mut r);
            let monitor = MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST);
            if GetMonitorInfoW(monitor, &mut screen) == 0 {
                return None;
            }
        }
        let free = screen.rcWork;
        Some((free.right - free.left, free.bottom - free.top))
    }

    /// Left, top, width and height of `r` cut down to `area` and moved in.
    pub(super) fn inside(
        r: (i32, i32, i32, i32),
        area: (i32, i32, i32, i32),
    ) -> (i32, i32, i32, i32) {
        let (w, h) = (r.2.min(area.2), r.3.min(area.3));
        let x = r.0.min(area.0 + area.2 - w).max(area.0);
        let y = r.1.min(area.1 + area.3 - h).max(area.1);
        (x, y, w, h)
    }

    /// Cuts the window to a pill, fully round at its narrow ends, without
    /// the white line Windows keeps above a window with no frame. True if
    /// it already was.
    pub fn round(app: WindowId) -> bool {
        let hwnd = app.0 as HWND;
        // SAFETY: Win32 calls on our own window with valid out pointers. The
        // window owns the region once it took it.
        unsafe {
            let (mut r, mut now) = (RECT::default(), RECT::default());
            GetWindowRect(hwnd, &mut r);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            GetWindowRgnBox(hwnd, &mut now);
            let mut inside = POINT { x: 0, y: 0 };
            ClientToScreen(hwnd, &mut inside);
            let top = (inside.y - r.top).max(0);
            if (now.left, now.top, now.right, now.bottom) == (0, top, w, h) {
                return true;
            }
            let d = w.min(h - top);
            // Its right and bottom edges aren't part of a region.
            let region = CreateRoundRectRgn(0, top, w + 1, h + 1, d, d);
            if !region.is_null() && SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region);
            }
            false
        }
    }

    /// The window's top left corner on the desktop.
    pub fn position(app: WindowId) -> (i32, i32) {
        let mut r = RECT::default();
        // SAFETY: a valid out pointer.
        unsafe { GetWindowRect(app.0 as HWND, &mut r) };
        (r.left, r.top)
    }

    /// Puts a small window at `at`, or else beside the window `by` (to its
    /// right, or its left without room there). Always whole on a screen.
    pub fn place(app: WindowId, by: Option<WindowId>, at: Option<(i32, i32)>) {
        const GAP: i32 = 12;
        let hwnd = app.0 as HWND;
        // SAFETY: Win32 calls on our own windows with valid out pointers.
        unsafe {
            let (mut me, mut near) = (RECT::default(), RECT::default());
            GetWindowRect(hwnd, &mut me);
            let (w, h) = (me.right - me.left, me.bottom - me.top);
            if let Some(by) = by {
                GetWindowRect(by.0 as HWND, &mut near);
            }
            if let Some((x, y)) = at {
                near = RECT {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                };
            }
            let mut screen = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(
                MonitorFromRect(&near, MONITOR_DEFAULTTONEAREST),
                &mut screen,
            );
            let area = screen.rcWork;
            let (x, y) = match at {
                Some(at) => at,
                None if near.right + GAP + w <= area.right => (near.right + GAP, near.bottom - h),
                None => (near.left - GAP - w, near.bottom - h),
            };
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x.min(area.right - w).max(area.left),
                y.min(area.bottom - h).max(area.top),
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Asks the copy that is already running to show its window. False if
    /// none has a tray icon.
    pub fn show_running() -> bool {
        let class = wide(CLASS);
        // SAFETY: finds the other copy's tray window and posts to it. We were
        // just started by the user, so we may pass on the right to come to
        // the front.
        unsafe {
            let w = FindWindowW(class.as_ptr(), std::ptr::null());
            if w.is_null() {
                return false;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(w, &mut pid);
            AllowSetForegroundWindow(pid);
            PostMessageW(w, SHOW, 0, 0) != 0
        }
    }

    /// Takes the app's window off the screen and the taskbar.
    pub fn hide(app: WindowId) {
        // SAFETY: as above.
        unsafe {
            ShowWindow(app.0 as HWND, SW_HIDE);
        }
    }

    /// The visible top-level window titled `title` that this thread made:
    /// the app's own, even with several copies running.
    pub fn own_window(title: &str) -> Option<WindowId> {
        struct Search {
            title: Vec<u16>,
            found: HWND,
        }
        unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> windows_sys::core::BOOL {
            // SAFETY: `l` is the Search below, alive for the whole call.
            let s = unsafe { &mut *(l as *mut Search) };
            let mut buf = [0u16; 128];
            // SAFETY: the buffer is as long as we say.
            let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if n > 0 && buf[..n as usize] == s.title[..] {
                s.found = hwnd;
                return 0;
            }
            1
        }
        let mut s = Search {
            title: title.encode_utf16().collect(),
            found: std::ptr::null_mut(),
        };
        // SAFETY: the callback only reads window titles into `s`.
        unsafe {
            EnumThreadWindows(
                GetCurrentThreadId(),
                Some(each),
                &mut s as *mut Search as LPARAM,
            );
        }
        (!s.found.is_null()).then_some(WindowId(s.found as isize))
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let mut handled = None;
        STATE.with(|st| {
            let st = st.borrow();
            let Some(st) = st.as_ref() else { return };
            let quit = || {
                st.quitting.store(true, Ordering::SeqCst);
                // Shown first so the app surely handles the close.
                show(WindowId(st.app as isize));
                // SAFETY: posting to a window handle is harmless.
                unsafe { PostMessageW(st.app, WM_CLOSE, 0, 0) };
            };
            if msg == st.taskbar_created {
                // Explorer restarted: put the icon back.
                let d = icon_data(hwnd, &st.tip);
                // SAFETY: `d` is a valid, fully initialised structure.
                unsafe { Shell_NotifyIconW(NIM_ADD, &d) };
                handled = Some(0);
            } else if msg == CALLBACK {
                let app = WindowId(st.app as isize);
                match l as u32 & 0xffff {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => show(app),
                    // A click on a note: bring the window back and say where.
                    NIN_BALLOONUSERCLICK => {
                        show(app);
                        st.click.clicked.store(true, Ordering::SeqCst);
                    }
                    // "Open" is handled inside the menu; Quit is ours.
                    WM_RBUTTONUP | WM_CONTEXTMENU if menu(hwnd) == MENU_QUIT => quit(),
                    _ => {}
                }
                handled = Some(0);
            } else if msg == SHOW {
                show(WindowId(st.app as isize));
                handled = Some(0);
            } else if msg == WM_CLOSE {
                // The app's Drop then sends STOP, which removes the icon.
                quit();
                handled = Some(0);
            } else if msg == STOP {
                let d = icon_data(hwnd, "");
                // SAFETY: removes our own icon, then ends this thread's loop.
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &d);
                    DestroyWindow(hwnd);
                    PostQuitMessage(0);
                }
                handled = Some(0);
            }
        });
        // SAFETY: default handling for everything else.
        handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, w, l) })
    }

    /// The right-click menu; returns the picked item (0: none).
    fn menu(hwnd: HWND) -> usize {
        let open = wide("Open ZeroCukru");
        let quit = wide("Quit");
        // SAFETY: a short-lived popup menu owned by this thread.
        unsafe {
            let m = CreatePopupMenu();
            AppendMenuW(m, MF_STRING, MENU_OPEN, open.as_ptr());
            AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
            AppendMenuW(m, MF_STRING, MENU_QUIT, quit.as_ptr());
            SetMenuDefaultItem(m, MENU_OPEN as u32, 0);
            let mut p = POINT { x: 0, y: 0 };
            GetCursorPos(&mut p);
            // Without this the menu would not close when clicking elsewhere.
            SetForegroundWindow(hwnd);
            let picked = TrackPopupMenu(
                m,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                p.x,
                p.y,
                0,
                hwnd,
                std::ptr::null(),
            );
            DestroyMenu(m);
            if picked as usize == MENU_OPEN {
                STATE.with(|st| {
                    if let Some(st) = st.borrow().as_ref() {
                        show(WindowId(st.app as isize));
                    }
                });
            }
            picked as usize
        }
    }

    pub struct Tray {
        hwnd: Arc<std::sync::Mutex<isize>>,
        thread: Option<JoinHandle<()>>,
        quitting: Arc<AtomicBool>,
        click: Arc<Click>,
    }

    impl Tray {
        pub fn new(app: WindowId, tip: &str) -> Result<Tray, String> {
            let quitting = Arc::new(AtomicBool::new(false));
            let click = Arc::new(Click::default());
            let hwnd = Arc::new(std::sync::Mutex::new(0isize));
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let thread = {
                let quitting = quitting.clone();
                let click = click.clone();
                let hwnd = hwnd.clone();
                let tip = tip.to_string();
                std::thread::Builder::new()
                    .name("zc-tray".into())
                    .spawn(move || {
                        let class = wide(CLASS);
                        let created = wide("TaskbarCreated");
                        // SAFETY: registers a window class and makes a
                        // hidden window owned by this thread, then pumps
                        // its messages until WM_CLOSE.
                        unsafe {
                            let module = GetModuleHandleW(std::ptr::null());
                            let wc = WNDCLASSW {
                                lpfnWndProc: Some(proc),
                                hInstance: module,
                                lpszClassName: class.as_ptr(),
                                ..std::mem::zeroed()
                            };
                            RegisterClassW(&wc);
                            let w = CreateWindowExW(
                                0,
                                class.as_ptr(),
                                class.as_ptr(),
                                WS_OVERLAPPED,
                                0,
                                0,
                                0,
                                0,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                module,
                                std::ptr::null(),
                            );
                            if w.is_null() {
                                let _ = ready_tx
                                    .send(Err("could not make the tray window".to_string()));
                                return;
                            }
                            STATE.with(|st| {
                                *st.borrow_mut() = Some(State {
                                    click,
                                    app: app.0 as HWND,
                                    tip: tip.clone(),
                                    quitting,
                                    taskbar_created: RegisterWindowMessageW(created.as_ptr()),
                                })
                            });
                            let d = icon_data(w, &tip);
                            if Shell_NotifyIconW(NIM_ADD, &d) == 0 {
                                DestroyWindow(w);
                                let _ =
                                    ready_tx.send(Err("Windows refused the tray icon".to_string()));
                                return;
                            }
                            *hwnd
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = w as isize;
                            let _ = ready_tx.send(Ok(()));
                            let mut msg = std::mem::zeroed::<MSG>();
                            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                                TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?
            };
            ready_rx
                .recv()
                .map_err(|_| "tray thread died".to_string())??;
            Ok(Tray {
                hwnd,
                thread: Some(thread),
                quitting,
                click,
            })
        }

        /// Whether Quit was picked from the icon's menu.
        pub fn quitting(&self) -> bool {
            self.quitting.load(Ordering::SeqCst)
        }

        /// A note by the icon, such as "still running here".
        pub fn notify(&self, title: &str, text: &str) {
            self.notify_for(title, text, None);
        }

        /// Takes the target of a note that was clicked since last asked.
        /// `Some(None)`: a note without a target was clicked.
        pub fn take_click(&self) -> Option<Option<String>> {
            self.click.clicked.swap(false, Ordering::SeqCst).then(|| {
                self.click
                    .target
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
        }

        /// A native notification (Windows shows an icon note as a toast),
        /// with the app's can on it. `target` comes back from `take_click`.
        /// Focus Assist and Do Not Disturb are respected.
        pub fn notify_for(&self, title: &str, text: &str, target: Option<&str>) {
            *self
                .click
                .target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = target.map(str::to_string);
            let w = *self
                .hwnd
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) as HWND;
            let mut d = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: w,
                uID: 1,
                uFlags: NIF_INFO,
                dwInfoFlags: NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME,
                ..Default::default()
            };
            // SAFETY: loads the app's own icon (resource 1), as for the tray.
            unsafe {
                let module = GetModuleHandleW(std::ptr::null());
                let cx = GetSystemMetrics(SM_CXICON);
                // Shared: Windows owns it, so nothing leaks per note.
                let icon = LoadImageW(
                    module,
                    1 as _,
                    IMAGE_ICON,
                    cx,
                    cx,
                    LR_DEFAULTCOLOR | LR_SHARED,
                );
                if !icon.is_null() {
                    d.hBalloonIcon = icon as HICON;
                }
            }
            copy_into(&mut d.szInfoTitle, title);
            copy_into(&mut d.szInfo, text);
            // SAFETY: modifies our own icon with a valid structure.
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            let w = *self
                .hwnd
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) as HWND;
            // SAFETY: asks the tray thread to remove the icon and stop.
            unsafe { PostMessageW(w, STOP, 0, 0) };
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::WindowId;

    pub fn show(_: WindowId) {}
    pub fn hide(_: WindowId) {}
    pub fn let_front(_: u32) {}
    pub fn shown(_: WindowId) -> bool {
        true
    }
    pub fn centre(_: WindowId) {}
    pub fn fit(_: WindowId) {}
    pub fn room(_: WindowId) -> Option<(i32, i32)> {
        None
    }
    pub fn show_running() -> bool {
        false
    }
    pub fn own_window(_: &str) -> Option<WindowId> {
        None
    }
    pub fn set_window_icons(_: WindowId) {}
    pub fn round(_: WindowId) -> bool {
        false
    }
    pub fn position(_: WindowId) -> (i32, i32) {
        (0, 0)
    }
    pub fn place(_: WindowId, _: Option<WindowId>, _: Option<(i32, i32)>) {}

    pub struct Tray;

    impl Tray {
        pub fn new(_: WindowId, _: &str) -> Result<Tray, String> {
            Err("the tray is only built for Windows".into())
        }
        pub fn quitting(&self) -> bool {
            false
        }
        pub fn notify(&self, _: &str, _: &str) {}
        pub fn notify_for(&self, _: &str, _: &str, _: Option<&str>) {}
        pub fn take_click(&self) -> Option<Option<String>> {
            None
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn a_window_is_made_to_fit_its_screen() {
    // A 1080p laptop at 125%, taskbar at the bottom.
    let area = (0, 0, 1920, 1020);
    assert_eq!(
        imp::inside((300, 100, 1241, 1248), area),
        (300, 0, 1241, 1020)
    );
    // One that fits stays where it is.
    assert_eq!(imp::inside((300, 10, 993, 998), area), (300, 10, 993, 998));
    // On a second screen to the left.
    let left = (-1280, 0, 1280, 672);
    assert_eq!(imp::inside((-200, 0, 993, 998), left), (-993, 0, 993, 672));
}

pub use imp::{
    Tray, centre, fit, hide, let_front, own_window, place, position, room, round, set_window_icons,
    show, show_running, shown,
};
