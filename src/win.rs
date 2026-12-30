//! The Win32 calls the dock needs. Window handles cross threads as `isize`.
use std::path::Path;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::StructuredStorage::PropVariantToBSTR;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};

pub type Hwnd = isize;
pub type Icon = ([usize; 2], Vec<u8>);

fn hwnd(h: Hwnd) -> HWND {
    HWND(h as _)
}

pub fn com_init() {
    // S_FALSE / RPC_E_CHANGED_MODE just mean the thread already has an apartment.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

// ---------- shell items (names, icons, properties) ----------

pub fn shell_item(parsing_name: &str) -> Option<IShellItem2> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(parsing_name), None).ok() }
}

pub fn item_name(item: &IShellItem2) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.filter(|s| !s.is_empty())
    }
}

pub fn item_string(item: &IShellItem2, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let p = item.GetString(key).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.filter(|s| !s.is_empty())
    }
}

/// Shell icon as premultiplied RGBA.
pub fn item_icon(item: &IShellItem2, size: i32) -> Option<Icon> {
    unsafe {
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let hbm = factory.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY).ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(hbm.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
        let (w, h) = (bm.bmWidth, bm.bmHeight);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let rows = GetDIBits(dc, hbm, 0, h as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(hbm.into());
        if rows == 0 {
            return None;
        }
        let pixels = px.as_chunks_mut::<4>().0;
        pixels.iter_mut().for_each(|p| p.swap(0, 2)); // BGRA -> RGBA
        if pixels.iter().all(|p| p[3] == 0) {
            pixels.iter_mut().for_each(|p| p[3] = 255); // icon without alpha channel
        }
        Some(([w as usize, h as usize], px))
    }
}

pub fn launch(target: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

// ---------- native taskbar ----------

/// A visible native taskbar: its window rect when read, the area of its Start/Search/Task View and app buttons
/// (which the dock covers), the hole cut into the taskbar for the dock, the system buttons it shows, its
/// background colour at the left and right of the hole, and the colour of its top edge line.
#[derive(Clone)]
pub struct Taskbar {
    pub hwnd: Hwnd,
    pub primary: bool,
    pub rect: RECT,
    pub cover: RECT,
    pub hole: RECT,
    pub system: Vec<&'static str>,
    pub colors: [[u8; 3]; 2],
    pub edge: [u8; 3],
}

pub const SYSTEM_BUTTONS: [&str; 3] = ["StartButton", "SearchButton", "TaskViewButton"];

pub fn uia() -> Option<IUIAutomation> {
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() }
}

/// The left and right of the taskbar's hole: `spread` past the `buttons`, stopping at `limits` and at the Widgets
/// button on whichever side it is. A left-aligned taskbar has no room on the left, so the dock moves right and
/// the hole gets that room there instead.
fn hole_span(buttons: (i32, i32), spread: i32, mut limits: (i32, i32), widgets: Option<(i32, i32)>) -> (i32, i32) {
    match widgets {
        Some((l, r)) if l + r < buttons.0 + buttons.1 => limits.0 = limits.0.max(r),
        Some((l, _)) => limits.1 = limits.1.min(l),
        None => {}
    }
    let cut_off = (limits.0 - (buttons.0 - spread)).max(0);
    ((buttons.0 - spread).max(limits.0), (buttons.1 + spread + cut_off).min(limits.1))
}

/// A horizontal bar at the bottom edge of its monitor `m`, shown or auto-hidden below it. Windows can also put
/// the taskbar at the top or a side; the dock leaves those alone.
fn at_bottom(t: RECT, m: RECT) -> bool {
    t.right - t.left > t.bottom - t.top && t.bottom >= m.bottom
}

/// Is this taskbar one the dock can cover: visible and [`at_bottom`]?
pub fn is_bottom_taskbar(h: Hwnd) -> bool {
    let t = window_rect(h);
    is_visible(h) && at_bottom(t, monitor_rect(t))
}

/// Reads every visible bottom taskbar via UI Automation, each with its app buttons (pinned and running) in order.
/// `spread_pt` is how far the magnified dock can grow past the buttons on each side.
pub fn read_taskbars(uia: &IUIAutomation, spread_pt: f32) -> Vec<(Taskbar, Vec<Button>)> {
    let mut bars = Vec::new();
    for tray in tray_windows() {
        unsafe {
            if !is_bottom_taskbar(tray.0 as Hwnd) {
                continue; // moved to the top or a side, or hidden (auto-hide, full-screen app)
            }
            let t = window_rect(tray.0 as Hwnd);
            let m = monitor_rect(t);
            if t.left < m.left || t.top < m.top || t.right > m.right || t.bottom > m.bottom {
                continue; // auto-hidden or sliding: the last read from when it was fully shown stays valid
            }
            let primary = class_name(tray) == "Shell_TrayWnd";
            // One round trip into explorer for the whole tree and the properties we read, instead of one per property.
            // The raw view keeps the badge images (`OverlayIcon`) that come right after their button.
            let all = (|| {
                let cache = uia.CreateCacheRequest()?;
                for p in [UIA_AutomationIdPropertyId, UIA_ClassNamePropertyId, UIA_BoundingRectanglePropertyId, UIA_NamePropertyId] {
                    cache.AddProperty(p)?;
                }
                cache.SetTreeFilter(&uia.RawViewCondition()?)?;
                uia.ElementFromHandle(tray)?.FindAllBuildCache(TreeScope_Descendants, &uia.RawViewCondition()?, &cache)
            })();
            let Ok(all) = all else { continue };
            // The hole may not reach the Widgets button on the left or the tray icons on the right.
            let (left_limit, mut right_limit) = (t.left, t.right);
            let mut widgets: Option<RECT> = None;
            let mut buttons: Option<RECT> = None;
            let mut system = Vec::new();
            let mut apps: Vec<Button> = Vec::new();
            let mut last_app: Option<usize> = None;
            for i in 0..all.Length().unwrap_or(0) {
                let Ok(e) = all.GetElement(i) else { continue };
                let id = e.CachedAutomationId().map(|s| s.display().to_string()).unwrap_or_default();
                let class = e.CachedClassName().map(|c| c.display().to_string()).unwrap_or_default();
                let Ok(r) = e.CachedBoundingRectangle() else { continue };
                if id == "OverlayIcon" {
                    if let Some(b) = last_app.take() {
                        apps[b].badge = true; // only its presence is exposed, not its image or count
                    }
                    continue;
                }
                if id == "WidgetsButton" {
                    widgets = Some(r);
                }
                if class.starts_with("SystemTray.") {
                    right_limit = right_limit.min(r.left);
                }
                let sys = SYSTEM_BUTTONS.iter().find(|&&s| s == id);
                let is_app = class == "Taskbar.TaskListButtonAutomationPeer";
                if sys.is_none() && !is_app {
                    continue;
                }
                system.extend(sys);
                buttons = Some(buttons.map_or(r, |b| RECT {
                    left: b.left.min(r.left),
                    top: b.top.min(r.top),
                    right: b.right.max(r.right),
                    bottom: b.bottom.max(r.bottom),
                }));
                last_app = None;
                if is_app && let Some(id) = id.strip_prefix("Appid: ") {
                    let name = e.CachedName().map(|s| s.display().to_string()).unwrap_or_default();
                    apps.push(Button { id: id.to_string(), name, badge: false });
                    last_app = Some(apps.len() - 1);
                }
            }
            let Some(b) = buttons else { continue };
            // Full taskbar height (hides the native active-app highlight), minus its 1px top and bottom edge lines.
            let cover = RECT { top: t.top + 1, bottom: t.bottom - 1, ..b };
            let spread = (spread_pt * GetDpiForWindow(tray) as f32 / 96.0) as i32;
            // Up to the very top, so the taskbar's edge line isn't drawn over magnified icons (the dock redraws it).
            // 1px inside the `cover` bottom, so rounding never exposes the desktop behind.
            let (left, right) = hole_span((b.left, b.right), spread, (left_limit, right_limit), widgets.map(|w| (w.left, w.right)));
            let hole = RECT { left, right, top: t.top, bottom: cover.bottom - 1 };
            // Lowest body rows of empty taskbar just outside the hole: dock icons never reach them,
            // and the median skips a stray hover highlight.
            let side = |dir: i32, edge: i32| {
                screen_color((0..6).map(|k| (edge + dir * (8 + 8 * (k % 2)), t.bottom - 2 - k / 2)))
            };
            let colors = [side(-1, hole.left), side(1, hole.right)];
            let edge = screen_color([hole.left - 8, hole.left - 16, hole.right + 8, hole.right + 16].into_iter().map(|x| (x, t.top)));
            bars.push((Taskbar { hwnd: tray.0 as Hwnd, primary, rect: t, cover, hole, system, colors, edge }, apps));
        }
    }
    bars
}

/// An app button on a taskbar: its app ID, its label (the app name, maybe followed by its state in the display
/// language, like " - 1 running window pinned"), and whether it has a badge.
#[derive(Clone, PartialEq)]
pub struct Button {
    pub id: String,
    pub name: String,
    pub badge: bool,
}

/// Opens a native taskbar button's own right-click menu: an app's jump list, or Start's Win+X menu.
/// Tries taskbar `first` (the one under the dock that was clicked) before the others.
pub fn show_context_menu(first: Hwnd, automation_id: &str) {
    unsafe {
        let Some(uia) = uia() else { return };
        let Ok(cond) = uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(automation_id)) else { return };
        for tray in std::iter::once(hwnd(first)).chain(tray_windows()) {
            let button = uia.ElementFromHandle(tray).and_then(|root| root.FindFirst(TreeScope_Descendants, &cond));
            if let Ok(b) = button.and_then(|b| b.cast::<IUIAutomationElement3>())
                && b.ShowContextMenu().is_ok()
            {
                return;
            }
        }
    }
}

/// True once the dock is quitting: no more holes may be cut after the taskbars were restored.
static QUITTING: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// Cut the taskbar's hole out of it so the dock window behind it shows through and gets the mouse.
/// A focused taskbar moves into a z-order band no app can get above, so covering it is not enough.
/// The region is relative to the window, so it slides along with an auto-hiding taskbar.
/// The window keeps its region until changed, so this only re-applies when explorer has dropped it.
pub fn cut_hole(tb: &Taskbar, force: bool) {
    let quitting = QUITTING.lock().unwrap();
    unsafe {
        let (h, t, hole) = (hwnd(tb.hwnd), tb.rect, tb.hole);
        let probe = CreateRectRgn(0, 0, 0, 0);
        let has_region = GetWindowRgn(h, probe) != RGN_ERROR;
        let _ = DeleteObject(probe.into());
        if *quitting || (has_region && !force) {
            return;
        }
        let region = CreateRectRgn(0, 0, t.right - t.left, t.bottom - t.top);
        let cut = CreateRectRgn(hole.left - t.left, hole.top - t.top, hole.right - t.left, hole.bottom - t.top);
        CombineRgn(Some(region), Some(region), Some(cut), RGN_DIFF);
        let _ = DeleteObject(cut.into());
        SetWindowRgn(h, Some(region), true); // the system owns `region` now
    }
}

/// Give a taskbar its full shape back.
pub fn restore_taskbar(tray: Hwnd) {
    unsafe { SetWindowRgn(hwnd(tray), None, true) };
}

/// Give every taskbar its full shape back (on quit).
pub fn restore_taskbars() {
    *QUITTING.lock().unwrap() = true;
    for tray in tray_windows() {
        restore_taskbar(tray.0 as Hwnd);
    }
}

/// Per-channel median of the screen pixels at `points`, as RGB. One copy of their bounding box, since a
/// GetPixel per point waits for the compositor each time (~20ms).
fn screen_color(points: impl Iterator<Item = (i32, i32)>) -> [u8; 3] {
    let points: Vec<(i32, i32)> = points.collect();
    let (x0, y0) = points.iter().fold((i32::MAX, i32::MAX), |(x, y), p| (x.min(p.0), y.min(p.1)));
    let (x1, y1) = points.iter().fold((i32::MIN, i32::MIN), |(x, y), p| (x.max(p.0 + 1), y.max(p.1 + 1)));
    let mut copy = Canvas::new(x1 - x0, y1 - y0);
    unsafe {
        let dc = GetDC(None);
        let _ = BitBlt(copy.dc, 0, 0, copy.w, copy.h, Some(dc), x0, y0, SRCCOPY);
        ReleaseDC(None, dc);
    }
    let w = copy.w;
    let px = copy.pixels();
    let mut colors: Vec<[u8; 3]> = points
        .iter()
        .filter_map(|&(x, y)| px.get((((y - y0) * w + x - x0) * 4) as usize..).map(|p| [p[2], p[1], p[0]])) // BGRA
        .collect();
    if colors.is_empty() {
        return [0; 3];
    }
    std::array::from_fn(|ch| {
        colors.sort_by_key(|c| c[ch]);
        colors[colors.len() / 2][ch]
    })
}

/// Opens Start / Search / Task View the way their keyboard shortcuts do.
pub fn press_system(button: &str) {
    let key = |vk, up| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    let extra = match button {
        "SearchButton" => Some(VK_S),
        "TaskViewButton" => Some(VK_TAB),
        _ => None,
    };
    let mut seq = vec![key(VK_LWIN, false)];
    seq.extend(extra.map(|k| [key(k, false), key(k, true)]).into_iter().flatten());
    seq.push(key(VK_LWIN, true));
    unsafe { SendInput(&seq, size_of::<INPUT>() as i32) };
}

fn tray_windows() -> Vec<HWND> {
    top_level_windows()
        .into_iter()
        .filter(|&h| matches!(class_name(h).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"))
        .collect()
}

/// Two docks would draw over each other.
pub fn already_running() -> bool {
    hold(w!("Local\\oxidock"))
}

/// Marks this process as the watcher, for [`watcher_running`].
pub fn hold_watcher() {
    hold(w!("Local\\oxidock.watcher"));
}

pub fn watcher_running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Local\\oxidock.watcher")) }.map(|h| unsafe { CloseHandle(h) }).is_ok()
}

/// Takes a named mutex for the rest of the process's life; returns whether it already existed.
fn hold(name: PCWSTR) -> bool {
    unsafe {
        let _mutex = CreateMutexW(None, false, name); // leaked: held for the process lifetime
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

/// Blocks until process `pid` has exited (returns at once if it already has).
pub fn wait_for_exit(pid: u32) {
    unsafe {
        if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(p, INFINITE);
            let _ = CloseHandle(p);
        }
    }
}

/// Must run before anything reads coordinates, so UI Automation and GetCursorPos agree on physical pixels.
pub fn dpi_aware() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

// ---------- monitors & our bar windows ----------

#[derive(Clone, Copy, PartialEq)]
pub struct Monitor {
    pub rect: RECT,
    pub scale: f32,
}

/// All monitors, primary first.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let out = unsafe { &mut *(data.0 as *mut Vec<(bool, Monitor)>) };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
            let (mut dx, mut dy) = (96, 96);
            let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            out.push((mi.dwFlags & MONITORINFOF_PRIMARY != 0, Monitor { rect: mi.rcMonitor, scale: dx as f32 / 96.0 }));
        }
        TRUE
    }
    let mut v: Vec<(bool, Monitor)> = Vec::new();
    unsafe { let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize)); }
    v.sort_by_key(|(primary, _)| !primary);
    v.into_iter().map(|(_, m)| m).collect()
}

pub fn window_rect(h: Hwnd) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd(h), &mut r) };
    r
}

/// The monitor a taskbar at `t` belongs to. Goes by its top centre: auto-hidden, most of it can hang over
/// onto the monitor below.
fn monitor_rect(t: RECT) -> RECT {
    let top = POINT { x: (t.left + t.right) / 2, y: t.top };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = unsafe { GetMonitorInfoW(MonitorFromPoint(top, MONITOR_DEFAULTTONEAREST), &mut mi) };
    mi.rcMonitor
}

thread_local! {
    /// Mouse-ups on our windows since the last `take_clicks`: (window, right button).
    static CLICKS: std::cell::RefCell<Vec<(Hwnd, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The focusable window (the menu) lost focus or got Esc since the last `take_dismissed`.
    static DISMISSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Since the last `take_tray`: the tray icon was clicked, or explorer restarted and lost it.
    static TRAY: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

const TRAY_MSG: u32 = WM_APP + 1;

/// Sent to every top-level window when explorer (re)creates the taskbar, e.g. after it crashed.
fn taskbar_created() -> u32 {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP | WM_RBUTTONUP => {
            CLICKS.with_borrow_mut(|c| c.push((h.0 as Hwnd, msg == WM_RBUTTONUP)));
            LRESULT(0)
        }
        WM_ACTIVATE if wp.0 & 0xFFFF == WA_INACTIVE as usize => {
            DISMISSED.set(true);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            DISMISSED.set(true);
            LRESULT(0)
        }
        // Without NOTIFYICON_VERSION_4, lp is the mouse message on the icon.
        TRAY_MSG if matches!(lp.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP) => {
            TRAY.set((true, TRAY.get().1));
            LRESULT(0)
        }
        _ if msg == taskbar_created() => {
            TRAY.set((TRAY.get().0, true));
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

/// A topmost window that stays out of the taskbar and Alt+Tab, drawn with `Canvas::show`. It never takes
/// focus unless `focusable` (a menu, which must see Esc and clicks elsewhere). Fully transparent pixels let
/// the mouse through.
pub fn create_window(focusable: bool) -> Hwnd {
    unsafe {
        let class = w!("Oxidock");
        let instance = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly once the class exists
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | if focusable { WINDOW_EX_STYLE(0) } else { WS_EX_NOACTIVATE };
        let h = CreateWindowExW(ex, class, w!("oxidock"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None);
        h.map_or(0, |h| h.0 as Hwnd)
    }
}

pub fn destroy_window(h: Hwnd) {
    let _ = unsafe { DestroyWindow(hwnd(h)) };
}

/// Show (on top of the other topmost windows) or hide one of our windows.
pub fn set_shown(h: Hwnd, on: bool) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
    let _ = unsafe { SetWindowPos(hwnd(h), Some(HWND_TOPMOST), 0, 0, 0, 0, flags) };
}

/// Handles pending window messages.
pub fn pump() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub fn take_clicks() -> Vec<(Hwnd, bool)> {
    CLICKS.with_borrow_mut(std::mem::take)
}

pub fn take_dismissed() -> bool {
    DISMISSED.replace(false)
}

/// (tray icon clicked, tray icon lost to an explorer restart) since the last call.
pub fn take_tray() -> (bool, bool) {
    TRAY.replace((false, false))
}

/// Shows the exe's icon (resource 1) in the notification area. Clicks on it reach window `h`, see
/// [`take_tray`]. Adding it again replaces it.
pub fn add_tray_icon(h: Hwnd) {
    unsafe {
        // The tray's icon size: 16px at 100 % scaling, 20 at 125 %, ...
        let s = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()).max(16);
        let instance = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
        let id = PCWSTR(std::ptr::without_provenance(1)); // MAKEINTRESOURCE(1)
        let Ok(icon) = LoadImageW(Some(instance), id, IMAGE_ICON, s, s, LR_DEFAULTCOLOR) else { return };
        let icon = HICON(icon.0);
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd(h),
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY_MSG,
            hIcon: icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "oxidock".encode_utf16().collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        let _ = DestroyIcon(icon); // the shell keeps its own copy
    }
}

pub fn remove_tray_icon(h: Hwnd) {
    let nid = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd(h), uID: 1, ..Default::default() };
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

/// Waits for the next screen refresh while animating, else for `ms` or until a window message arrives.
pub fn wait(animating: bool, ms: u32) {
    unsafe {
        if !(animating && DwmFlush().is_ok()) {
            MsgWaitForMultipleObjects(None, false, ms, QS_ALLINPUT);
        }
    }
}

/// A premultiplied BGRA bitmap, shown in a layered window with per-pixel alpha.
pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Self {
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down rows
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            Self { dc, bmp, old, bits: bits as *mut u8, w, h }
        }
    }

    pub fn pixels(&mut self) -> &mut [u8] {
        if self.bits.is_null() {
            return &mut [];
        }
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) }
    }

    /// Puts the bitmap on screen as window `h`, with its top-left corner at (x, y).
    pub fn show(&self, h: Hwnd, x: i32, y: i32) {
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let size = SIZE { cx: self.w, cy: self.h };
        unsafe {
            let _ = UpdateLayeredWindow(hwnd(h), None, Some(&POINT { x, y }), Some(&size), Some(self.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A live preview of window `src` that Windows itself draws into one of our windows.
pub struct Thumb {
    id: isize,
    src: Hwnd,
}

impl Thumb {
    pub fn new(dest: Hwnd, src: Hwnd) -> Option<Self> {
        unsafe { DwmRegisterThumbnail(hwnd(dest), hwnd(src)) }.ok().map(|id| Thumb { id, src })
    }

    /// The part of the source to draw (source px): the visible window, without the invisible resize
    /// borders around it, as the taskbar does. `None` if DWM doesn't know the source's size.
    pub fn source_rect(&self) -> Option<RECT> {
        let s = unsafe { DwmQueryThumbnailSourceSize(self.id) }.ok().filter(|s| s.cx > 0 && s.cy > 0)?;
        let full = RECT { left: 0, top: 0, right: s.cx, bottom: s.cy };
        let (mut w, mut f) = (RECT::default(), RECT::default());
        let h = hwnd(self.src);
        // A minimized window's rects are its tiny stub, not the picture DWM keeps of it.
        let known = unsafe {
            !IsIconic(h).as_bool()
                && GetWindowRect(h, &mut w).is_ok()
                && DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut f as *mut RECT as _, size_of::<RECT>() as u32).is_ok()
        };
        let r = RECT { left: (f.left - w.left).max(0), top: (f.top - w.top).max(0), right: (f.right - w.left).min(s.cx), bottom: (f.bottom - w.top).min(s.cy) };
        Some(if known && r.right > r.left && r.bottom > r.top { r } else { full })
    }

    /// Draws `src` (from [`Self::source_rect`]) at `r` in our window (physical px).
    pub fn place(&self, r: RECT, src: Option<RECT>) {
        let crop = if src.is_some() { DWM_TNP_RECTSOURCE } else { 0 };
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY | crop,
            rcDestination: r,
            rcSource: src.unwrap_or_default(),
            opacity: 255,
            fVisible: TRUE,
            fSourceClientAreaOnly: FALSE,
        };
        let _ = unsafe { DwmUpdateThumbnailProperties(self.id, &props) };
    }
}

impl Drop for Thumb {
    fn drop(&mut self) {
        let _ = unsafe { DwmUnregisterThumbnail(self.id) };
    }
}

pub fn window_title(h: Hwnd) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd(h), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Is some app (not the desktop) covering this whole monitor, e.g. a video or game?
pub fn fullscreen_on(mon: RECT) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || matches!(class_name(fg).as_str(), "Progman" | "WorkerW") {
            return false;
        }
        // With an auto-hiding taskbar a maximized window covers the monitor too, its invisible borders included.
        // Full-screen apps drop the title bar, even the ones that stay maximized.
        if IsZoomed(fg).as_bool() && GetWindowLongPtrW(fg, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        let mut r = RECT::default();
        GetWindowRect(fg, &mut r).is_ok() && r.left <= mon.left && r.top <= mon.top && r.right >= mon.right && r.bottom >= mon.bottom
    }
}

pub fn cursor() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some((p.x, p.y))
}

// ---------- app windows ----------

pub struct AppWindow {
    pub hwnd: Hwnd,
    pub aumid: Option<String>,
    pub exe: Option<String>,
}

fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, data: LPARAM) -> BOOL {
        unsafe { (*(data.0 as *mut Vec<HWND>)).push(h) };
        TRUE
    }
    let mut v = Vec::new();
    let _ = unsafe { EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize)) };
    v
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Windows the native taskbar would show a button for, in z-order (topmost first).
pub fn app_windows() -> Vec<AppWindow> {
    let own_pid = std::process::id();
    top_level_windows()
        .into_iter()
        .filter_map(|h| unsafe {
            if !IsWindowVisible(h).as_bool() || GetWindowTextLengthW(h) == 0 || GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return None;
            }
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TOOLWINDOW.0 != 0 && ex & WS_EX_APPWINDOW.0 == 0 {
                return None;
            }
            // Suspended UWP frames and windows on other virtual desktops are cloaked.
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            if cloaked != 0 || matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == own_pid {
                return None;
            }
            let (exe, pkg_aumid) = process_info(pid);
            Some(AppWindow { hwnd: h.0 as Hwnd, aumid: window_aumid(h).or(pkg_aumid), exe })
        })
        .collect()
}

fn window_aumid(h: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let v = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        PropVariantToBSTR(&v).ok().map(|b| b.display().to_string()).filter(|s| !s.is_empty())
    }
}

/// (exe path, app ID if the process is a packaged app)
fn process_info(pid: u32) -> (Option<String>, Option<String>) {
    unsafe {
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return (None, None) };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let exe = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..len as usize]));
        let mut len = buf.len() as u32;
        let aumid = (GetApplicationUserModelId(p, &mut len, Some(PWSTR(buf.as_mut_ptr()))) == ERROR_SUCCESS)
            .then(|| String::from_utf16_lossy(&buf[..len.saturating_sub(1) as usize]));
        let _ = CloseHandle(p);
        (exe, aumid)
    }
}

pub fn foreground() -> Hwnd {
    unsafe { GetForegroundWindow() }.0 as Hwnd
}

pub fn is_visible(h: Hwnd) -> bool {
    unsafe { IsWindowVisible(hwnd(h)) }.as_bool()
}

pub fn exists(h: Hwnd) -> bool {
    unsafe { IsWindow(Some(hwnd(h))) }.as_bool()
}

pub fn activate(h: Hwnd) {
    unsafe {
        if IsIconic(hwnd(h)).as_bool() {
            let _ = ShowWindow(hwnd(h), SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd(h));
    }
}

pub fn minimize(h: Hwnd) {
    let _ = unsafe { ShowWindow(hwnd(h), SW_MINIMIZE) };
}

/// Asks a window to close, as its own × button would.
pub fn close_window(h: Hwnd) {
    let _ = unsafe { PostMessageW(Some(hwnd(h)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// What the Run key should hold to start this exe at sign-in.
fn run_command() -> Option<HSTRING> {
    std::env::current_exe().ok().map(|p| HSTRING::from(format!("\"{}\"", p.display())))
}

/// Does Windows start this exe (at its current path) when the user signs in?
pub fn autostart() -> bool {
    let mut buf = [0u16; 1024];
    let mut len = size_of_val(&buf) as u32;
    let found = unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("oxidock"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) };
    let value = &buf[..(len as usize / 2).saturating_sub(1)]; // without the trailing NUL
    found.is_ok() && run_command().is_some_and(|c| value == &*c)
}

pub fn set_autostart(on: bool) {
    unsafe {
        match run_command().filter(|_| on) {
            Some(cmd) => {
                let bytes = (cmd.len() + 1) * 2; // with the trailing NUL
                let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("oxidock"), REG_SZ.0, Some(cmd.as_ptr() as _), bytes as u32);
                // Clears an earlier "Disabled" from Task Manager's Startup apps, which would otherwise still win.
                let approved = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, approved, w!("oxidock"));
            }
            None => {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("oxidock"));
            }
        }
    }
}

pub fn exe_stem(path: &str) -> String {
    Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hole_around_the_buttons() {
        assert_eq!(hole_span((800, 1100), 60, (0, 1700), None), (740, 1160)); // centred
        assert_eq!(hole_span((800, 1100), 60, (0, 1700), Some((0, 760))), (760, 1180)); // Widgets on the left
        assert_eq!(hole_span((0, 300), 60, (0, 1700), Some((1500, 1650))), (0, 420)); // left-aligned
    }

    #[test]
    fn only_bottom_taskbars() {
        let m = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let bar = |left, top, right, bottom| at_bottom(RECT { left, top, right, bottom }, m);
        assert!(bar(0, 1020, 1920, 1080)); // shown
        assert!(bar(0, 1078, 1920, 1138)); // auto-hidden
        assert!(!bar(0, 0, 1920, 60)); // top
        assert!(!bar(0, -58, 1920, 2)); // top, auto-hidden
        assert!(!bar(0, 0, 60, 1080)); // left
        assert!(!bar(1860, 0, 1920, 1080)); // right
    }

    #[test]
    fn autostart_round_trip() {
        let exists = unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("oxidock"), RRF_RT_REG_SZ, None, None, None) }.is_ok();
        if exists {
            return; // a real "Start with Windows" setting: leave it alone
        }
        set_autostart(true);
        assert!(autostart());
        set_autostart(false);
        assert!(!autostart());
    }
}
