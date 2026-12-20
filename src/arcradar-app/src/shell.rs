//! 托盘图标、热键、弹出菜单，以及应用在叠加层之外需要的两个小对话框。
//!
//! 一切都活在创建 [`Shell`] 的那个线程上：仅消息窗口、托盘图标和热键都是线程亲和的，
//! 而 [`Shell::pump`] 是唯一分发消息的地方。窗口过程从不回调应用；它把 [`ShellEvent`]
//! 推进一个队列，由 `pump` 排空。
//!
//! 从不查找、枚举、截取或绘制别的进程的窗口，也不合成任何输入：外壳只对 Windows 送到它
//! 自己窗口的东西作出反应。

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetStockObject, GetSysColorBrush, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, COLOR_WINDOW, DEFAULT_GUI_FONT, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_GETFIRSTVISIBLELINE, EM_LINESCROLL, WC_EDITW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, VK_F1, VK_F12,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NOTIFYICONDATAW, NOTIFYICONDATAW_0, NOTIFYICON_VERSION_4, NIF_ICON,
    NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetClassInfoExW,
    GetClientRect, GetSystemMetrics, GetWindow, GetWindowLongPtrW, IsWindow, LoadCursorW,
    MessageBoxW, MoveWindow, MsgWaitForMultipleObjectsEx, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TrackPopupMenuEx, TranslateMessage, CREATESTRUCTW, GWLP_USERDATA, GW_CHILD, HICON,
    HMENU, HWND_MESSAGE, IDC_ARROW, ICONINFO, IDNO, MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST,
    MB_YESNOCANCEL, MF_BYCOMMAND, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SM_CXSMICON, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_NCCREATE, WM_NULL, WM_QUIT,
    WM_RBUTTONUP, WM_SETFONT, WM_SIZE, WNDCLASSEXW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{w, BOOL, PCWSTR};

/// 托盘图标的回调消息。
const WM_TRAY: u32 = WM_APP + 1;
/// 版本 4 的托盘回调：事件在 `LOWORD(lParam)`，图标 id 在 `HIWORD(lParam)`。
const NIN_SELECT: u32 = WM_USER + 0;
const NIN_KEYSELECT: u32 = WM_USER + 1;
const ICON_ID: u32 = 1;
const FIRST_HOTKEY_ID: i32 = 0xA100;

const MENU_PURE_DATA: usize = 1;
const MENU_INFO: usize = 2;
const MENU_EXPORT: usize = 3;
const MENU_OPEN_LOG: usize = 4;
const MENU_UPDATE: usize = 5;
const MENU_QUIT: usize = 6;

const CLASS_SHELL: PCWSTR = w!("ArcRadarShell");
const CLASS_INFO: PCWSTR = w!("ArcRadarInfo");

const WM_USER: u32 = 0x0400;
const ES_MULTILINE: i32 = 0x0004;
const ES_AUTOVSCROLL: i32 = 0x0040;
const ES_READONLY: i32 = 0x0800;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const INFO_WIDTH: i32 = 640;
const INFO_HEIGHT: i32 = 480;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleOverlay,
    TogglePanel,
    CyclePreset,
    TogglePureData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    TogglePureData,
    ShowInfo,
    ExportDiagnostics,
    OpenLog,
    UpdateAllMarkers,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    Hotkey(HotkeyAction),
    Command(Command),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstRunChoice {
    Overlay,
    PureData,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeySpec {
    pub action: HotkeyAction,
    pub combo: String,
}

impl HotkeySpec {
    pub fn new(action: HotkeyAction, combo: &str) -> Self {
        Self {
            action,
            combo: combo.to_owned(),
        }
    }
}

/// 托盘着色：空闲为灰，地图锁定为绿，纯资料为蓝，降级为琥珀色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tint {
    Idle,
    Locked,
    PureData,
    Degraded,
}

impl Tint {
    const ALL: [Tint; 4] = [Tint::Idle, Tint::Locked, Tint::PureData, Tint::Degraded];

    fn index(self) -> usize {
        match self {
            Tint::Idle => 0,
            Tint::Locked => 1,
            Tint::PureData => 2,
            Tint::Degraded => 3,
        }
    }

    /// 圆环的直通（未预乘）sRGB 颜色。
    fn rgb(self) -> (u32, u32, u32) {
        match self {
            Tint::Idle => (0x9A, 0xA0, 0xA6),
            Tint::Locked => (0x3D, 0xD6, 0x7A),
            Tint::PureData => (0x4F, 0xA3, 0xFF),
            Tint::Degraded => (0xFF, 0xB0, 0x2E),
        }
    }
}

struct Icons {
    small: [Option<HICON>; 4],
    large: [Option<HICON>; 4],
}

impl Icons {
    fn get(&self, tint: Tint, small: bool) -> Option<HICON> {
        let set = if small { &self.small } else { &self.large };
        set[tint.index()]
    }
}

impl Drop for Icons {
    fn drop(&mut self) {
        for icon in self.small.iter().chain(self.large.iter()).flatten() {
            // SAFETY: 每个图标都是 `CreateIconIndirect` 只交给本结构的句柄。
            let _ = unsafe { DestroyIcon(*icon) };
        }
    }
}

struct Hotkey {
    id: i32,
}

/// 在 `hwnd` 上注册 `specs`，把注册成功的追加到 `registered`、对应的动作追加到 `actions`。
/// 返回没能注册的组合键，顺序与给出时一致。
///
/// id 是连续的，中间不留空：窗口过程按 `id - FIRST_HOTKEY_ID` 查动作，所以一个跳过了
/// 注册失败的 id 会触发错误的动作，或者什么都不触发。
fn register_hotkeys(
    hwnd: HWND,
    registered: &mut Vec<Hotkey>,
    actions: &mut Vec<HotkeyAction>,
    specs: &[HotkeySpec],
) -> Vec<String> {
    let mut failed = Vec::new();
    for spec in specs {
        let Some((modifiers, vk)) = parse_combo(&spec.combo) else {
            failed.push(format!("{}（无法解析）", spec.combo));
            continue;
        };
        let id = FIRST_HOTKEY_ID + registered.len() as i32;
        // SAFETY: `hwnd` 有效且属于本线程，也就是泵送其消息的那个线程。
        let ok = unsafe {
            RegisterHotKey(
                Some(hwnd),
                id,
                HOT_KEY_MODIFIERS(modifiers | MOD_NOREPEAT.0),
                vk,
            )
            .is_ok()
        };
        if ok {
            registered.push(Hotkey { id });
            actions.push(spec.action);
        } else {
            failed.push(spec.combo.clone());
        }
    }
    failed
}

/// 窗口过程与所有者共享的状态。只有窗口所在的线程会碰它。
struct Shared {
    events: Arc<Mutex<Vec<ShellEvent>>>,
    hotkeys: Vec<HotkeyAction>,
    pure_data: bool,
}

impl Shared {
    fn push(&self, event: ShellEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }
}

/// 托盘图标、热键，以及同时拥有两者的仅消息窗口。
pub struct Shell {
    hwnd: HWND,
    events: Arc<Mutex<Vec<ShellEvent>>>,
    /// 与窗口同生共死；窗口过程通过 `GWLP_USERDATA` 读取它。
    shared: Box<Shared>,
    hotkeys: Vec<Hotkey>,
    failed_hotkeys: Vec<String>,
    icons: Icons,
    /// 托盘是否显示 16 px 图标（false：显示 32 px 的，用于高 DPI 任务栏）。
    small_icon: bool,
    tint: Tint,
    tip: Vec<u16>,
    info_windows: Mutex<Vec<HWND>>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// 把 `text` 拷进定长、以 NUL 结尾的托盘字段，放不下的部分丢弃。
fn fill_field(field: &mut [u16], text: &str) {
    let capacity = field.len();
    let mut units = text.encode_utf16();
    let mut len = 0;
    for slot in field.iter_mut() {
        match units.next() {
            Some(unit) if len + 1 < capacity => {
                *slot = unit;
                len += 1;
            }
            _ => break,
        }
    }
    field[len..].fill(0);
}

/// `GET_X_LPARAM`：打包坐标点里的带符号低字。
fn low_word(value: usize) -> i32 {
    (value as u32 as u16) as i16 as i32
}

/// `GET_Y_LPARAM`：打包坐标点里的带符号高字。
fn high_word(value: usize) -> i32 {
    ((value as u32) >> 16) as i16 as i32
}

fn instance() -> Result<windows::Win32::Foundation::HINSTANCE, String> {
    // SAFETY: 没有参数；该调用只读取进程自己的模块列表。
    unsafe { GetModuleHandleW(None) }
        .map(windows::Win32::Foundation::HINSTANCE::from)
        .map_err(|e| format!("GetModuleHandleW failed: {e}"))
}

fn class_registered(class: PCWSTR) -> bool {
    let Ok(module) = instance() else {
        return false;
    };
    let mut probe = WNDCLASSEXW::default();
    // SAFETY: `probe` 是只由该调用填充的局部变量；`class` 是静态宽字符串。
    unsafe { GetClassInfoExW(Some(module), class, &mut probe).is_ok() }
}

fn register_class(class: PCWSTR, proc: WNDPROC) -> Result<(), String> {
    let module = instance()?;
    // SAFETY: 没有参数；该调用只读取进程自己的资源。
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }
        .map_err(|e| format!("LoadCursorW failed: {e}"))?;
    let class_struct = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc,
        hInstance: module,
        hCursor: cursor,
        // SAFETY: 没有参数；该画刷是系统对象，窗口从不拥有也不释放它。
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: 类结构体及其中的每个字符串都比这次调用活得久。
    let atom = unsafe { RegisterClassExW(&class_struct) };
    // 同一进程里的第二个 `Shell` 会重复注册一个已经存在的类。
    if atom == 0 && !class_registered(class) {
        return Err(format!(
            "RegisterClassExW failed: {}",
            windows::core::Error::from_thread()
        ));
    }
    Ok(())
}

fn command_of(id: u32) -> Option<Command> {
    Some(match id as usize {
        MENU_PURE_DATA => Command::TogglePureData,
        MENU_INFO => Command::ShowInfo,
        MENU_EXPORT => Command::ExportDiagnostics,
        MENU_OPEN_LOG => Command::OpenLog,
        MENU_UPDATE => Command::UpdateAllMarkers,
        MENU_QUIT => Command::Quit,
        _ => return None,
    })
}

/// 构建托盘菜单但不显示它。句柄归调用方所有，由调用方销毁。
pub fn build_menu(pure_data: bool) -> Result<HMENU, String> {
    // SAFETY: 都是按文档参数调用的普通菜单函数；宽字符串标签都比这些调用活得久。
    unsafe {
        let menu = CreatePopupMenu().map_err(|e| format!("CreatePopupMenu failed: {e}"))?;
        let items = [
            (MENU_PURE_DATA, "仅显示数据（不显示叠加层）"),
            (MENU_INFO, "显示状态"),
            (0, ""),
            (MENU_EXPORT, "导出诊断信息"),
            (MENU_OPEN_LOG, "打开日志"),
            (MENU_UPDATE, "更新全部点位"),
            (0, ""),
            (MENU_QUIT, "退出"),
        ];
        for (id, label) in items {
            let label = wide(label);
            let result = if id == 0 {
                AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())
            } else {
                AppendMenuW(menu, MF_STRING, id, PCWSTR::from_raw(label.as_ptr()))
            };
            if let Err(e) = result {
                let _ = DestroyMenu(menu);
                return Err(format!("AppendMenuW failed: {e}"));
            }
        }
        let state = if pure_data { MF_CHECKED } else { MF_UNCHECKED };
        CheckMenuItem(menu, MENU_PURE_DATA as u32, (MF_BYCOMMAND | state).0);
        Ok(menu)
    }
}

unsafe fn show_menu(hwnd: HWND, shared: &Shared, x: i32, y: i32) {
    let Ok(menu) = build_menu(shared.pure_data) else {
        return;
    };
    // SAFETY: `menu` 是有效的弹出菜单，在下面的 `DestroyMenu` 之前归本函数所有。
    unsafe {
        // 用户点别处时菜单必须随窗口一起关闭，所以先把窗口置到前台，并在菜单之后补发一条
        // 消息，免得它的消息循环卡住。
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            x,
            y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if let Some(command) = command_of(chosen.0 as u32) {
            shared.push(ShellEvent::Command(command));
        }
    }
}

unsafe extern "system" fn shell_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: 在窗口自己的线程上运行；`GWLP_USERDATA` 是 `Shell::create` 存进去的盒装
    // `Shared`，它一直活到窗口被销毁，而 `WM_NCCREATE` 先于任何其它消息、也先于 `create`
    // 返回之前到达。
    unsafe {
        if msg == WM_NCCREATE {
            let create = lparam.0 as *const CREATESTRUCTW;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*create).lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let shared = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        if shared.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_TRAY => {
                match (lparam.0 as u32) & 0xFFFF {
                    NIN_SELECT | NIN_KEYSELECT | WM_CONTEXTMENU | WM_LBUTTONUP | WM_RBUTTONUP => {
                        show_menu(hwnd, &*shared, low_word(wparam.0), high_word(wparam.0));
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                let index = (wparam.0 as u32).wrapping_sub(FIRST_HOTKEY_ID as u32) as usize;
                if let Some(action) = (&(*shared).hotkeys).get(index) {
                    (*shared).push(ShellEvent::Hotkey(*action));
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                if let Some(command) = command_of((wparam.0 as u32) & 0xFFFF) {
                    (*shared).push(ShellEvent::Command(command));
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn info_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: 在窗口自己的线程上做普通的窗口过程分发。
    unsafe {
        match msg {
            WM_SIZE => {
                if let Ok(edit) = GetWindow(hwnd, GW_CHILD) {
                    let mut rect = RECT::default();
                    if GetClientRect(hwnd, &mut rect).is_ok() {
                        let _ = MoveWindow(
                            edit,
                            0,
                            0,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                            true,
                        );
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// 画在透明 32-bpp ARGB 位图上的圆环，用代码绘制：没有图片文件，也没有资源。
unsafe fn make_icon(size: i32, tint: Tint) -> Option<HICON> {
    let (red, green, blue) = tint.rgb();
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: size,
        biHeight: -size, // 负高度：各行自上而下排列
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: 两张位图都是为这次调用创建的，并在函数返回前删除；图标由
    // `CreateIconIndirect` 从它们拷贝出来，后者不取得所有权。
    unsafe {
        let colour = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ::from(colour));
            return None;
        }
        // 1-bpp 掩膜，全零：透明与否只由 alpha 通道决定。
        let mask_row = (size as usize).div_ceil(32) * 4;
        let mask_bits = vec![0u8; mask_row * size as usize];
        let mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr().cast()));
        if mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ::from(colour));
            return None;
        }
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
        let centre = (size as f32 - 1.0) / 2.0;
        let outer = centre - 0.5;
        let inner = outer - (size as f32 * 0.2).max(1.5);
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - centre;
                let dy = y as f32 - centre;
                let distance = (dx * dx + dy * dy).sqrt();
                // 圆环的内缘和外缘各做一像素的抗锯齿。
                let cover = (outer - distance + 0.5).clamp(0.0, 1.0)
                    * (distance - inner + 0.5).clamp(0.0, 1.0);
                let alpha = (cover * 255.0 + 0.5) as u32;
                // 预乘，ARGB DIB 必须是预乘的。
                pixels[(y * size + x) as usize] = alpha << 24
                    | (alpha * red / 255) << 16
                    | (alpha * green / 255) << 8
                    | (alpha * blue / 255);
            }
        }
        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: colour,
        };
        let icon = CreateIconIndirect(&icon_info).ok();
        let _ = DeleteObject(HGDIOBJ::from(colour));
        let _ = DeleteObject(HGDIOBJ::from(mask));
        icon
    }
}

impl Shell {
    /// 创建隐藏窗口、添加托盘图标并注册热键。
    ///
    /// 注册不了的热键 —— 被别的进程占用，或本模块拒绝的组合键 —— 不会让这次调用失败：
    /// 它会被记录下来并由 [`Shell::failed_hotkeys`] 报告，外壳在没有它的情况下照常运行。
    pub fn create(app_name: &str, hotkeys: &[HotkeySpec], pure_data: bool) -> Result<Self, String> {
        register_class(CLASS_SHELL, Some(shell_wndproc))?;
        register_class(CLASS_INFO, Some(info_wndproc))?;

        let mut shared = Box::new(Shared {
            events: Arc::new(Mutex::new(Vec::new())),
            hotkeys: Vec::new(),
            pure_data,
        });
        let shared_ptr: *mut Shared = &mut *shared;
        let module = instance()?;
        let title = wide(app_name);
        // SAFETY: 两个类都已在上面注册，`title` 比这次调用活得久；`lpParam` 是盒装的 `Shared`，
        // 它比窗口活得久，因为 `Drop` 会先销毁窗口。
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS_SHELL,
                PCWSTR::from_raw(title.as_ptr()),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module),
                Some(shared_ptr as *const c_void),
            )
        }
        .map_err(|e| format!("CreateWindowExW failed: {e}"))?;

        let mut icons = Icons {
            small: [None; 4],
            large: [None; 4],
        };
        // SAFETY: 只是按着色表做纯计算；这里创建的每个句柄都归 `icons` 所有，后者在下面的
        // 错误路径和 drop 时销毁它们。
        unsafe {
            for tint in Tint::ALL {
                icons.small[tint.index()] = make_icon(16, tint);
                icons.large[tint.index()] = make_icon(32, tint);
            }
        }
        // SAFETY: 没有参数；读这个度量只是为了选托盘图标的尺寸。
        let small_icon = unsafe { GetSystemMetrics(SM_CXSMICON) } <= 16;
        let tint = if pure_data { Tint::PureData } else { Tint::Idle };
        let Some(icon) = icons.get(tint, small_icon) else {
            // SAFETY: `hwnd` 是本线程的有效窗口。
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err("CreateIconIndirect failed for every tray icon".to_owned());
        };

        // SAFETY: `hwnd` 有效，`icon` 是本结构拥有的句柄，提示文字在调用返回前被拷进结构体。
        let added = unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: ICON_ID,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                ..Default::default()
            };
            fill_field(&mut data.szTip, app_name);
            Shell_NotifyIconW(NIM_ADD, &data).as_bool()
        };
        if !added {
            // SAFETY: `hwnd` 是本线程的有效窗口。
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(format!(
                "Shell_NotifyIconW(NIM_ADD) failed: {}",
                windows::core::Error::from_thread()
            ));
        }
        // SAFETY: 与上面相同的结构体，只是把超时换成了版本号。
        unsafe {
            let data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: ICON_ID,
                Anonymous: NOTIFYICONDATAW_0 {
                    uVersion: NOTIFYICON_VERSION_4,
                },
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
        }

        let mut registered = Vec::new();
        let failed = register_hotkeys(hwnd, &mut registered, &mut shared.hotkeys, hotkeys);

        Ok(Self {
            hwnd,
            events: Arc::clone(&shared.events),
            shared,
            hotkeys: registered,
            failed_hotkeys: failed,
            icons,
            small_icon,
            tint,
            tip: title,
            info_windows: Mutex::new(Vec::new()),
        })
    }

    /// 没能注册的组合键，顺序与给出时一致。
    pub fn failed_hotkeys(&self) -> Vec<String> {
        self.failed_hotkeys.clone()
    }

    /// 配置变化后重新注册热键。旧热键先释放，所以配置里已经没有的组合键不再触发。返回
    /// 没能注册的组合键，顺序与给出时一致。
    pub fn set_hotkeys(&mut self, specs: &[HotkeySpec]) -> Vec<String> {
        // SAFETY: 每个 id 都是本外壳在本线程、在它自己有效的窗口上注册的。
        unsafe {
            for hotkey in &self.hotkeys {
                let _ = UnregisterHotKey(Some(self.hwnd), hotkey.id);
            }
        }
        self.hotkeys.clear();
        self.shared.hotkeys.clear();
        let failed = register_hotkeys(self.hwnd, &mut self.hotkeys, &mut self.shared.hotkeys, specs);
        self.failed_hotkeys = failed.clone();
        failed
    }

    /// 最多等 `timeout_ms` 毫秒等一条消息，分发队列里的全部消息，并返回窗口过程在此期间
    /// 产生的事件。
    pub fn pump(&mut self, timeout_ms: u32) -> Vec<ShellEvent> {
        // SAFETY: 不等待任何句柄，只等本线程自己的消息队列。
        let _ = unsafe {
            MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        // SAFETY: `msg` 是局部变量，`PeekMessageW` 会在它被使用前填好；每条消息都在本线程
        // 分发，本线程就是拥有该窗口和这些热键的线程。
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::mem::take(
            &mut *self
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn modify_icon(&mut self, flags: windows::Win32::UI::Shell::NOTIFY_ICON_DATA_FLAGS) -> bool {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: flags,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icons.get(self.tint, self.small_icon).unwrap_or_default(),
            ..Default::default()
        };
        for (slot, unit) in data.szTip.iter_mut().zip(self.tip.iter()) {
            *slot = *unit;
        }
        // SAFETY: `data` 是本线程栈上完全初始化的结构体，窗口句柄有效；外壳会在返回前把
        // 提示文字从它里面拷走。
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() }
    }

    /// 托盘提示文字；过长的状态会被截到提示字段能放下的长度。
    pub fn set_status(&mut self, text: &str) {
        self.tip = wide(text);
        self.modify_icon(NIF_TIP | NIF_SHOWTIP);
    }

    /// 记录纯资料标志（菜单里的勾选）并给图标着色。
    pub fn set_pure_data(&mut self, on: bool) {
        self.shared.pure_data = on;
        let tint = if on { Tint::PureData } else { Tint::Idle };
        if tint != self.tint {
            self.set_tint(tint);
        }
    }

    /// 托盘着色：空闲为灰，地图锁定为绿，纯资料为蓝，降级为琥珀色。
    pub fn set_tint(&mut self, tint: Tint) {
        self.tint = tint;
        self.modify_icon(NIF_ICON);
    }

    pub fn tint(&self) -> Tint {
        self.tint
    }

    /// 以当前状态为标题的气泡通知。
    pub fn notify(&mut self, text: &str) {
        let title = String::from_utf16_lossy(&self.tip[..self.tip.len().saturating_sub(1)]);
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        fill_field(&mut data.szInfo, text);
        fill_field(&mut data.szInfoTitle, &title);
        // SAFETY: `data` 是本线程栈上完全初始化的结构体；外壳会在返回前把两个字符串都拷走。
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// 首次运行提示：风险说明，然后让用户选叠加层还是纯资料。
    ///
    /// 用的是普通消息框，不是任务对话框：`TaskDialogIndirect` 在版本 6 的通用控件里，只有
    /// 应用程序清单才能启用它，而加载器解析不了的导入项会在 `main` 之前就让进程停掉。
    /// 「是」是叠加层，「否」是纯资料，「取消」保持默认（叠加层）。
    pub fn show_first_run(&self) -> Result<FirstRunChoice, String> {
        let title = wide("ArcRadar");
        let text = wide(
            "ArcRadar 只读取屏幕像素和公开地图数据，不读游戏内存、不注入、不模拟键鼠。\n\n\
             腾讯 ACE 对「后台运行的与游戏相关的第三方软件」没有公开表态，是否允许由官方判定，\
             本工具不保证零风险。\n\n\
             游戏必须以无边框或窗口化全屏运行，独占全屏下叠加层不可见。\n\n\
             本程序没有数字签名：Windows 首次运行会显示「Windows 已保护你的电脑」，\
             点「更多信息」→「仍要运行」。\n\n\
             是：叠加层（在游戏画面上显示标记）\n\
             否：纯资料模式（不截屏、不叠加，只在后台计算）\n\
             取消：稍后决定（默认叠加层）\n\n\
             地图与点位数据 © MetaForge — https://metaforge.app/arc-raiders\n\
             图标字形来自 game-icons.net（CC BY 3.0），作者见随包的 CREDITS-icons.txt",
        );
        // SAFETY: 两个字符串都是以 NUL 结尾的缓冲区，比这次模态调用活得久；消息框没有属主
        // 窗口，所以它会出现在最前面的任何东西之上，游戏也包括在内。
        let answer = unsafe {
            MessageBoxW(
                None,
                PCWSTR::from_raw(text.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                MB_YESNOCANCEL | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
            )
        };
        Ok(if answer == IDNO {
            FirstRunChoice::PureData
        } else {
            FirstRunChoice::Overlay
        })
    }

    /// 归外壳所有的非模态只读文本窗口。
    pub fn show_info(&self, title: &str, text: &str) {
        let Ok(module) = instance() else {
            return;
        };
        let title = wide(title);
        // SAFETY: 该类已在 `create` 里注册；属主是外壳的有效窗口，`title` 比这次调用活得久。
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS_INFO,
                PCWSTR::from_raw(title.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE,
                0,
                0,
                INFO_WIDTH,
                INFO_HEIGHT,
                Some(self.hwnd),
                None,
                Some(module),
                None,
            )
        };
        let Ok(window) = window else {
            return;
        };
        // 多行编辑控件只认 CRLF 换行；而传进来的文本用的是 `\n`。
        let body = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
        // SAFETY: `window` 是刚创建的窗口，编辑控件是它的子窗口，所以两者同生共死；`body`
        // 比拷贝它的那个调用活得久。
        unsafe {
            let edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                WC_EDITW,
                PCWSTR::null(),
                WINDOW_STYLE(
                    (WS_CHILD | WS_VISIBLE | WS_VSCROLL).0
                        | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
                ),
                0,
                0,
                INFO_WIDTH,
                INFO_HEIGHT,
                Some(window),
                None,
                Some(module),
                None,
            );
            if let Ok(edit) = edit {
                let font = GetStockObject(DEFAULT_GUI_FONT);
                SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
                // 默认的编辑控件会限制文本长度；信息窗口要把它拿到的全部显示出来。
                SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = SetWindowTextW(edit, PCWSTR::from_raw(body.as_ptr()));
            }
            let _ = ShowWindow(window, SW_SHOWNORMAL);
        }
        let mut windows = self
            .info_windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: 除了句柄没有别的参数；过期的句柄只会让调用回答「否」。
        windows.retain(|&hwnd| unsafe { IsWindow(Some(hwnd)).as_bool() });
        windows.push(window);
    }

    /// 是否还有信息窗口开着，调用方可以据此跳过拼装文本。
    pub fn has_info_windows(&self) -> bool {
        let mut windows = self
            .info_windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // 信息窗口在用户关闭之前是真实的窗口；关闭后句柄会回答「否」，可以在这里丢掉，
        // 而不是留在列表里。
        windows.retain(|&hwnd| unsafe { IsWindow(Some(hwnd)).as_bool() });
        !windows.is_empty()
    }

    /// 替换每个打开着的信息窗口里的文本，保持用户原来滚动到的位置。
    ///
    /// 窗口里显示的是倒计时，所以只在打开时取一次快照的话，窗口开着的时候内容就过期了。
    /// 对编辑控件调用 `SetWindowTextW` 会把光标重置到顶部；所以先读出首个可见行，替换后再
    /// 恢复，这样阅读位置不会跳。
    pub fn refresh_info(&self, text: &str) {
        let body = wide(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
        let mut windows = self
            .info_windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        windows.retain(|&hwnd| unsafe { IsWindow(Some(hwnd)).as_bool() });
        for &hwnd in windows.iter() {
            // SAFETY: `hwnd` 是本模块创建的有效信息窗口；它的子窗口是 `show_info` 里创建的
            // 编辑控件，与窗口同生共死。
            unsafe {
                let Ok(edit) = GetWindow(hwnd, GW_CHILD) else {
                    continue;
                };
                let first = SendMessageW(edit, EM_GETFIRSTVISIBLELINE, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = SetWindowTextW(edit, PCWSTR::from_raw(body.as_ptr()));
                let first = first.0 as isize;
                if first > 0 {
                    let _ = SendMessageW(edit, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(first)));
                }
            }
        }
    }

    /// 关闭信息窗口，并用一条退出消息唤醒消息循环。
    pub fn quit(&self) {
        let windows = std::mem::take(
            &mut *self
                .info_windows
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        // SAFETY: 每个窗口都是本模块在本线程创建的。
        unsafe {
            for hwnd in windows {
                let _ = DestroyWindow(hwnd);
            }
            PostQuitMessage(0);
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // SAFETY: 每个句柄都是本模块在本线程创建的，而 `Shell` 不是 `Send`，所以 `Drop` 在
        // 该线程上运行；窗口最后销毁，在它拥有的所有东西之后。
        unsafe {
            let data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: ICON_ID,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            for hotkey in &self.hotkeys {
                let _ = UnregisterHotKey(Some(self.hwnd), hotkey.id);
            }
            for hwnd in self
                .info_windows
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain(..)
            {
                let _ = DestroyWindow(hwnd);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// `combo` 的修饰键与虚拟键码；若不是本应用可以注册的组合键，则返回 `None`。
///
/// 接受 `F1`..`F24`、`A`..`Z`、`0`..`9`，以及任意顺序、用 `+` 分隔的修饰键 `Ctrl`、`Shift`、
/// `Alt`。`F12` 和 `Win` 修饰键永远不会返回：前者归调试器，后者归系统外壳。`MOD_NOREPEAT`
/// 由调用方加上。
pub fn parse_combo(combo: &str) -> Option<(u32, u32)> {
    let mut modifiers = 0u32;
    let mut key = None;
    for part in combo.split('+') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let upper = part.to_ascii_uppercase();
        let bit = match upper.as_str() {
            "CTRL" | "CONTROL" => MOD_CONTROL.0,
            "SHIFT" => MOD_SHIFT.0,
            "ALT" => MOD_ALT.0,
            "WIN" | "WINDOWS" | "SUPER" | "META" => return None,
            _ => 0,
        };
        if bit != 0 {
            if modifiers & bit != 0 {
                return None; // 同一个修饰键出现两次
            }
            modifiers |= bit;
            continue;
        }
        if key.is_some() {
            return None; // 两个按键
        }
        let vk = if let Some(digits) = upper.strip_prefix('F') {
            let number: u32 = digits.parse().ok()?;
            if digits.len() > 2 || digits.starts_with('0') || number > 24 {
                return None;
            }
            u32::from(VK_F1.0) + number - 1
        } else if upper.len() == 1 {
            match upper.as_bytes()[0] {
                byte @ (b'A'..=b'Z' | b'0'..=b'9') => u32::from(byte),
                _ => return None,
            }
        } else {
            return None;
        };
        if vk == u32::from(VK_F12.0) {
            return None;
        }
        key = Some(vk);
    }
    key.map(|vk| (modifiers, vk))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::MOD_WIN;

    #[test]
    fn parses_keys_and_modifiers_in_any_order() {
        assert_eq!(parse_combo("F9"), Some((0, 0x78)));
        assert_eq!(parse_combo("f24"), Some((0, 0x87)));
        assert_eq!(
            parse_combo("Ctrl+Shift+F9"),
            Some((MOD_CONTROL.0 | MOD_SHIFT.0, 0x78))
        );
        assert_eq!(
            parse_combo("shift+ctrl+f9"),
            Some((MOD_CONTROL.0 | MOD_SHIFT.0, 0x78))
        );
        assert_eq!(parse_combo("Alt + A"), Some((MOD_ALT.0, 0x41)));
        assert_eq!(parse_combo("Ctrl+7"), Some((MOD_CONTROL.0, 0x37)));
        assert_eq!(parse_combo("z"), Some((0, 0x5A)));
    }

    #[test]
    fn refuses_reserved_and_malformed_combos() {
        for bad in [
            "",
            "F12",
            "Ctrl+F12",
            "Win+A",
            "Ctrl+Win+A",
            "F0",
            "F09",
            "F25",
            "F",
            "F9+F10",
            "Ctrl+Ctrl+A",
            "Ctrl+",
            "+A",
            "Ctrl+Shift",
            "Ctrl+;",
            "Control+Shift+Alt+Shift+A",
            "Esc",
        ] {
            assert_eq!(parse_combo(bad), None, "{bad} should be refused");
        }
    }

    #[test]
    fn modifiers_never_carry_norepeat_or_win() {
        let (modifiers, _) = parse_combo("Ctrl+Shift+F9").unwrap();
        assert_eq!(modifiers & MOD_NOREPEAT.0, 0);
        assert_eq!(modifiers & MOD_WIN.0, 0);
    }

    #[test]
    fn every_command_id_maps_back_to_its_command() {
        for id in [
            MENU_PURE_DATA,
            MENU_INFO,
            MENU_EXPORT,
            MENU_OPEN_LOG,
            MENU_UPDATE,
            MENU_QUIT,
        ] {
            assert!(command_of(id as u32).is_some(), "{id} has no command");
        }
        assert_eq!(command_of(0), None);
        assert_eq!(command_of(99), None);
    }
}
