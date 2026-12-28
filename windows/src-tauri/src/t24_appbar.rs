// T24 fork — reserves a transparent top screen strip on Windows 11 using the
// official Shell AppBar API (`SHAppBarMessage` with `ABE_TOP`).
//
// Maximized windows and desktop icons automatically move below the strip while
// the desktop wallpaper remains visible behind the reduced notch. When the
// island expands into full mode, it floats above maximized windows just like
// the macOS notch without changing the reserved strip height (so windows never
// jump on hover or open). Closing Coucou, turning the setting off, or hiding
// the island calls `ABM_REMOVE` immediately so Windows restores the default
// work area; Windows also removes the AppBar automatically if the process dies.
//
// Kept out of upstream files so syncs merge cleanly: only small hooks in
// lib.rs, island.rs, settings.rs, core/state.ts, and settings/main.ts touch it.

use tauri::Monitor;
#[cfg(not(windows))]
use tauri::AppHandle;

/// Logical height of the reserved top strip in CSS/logical pixels.
/// Matches `NOTCH_H` (32 px) in `src/core/layout.ts` plus a minimal 2 px gap
/// so the rounded bottom edge and 2 px border stay just clear of maximized windows.
pub const STRIP_LOGICAL_H: f64 = 34.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub monitor: MonitorRect,
    pub bar_h: i32,
}

/// The strip our AppBar actually holds on its monitor (in physical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reserved {
    pub monitor_left: i32,
    pub monitor_top: i32,
    pub top: i32,
    pub bottom: i32,
}

/// Physical pixel height of the reserved strip for a display scale factor.
pub fn bar_height_px(scale: f64) -> i32 {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (STRIP_LOGICAL_H * s).round().clamp(1.0, 200.0) as i32
}

/// Only reserve space while the user opted in and the island stays visible.
pub fn should_reserve(enabled: bool, closed_island: &str) -> bool {
    enabled && closed_island != "hidden"
}

/// Adjusts only the bottom edge after `ABM_QUERYPOS` so any taskbar or AppBar
/// already docked above ours keeps its space.
pub fn compute_appbar_rect(
    queried_top: i32,
    left: i32,
    right: i32,
    bar_h: i32,
) -> (i32, i32, i32, i32) {
    let h = bar_h.max(1);
    (left, queried_top, right, queried_top + h)
}

/// Computes the top inset (physical px) for placing the island window on a
/// monitor without feeding our own AppBar reservation back into `top_inset`.
///
/// When our AppBar is registered on this monitor, returns the gap occupied by
/// any *other* taskbar/AppBar above ours (`reserved.top - monitor_top`).
/// Otherwise falls back to `work_top - monitor_top`.
pub fn effective_top_inset_with(
    monitor_left: i32,
    monitor_top: i32,
    work_top: i32,
    reserved: Option<Reserved>,
) -> i32 {
    let inset = match reserved {
        Some(r) if r.monitor_left == monitor_left && r.monitor_top == monitor_top => {
            r.top - monitor_top
        }
        _ => work_top - monitor_top,
    };
    if (0..200).contains(&inset) { inset } else { 0 }
}

/// True when a foreground window's rectangle covers the entire monitor
/// (borderless or exclusive fullscreen), not merely a maximized window below
/// the reserved work area.
pub fn rect_covers_monitor(fg: (i32, i32, i32, i32), mon: MonitorRect) -> bool {
    fg.0 <= mon.left && fg.1 <= mon.top && fg.2 >= mon.right && fg.3 >= mon.bottom
}

fn target_from_monitor(m: &Monitor) -> Target {
    let p = m.position();
    let s = m.size();
    Target {
        monitor: MonitorRect {
            left: p.x,
            top: p.y,
            right: p.x + s.width as i32,
            bottom: p.y + s.height as i32,
        },
        bar_h: bar_height_px(m.scale_factor()),
    }
}

#[cfg(windows)]
pub use native::{
    effective_top_inset, is_fullscreen, setup, shutdown, sync, sync_for_monitor,
};

#[cfg(not(windows))]
pub fn setup(_app: &AppHandle) {}

#[cfg(not(windows))]
pub fn sync(_app: &AppHandle) {}

#[cfg(not(windows))]
pub fn sync_for_monitor(_app: &AppHandle, _monitor: &Monitor) {}

#[cfg(not(windows))]
pub fn shutdown() {}

#[cfg(not(windows))]
pub fn is_fullscreen() -> bool {
    false
}

#[cfg(not(windows))]
pub fn effective_top_inset(monitor_left: i32, monitor_top: i32, work_top: i32) -> i32 {
    effective_top_inset_with(monitor_left, monitor_top, work_top, None)
}

#[cfg(windows)]
mod native {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use tauri::{AppHandle, Emitter, Manager, Monitor};
    use ::windows::core::w;
    use ::windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use ::windows::Win32::UI::Shell::{
        SHAppBarMessage, ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS,
        ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA,
    };
    use ::windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
        GetMessageW, GetWindowRect, GetWindowThreadProcessId, PostMessageW, PostQuitMessage,
        RegisterWindowMessageW, SetLayeredWindowAttributes, SetWindowPos,
        ShowWindow, TranslateMessage, HWND_BOTTOM, LWA_ALPHA, MSG, SW_HIDE, SW_SHOWNOACTIVATE,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WM_APP, WM_DESTROY, WM_DISPLAYCHANGE,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    };

    // Declared directly (like platform/windows.rs) so no extra `windows` crate
    // feature (`Win32_Graphics_Gdi`) has to be added to Cargo.toml.
    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: isize,
        h_icon: isize,
        h_cursor: isize,
        hbr_background: isize,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WndClassW) -> u16;
    }

    use super::{
        compute_appbar_rect, effective_top_inset_with, rect_covers_monitor, should_reserve,
        target_from_monitor, MonitorRect, Reserved, Target,
    };

    const WM_APP_SYNC: u32 = WM_APP + 1;
    const WM_APP_SHUTDOWN: u32 = WM_APP + 2;
    const SYNC_TIMEOUT: Duration = Duration::from_millis(500);
    const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(1000);

    struct SharedState {
        desired: Option<Target>,
        reserved: Option<Reserved>,
        generation: u64,
        applied_generation: u64,
        stopped: bool,
    }

    struct Controller {
        hwnd: isize,
        thread: Mutex<Option<JoinHandle<()>>>,
        state: Arc<(Mutex<SharedState>, Condvar)>,
    }

    struct ThreadState {
        app: AppHandle,
        hwnd: HWND,
        cb_msg: u32,
        taskbar_created_msg: u32,
        registered: bool,
        active_monitor: Option<MonitorRect>,
        active_rect: Option<(i32, i32, i32, i32)>,
        active_bar_h: i32,
        updating: bool,
        state: Arc<(Mutex<SharedState>, Condvar)>,
    }

    static CONTROLLER: OnceLock<Mutex<Option<Arc<Controller>>>> = OnceLock::new();
    static FULLSCREEN: AtomicBool = AtomicBool::new(false);
    static RESERVED_SNAPSHOT: Mutex<Option<Reserved>> = Mutex::new(None);

    thread_local! {
        static THREAD_STATE: RefCell<Option<ThreadState>> = const { RefCell::new(None) };
    }

    fn controller_slot() -> &'static Mutex<Option<Arc<Controller>>> {
        CONTROLLER.get_or_init(|| Mutex::new(None))
    }

    pub fn is_fullscreen() -> bool {
        FULLSCREEN.load(Ordering::Relaxed)
    }

    pub fn effective_top_inset(monitor_left: i32, monitor_top: i32, work_top: i32) -> i32 {
        let reserved = *RESERVED_SNAPSHOT.lock().unwrap();
        effective_top_inset_with(monitor_left, monitor_top, work_top, reserved)
    }

    fn want_target(app: &AppHandle, monitor_override: Option<&Monitor>) -> Option<Target> {
        let (enabled, closed_island, screen) = app
            .try_state::<crate::Shared>()
            .map(|s| {
                let st = s.settings.lock().unwrap();
                (st.reserve_top_bar, st.closed_island.clone(), st.screen.clone())
            })?;
        if !should_reserve(enabled, &closed_island) {
            return None;
        }
        if let Some(m) = monitor_override {
            return Some(target_from_monitor(m));
        }
        crate::island::target_monitor(app, &screen).map(|m| target_from_monitor(&m))
    }

    fn ensure_controller(app: &AppHandle) -> Option<Arc<Controller>> {
        let mut slot = controller_slot().lock().unwrap();
        if let Some(ctrl) = slot.as_ref() {
            return Some(ctrl.clone());
        }
        let shared = Arc::new((
            Mutex::new(SharedState {
                desired: None,
                reserved: None,
                generation: 0,
                applied_generation: 0,
                stopped: false,
            }),
            Condvar::new(),
        ));
        let ready = Arc::new((Mutex::new(Option::<isize>::None), Condvar::new()));
        let ready_tx = ready.clone();
        let shared_tx = shared.clone();
        let app_tx = app.clone();

        let join = std::thread::Builder::new()
            .name("coucou-t24-appbar".into())
            .spawn(move || run_thread(app_tx, shared_tx, ready_tx))
            .ok()?;

        let (lock, cv) = &*ready;
        let guard = lock.lock().unwrap();
        let (guard, _) = cv
            .wait_timeout_while(guard, Duration::from_secs(2), |hwnd| hwnd.is_none())
            .unwrap();
        let hwnd = (*guard)?;
        if hwnd == 0 {
            let _ = join.join();
            return None;
        }
        let ctrl = Arc::new(Controller {
            hwnd,
            thread: Mutex::new(Some(join)),
            state: shared,
        });
        *slot = Some(ctrl.clone());
        Some(ctrl)
    }

    fn send_desired(ctrl: &Controller, target: Option<Target>, wait: bool) {
        let generation = {
            let (lock, _) = &*ctrl.state;
            let mut st = lock.lock().unwrap();
            if st.desired == target && st.applied_generation == st.generation {
                return;
            }
            st.desired = target;
            st.generation = st.generation.wrapping_add(1);
            st.generation
        };
        unsafe {
            let _ = PostMessageW(
                Some(HWND(ctrl.hwnd as *mut _)),
                WM_APP_SYNC,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if wait {
            let (lock, cv) = &*ctrl.state;
            let guard = lock.lock().unwrap();
            let _ = cv
                .wait_timeout_while(guard, SYNC_TIMEOUT, |st| {
                    st.applied_generation < generation
                })
                .unwrap();
        }
    }

    pub fn setup(app: &AppHandle) {
        let target = want_target(app, None);
        if target.is_none() {
            return;
        }
        if let Some(ctrl) = ensure_controller(app) {
            send_desired(&ctrl, target, true);
        }
    }

    pub fn sync(app: &AppHandle) {
        let target = want_target(app, None);
        if target.is_none() {
            let existing = controller_slot().lock().unwrap().clone();
            if let Some(ctrl) = existing {
                send_desired(&ctrl, None, true);
                FULLSCREEN.store(false, Ordering::Relaxed);
            }
            return;
        }
        if let Some(ctrl) = ensure_controller(app) {
            send_desired(&ctrl, target, true);
        }
    }

    pub fn sync_for_monitor(app: &AppHandle, monitor: &Monitor) {
        let target = want_target(app, Some(monitor));
        if target.is_none() {
            let existing = controller_slot().lock().unwrap().clone();
            if let Some(ctrl) = existing {
                if ctrl.state.0.lock().unwrap().desired.is_some() {
                    send_desired(&ctrl, None, true);
                }
            }
            return;
        }
        if let Some(ctrl) = ensure_controller(app) {
            let unchanged = {
                let st = ctrl.state.0.lock().unwrap();
                st.desired == target && st.applied_generation == st.generation
            };
            if !unchanged {
                send_desired(&ctrl, target, true);
            }
        }
    }

    pub fn shutdown() {
        let ctrl = controller_slot().lock().unwrap().take();
        let Some(ctrl) = ctrl else {
            *RESERVED_SNAPSHOT.lock().unwrap() = None;
            FULLSCREEN.store(false, Ordering::Relaxed);
            return;
        };
        unsafe {
            let _ = PostMessageW(
                Some(HWND(ctrl.hwnd as *mut _)),
                WM_APP_SHUTDOWN,
                WPARAM(0),
                LPARAM(0),
            );
        }
        let join = ctrl.thread.lock().unwrap().take();
        if let Some(handle) = join {
            let (lock, cv) = &*ctrl.state;
            let guard = lock.lock().unwrap();
            let (guard, _) = cv
                .wait_timeout_while(guard, SHUTDOWN_TIMEOUT, |st| !st.stopped)
                .unwrap();
            let stopped = guard.stopped;
            drop(guard);
            if stopped {
                let _ = handle.join();
            }
        }
        *RESERVED_SNAPSHOT.lock().unwrap() = None;
        FULLSCREEN.store(false, Ordering::Relaxed);
    }

    fn set_reserved(state: &Arc<(Mutex<SharedState>, Condvar)>, reserved: Option<Reserved>) {
        *RESERVED_SNAPSHOT.lock().unwrap() = reserved;
        let (lock, cv) = &**state;
        let mut st = lock.lock().unwrap();
        st.reserved = reserved;
        cv.notify_all();
    }

    fn finish_generation(state: &Arc<(Mutex<SharedState>, Condvar)>, generation: u64) {
        let (lock, cv) = &**state;
        let mut st = lock.lock().unwrap();
        if generation > st.applied_generation {
            st.applied_generation = generation;
        }
        cv.notify_all();
    }

    fn empty_abd(hwnd: HWND, cb_msg: u32) -> APPBARDATA {
        APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: cb_msg,
            ..Default::default()
        }
    }

    fn unregister(ts: &mut ThreadState) {
        if ts.registered {
            let mut abd = empty_abd(ts.hwnd, ts.cb_msg);
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut abd);
            }
            ts.registered = false;
        }
        ts.active_monitor = None;
        ts.active_rect = None;
        ts.active_bar_h = 0;
        unsafe {
            let _ = ShowWindow(ts.hwnd, SW_HIDE);
        }
        set_reserved(&ts.state, None);
    }

    fn apply_target(ts: &mut ThreadState, target: Option<Target>) -> bool {
        if ts.updating {
            return false;
        }
        ts.updating = true;
        let prev_top = RESERVED_SNAPSHOT
            .lock()
            .unwrap()
            .map(|r| (r.monitor_left, r.monitor_top, r.top));

        match target {
            None => unregister(ts),
            Some(t) => {
                // Re-register cleanly when moving to a different monitor so
                // Explorer tracks monitor affinity accurately.
                if ts.registered && ts.active_monitor != Some(t.monitor) {
                    unregister(ts);
                }

                if !ts.registered {
                    // Place the hidden transparent host window on the target
                    // monitor before registering it with the Shell.
                    unsafe {
                        let _ = SetWindowPos(
                            ts.hwnd,
                            Some(HWND_BOTTOM),
                            t.monitor.left,
                            t.monitor.top,
                            (t.monitor.right - t.monitor.left).max(1),
                            t.bar_h.max(1),
                            SWP_NOACTIVATE,
                        );
                        let _ = ShowWindow(ts.hwnd, SW_SHOWNOACTIVATE);
                    }
                    let mut abd = empty_abd(ts.hwnd, ts.cb_msg);
                    let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } != 0;
                    if !ok {
                        crate::log::line("t24_appbar: SHAppBarMessage(ABM_NEW) failed");
                        unsafe {
                            let _ = ShowWindow(ts.hwnd, SW_HIDE);
                        }
                        set_reserved(&ts.state, None);
                        ts.updating = false;
                        return false;
                    }
                    ts.registered = true;
                }

                let mut abd = empty_abd(ts.hwnd, ts.cb_msg);
                abd.uEdge = ABE_TOP;
                abd.rc = RECT {
                    left: t.monitor.left,
                    top: t.monitor.top,
                    right: t.monitor.right,
                    bottom: t.monitor.top + t.bar_h,
                };
                unsafe {
                    SHAppBarMessage(ABM_QUERYPOS, &mut abd);
                }
                let rc = compute_appbar_rect(abd.rc.top, abd.rc.left, abd.rc.right, t.bar_h);
                abd.rc = RECT {
                    left: rc.0,
                    top: rc.1,
                    right: rc.2,
                    bottom: rc.3,
                };

                // Skip redundant ABM_SETPOS calls to avoid ABN_POSCHANGED loops.
                if ts.active_rect != Some(rc) || ts.active_bar_h != t.bar_h {
                    unsafe {
                        SHAppBarMessage(ABM_SETPOS, &mut abd);
                    }
                    let committed = (abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
                    unsafe {
                        let _ = SetWindowPos(
                            ts.hwnd,
                            Some(HWND_BOTTOM),
                            committed.0,
                            committed.1,
                            (committed.2 - committed.0).max(1),
                            (committed.3 - committed.1).max(1),
                            SWP_NOACTIVATE,
                        );
                    }
                    ts.active_monitor = Some(t.monitor);
                    ts.active_rect = Some(committed);
                    ts.active_bar_h = t.bar_h;
                    set_reserved(
                        &ts.state,
                        Some(Reserved {
                            monitor_left: t.monitor.left,
                            monitor_top: t.monitor.top,
                            top: committed.1,
                            bottom: committed.3,
                        }),
                    );
                }
            }
        }

        let new_top = RESERVED_SNAPSHOT
            .lock()
            .unwrap()
            .map(|r| (r.monitor_left, r.monitor_top, r.top));
        ts.updating = false;
        prev_top != new_top
    }

    fn apply_fullscreen(ts: &ThreadState, entering: bool) {
        let should_lower = if entering {
            let Some(mon) = ts.active_monitor else { return };
            unsafe {
                let fg = GetForegroundWindow();
                if fg.0.is_null() {
                    return;
                }
                let mut fg_pid = 0u32;
                GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                if fg_pid == std::process::id() {
                    return;
                }
                let mut rect = RECT::default();
                if GetWindowRect(fg, &mut rect).is_err() {
                    return;
                }
                if !rect_covers_monitor((rect.left, rect.top, rect.right, rect.bottom), mon) {
                    return;
                }
            }
            true
        } else {
            false
        };

        let prev = FULLSCREEN.swap(should_lower, Ordering::Relaxed);
        if prev == should_lower {
            return;
        }
        let app = ts.app.clone();
        let _ = ts.app.run_on_main_thread(move || {
            let Some(win) = crate::island::window(&app) else { return };
            if should_lower {
                let _ = win.set_always_on_top(false);
                if let Ok(raw) = win.hwnd() {
                    unsafe {
                        let _ = SetWindowPos(
                            HWND(raw.0 as *mut _),
                            Some(HWND_BOTTOM),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                }
            } else {
                let _ = win.set_always_on_top(true);
            }
        });
    }

    fn sync_from_shared(ts: &mut ThreadState) {
        let (target, generation) = {
            let (lock, _) = &*ts.state;
            let st = lock.lock().unwrap();
            (st.desired, st.generation)
        };
        apply_target(ts, target);
        if target.is_none() {
            FULLSCREEN.store(false, Ordering::Relaxed);
        }
        finish_generation(&ts.state, generation);
    }

    fn notify_layout_changed(app: &AppHandle) {
        let _ = app.emit_to(crate::island::WINDOW_LABEL, "screen-changed", ());
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let mut notify_app: Option<AppHandle> = None;
        let mut handled = false;
        let mut destroy = false;
        let mut display_changed_app: Option<AppHandle> = None;

        THREAD_STATE.with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return;
            };
            let Some(ts) = slot.as_mut() else {
                return;
            };

            if msg == WM_APP_SYNC {
                sync_from_shared(ts);
                handled = true;
            } else if msg == WM_APP_SHUTDOWN {
                // Defer DestroyWindow until after THREAD_STATE is unborrowed:
                // DestroyWindow dispatches WM_DESTROY synchronously on this
                // thread, which must borrow THREAD_STATE to call PostQuitMessage.
                unregister(ts);
                destroy = true;
                handled = true;
            } else if msg == ts.cb_msg {
                match wparam.0 as u32 {
                    ABN_POSCHANGED => {
                        let target = ts.state.0.lock().unwrap().desired;
                        if apply_target(ts, target) {
                            notify_app = Some(ts.app.clone());
                        }
                    }
                    ABN_FULLSCREENAPP => {
                        apply_fullscreen(ts, lparam.0 != 0);
                    }
                    _ => {}
                }
                handled = true;
            } else if msg == ts.taskbar_created_msg {
                // Explorer restarted and forgot registered AppBars.
                ts.registered = false;
                ts.active_monitor = None;
                ts.active_rect = None;
                let target = ts.state.0.lock().unwrap().desired;
                if apply_target(ts, target) {
                    notify_app = Some(ts.app.clone());
                }
                handled = true;
            } else if msg == WM_DISPLAYCHANGE {
                display_changed_app = Some(ts.app.clone());
            } else if msg == WM_DESTROY {
                unregister(ts);
                PostQuitMessage(0);
                handled = true;
            }
        });

        if destroy {
            let _ = DestroyWindow(hwnd);
        }
        if let Some(app) = notify_app {
            notify_layout_changed(&app);
        }
        if let Some(app) = display_changed_app {
            std::thread::spawn(move || {
                sync(&app);
                notify_layout_changed(&app);
            });
        }
        if handled {
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn signal_ready(ready: &(Mutex<Option<isize>>, Condvar), hwnd: isize) {
        let (lock, cv) = ready;
        *lock.lock().unwrap() = Some(hwnd);
        cv.notify_all();
    }

    fn run_thread(
        app: AppHandle,
        shared: Arc<(Mutex<SharedState>, Condvar)>,
        ready: Arc<(Mutex<Option<isize>>, Condvar)>,
    ) {
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let class_name = w!("CoucouT24AppBarClass");
            let wc = WndClassW {
                style: 0,
                lpfn_wnd_proc: Some(wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinstance.0 as isize,
                h_icon: 0,
                h_cursor: 0,
                hbr_background: 0,
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_name.as_ptr(),
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name,
                w!("Coucou Top Strip"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinstance.into()),
                None,
            );
            let Ok(hwnd) = hwnd else {
                crate::log::line("t24_appbar: CreateWindowExW failed");
                signal_ready(&ready, 0);
                return;
            };

            // 100% transparent: desktop wallpaper shows straight through.
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);

            let cb_msg = RegisterWindowMessageW(w!("CoucouT24AppBarCallback"));
            let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

            THREAD_STATE.with(|cell| {
                *cell.borrow_mut() = Some(ThreadState {
                    app,
                    hwnd,
                    cb_msg,
                    taskbar_created_msg,
                    registered: false,
                    active_monitor: None,
                    active_rect: None,
                    active_bar_h: 0,
                    updating: false,
                    state: shared.clone(),
                });
            });

            signal_ready(&ready, hwnd.0 as isize);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Safety net in case the loop exited without WM_DESTROY.
            THREAD_STATE.with(|cell| {
                if let Some(mut ts) = cell.borrow_mut().take() {
                    unregister(&mut ts);
                }
            });
            let (lock, cv) = &*shared;
            let mut st = lock.lock().unwrap();
            st.reserved = None;
            st.stopped = true;
            cv.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_height_scales_with_dpi_and_guards_invalid_values() {
        assert_eq!(bar_height_px(1.0), 34);
        assert_eq!(bar_height_px(1.25), 43);
        assert_eq!(bar_height_px(1.5), 51);
        assert_eq!(bar_height_px(2.0), 68);
        assert_eq!(bar_height_px(0.0), 34);
        assert_eq!(bar_height_px(f64::NAN), 34);
    }

    #[test]
    fn reserves_only_when_enabled_and_island_is_not_hidden() {
        assert!(should_reserve(true, "mochi"));
        assert!(should_reserve(true, "time"));
        assert!(should_reserve(true, "empty"));
        assert!(!should_reserve(true, "hidden"));
        assert!(!should_reserve(false, "mochi"));
    }

    #[test]
    fn compute_appbar_rect_keeps_queried_top_and_handles_negative_coords() {
        assert_eq!(compute_appbar_rect(0, 0, 1920, 32), (0, 0, 1920, 32));
        // Below a 48 px taskbar docked at the top of a secondary monitor at (-1920, -1080).
        assert_eq!(
            compute_appbar_rect(-1032, -1920, 0, 40),
            (-1920, -1032, 0, -992)
        );
    }

    #[test]
    fn effective_top_inset_excludes_our_own_appbar() {
        // Without our AppBar, a 48 px top taskbar pushes the island down.
        assert_eq!(effective_top_inset_with(0, 0, 48, None), 48);

        // With our AppBar reserving [0, 40] (no taskbar above), work_top is 40
        // but our island stays at 0 — no feedback loop.
        let mine = Reserved {
            monitor_left: 0,
            monitor_top: 0,
            top: 0,
            bottom: 40,
        };
        assert_eq!(effective_top_inset_with(0, 0, 40, Some(mine)), 0);

        // With a 48 px top taskbar above our AppBar [48, 88], work_top is 88
        // and our island sits right under the taskbar at 48.
        let below_taskbar = Reserved {
            monitor_left: 0,
            monitor_top: 0,
            top: 48,
            bottom: 88,
        };
        assert_eq!(
            effective_top_inset_with(0, 0, 88, Some(below_taskbar)),
            48
        );

        // An AppBar on another monitor does not affect this one.
        assert_eq!(effective_top_inset_with(1920, 0, 48, Some(mine)), 48);
    }

    #[test]
    fn rect_covers_monitor_distinguishes_fullscreen_from_maximized() {
        let mon = MonitorRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(rect_covers_monitor((0, 0, 1920, 1080), mon));
        assert!(rect_covers_monitor((-8, -8, 1928, 1088), mon));
        // A maximized window pushed below the 32 px top strip is not fullscreen.
        assert!(!rect_covers_monitor((0, 32, 1920, 1080), mon));
        // Fullscreen on another monitor does not cover this one.
        assert!(!rect_covers_monitor((1920, 0, 3840, 1080), mon));
    }
}
