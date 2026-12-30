//! 置顶且鼠标穿透的叠加层：用 Direct2D 绘制的 DirectComposition 交换链。
//!
//! 该窗口从不获取焦点，从不接收鼠标输入，也不被 DWM 重定向
//! （`WS_EX_NOREDIRECTIONBITMAP`），所以在没有内容可画时它不占用合成器任何开销。
//!
//! 每一帧都由同一个 `ID2D1DeviceContext3` 绘制：面板画成圆角矩形，精灵画成徽标位图
//! （参见 [`crate::badge`]），文字通过缓存的 DirectWrite 布局绘制。只有场景内容发生变化时
//! 才呈现一帧。
//!
//! 精灵用 `DrawBitmap` 绘制，每个精灵一次调用，位图尺寸就是精灵显示时的尺寸。
//! `ID2D1SpriteBatch` 本可以一次调用画完所有精灵，但在本机上，任何一次 `DrawSpriteBatch`
//! —— 即使精灵数为零、画在屏外目标上、用通过 `ID2D1Device3` 创建的设备上下文 —— 都会让
//! 这一帧的 `EndDraw` 以 `D2DERR_WRONG_STATE` 失败，而同一目标上对同一位图调用
//! `DrawBitmap` 却能成功。一帧最多绘制 700 个标记。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

use arcradar_core::engine::SelfCapture;
use arcradar_core::layout::Rect;
use windows::Win32::Foundation::{CloseHandle, COLORREF, HANDLE, HWND, LPARAM, POINT, RECT, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DeviceContext3, ID2D1Factory1, ID2D1Image, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1_UNIT_MODE_PIXELS,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    IDXGISwapChain2, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, GetWindowRect,
    LoadCursorW, RegisterClassExW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW,
    CS_HREDRAW, CS_VREDRAW, GWL_EXSTYLE, GWLP_USERDATA, HCURSOR, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST,
    IDC_ARROW, LWA_ALPHA, MA_NOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WNDCLASSEXW, WNDPROC,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use windows::core::{w, Interface, PCWSTR};

use crate::badge::{self, Badges};

/// 一个精灵：一个标记徽标，或计数后面的圆点。由 [`crate::badge`] 绘制。
pub use crate::badge::Sprite;

/// 一个填充的圆角矩形（面板背景、提示框背景）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub radius: f32,
    pub color: [u8; 3],
    pub alpha: f32,
}

/// 一个描边的圆角矩形：发丝线边框、选中的胶囊。描边以矩形边线为中心，所以必须完全落在
/// 窗口内的边框要向内收半个 `width`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub radius: f32,
    pub color: [u8; 3],
    pub alpha: f32,
    /// 粗细，单位为显示器像素。
    pub width: f32,
}

/// 一行文字；(x, y) 是行框的左上角，`size` 是字号，单位为显示器像素。
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub color: [u8; 3],
    pub bold: bool,
    pub text: String,
}

/// 一帧里绘制的全部内容，按绘制顺序：先是面板，再是描边，再是精灵，再是文字，最后是盖在
/// 精灵之上的面板和文字。
///
/// `over_panels` 和 `over_texts` 用于必须保持可读、即使落在标记上也不能被遮住的内容：
/// 悬停提示框，它画在鼠标所在位置，所以经常压在别的标记徽标上面。把它当普通面板时，
/// 它被画在徽标下面，会被徽标盖住。
///
/// 坐标是相对场景原点（目标输出左上角）的显示器像素。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub panels: Vec<Panel>,
    pub strokes: Vec<Stroke>,
    pub sprites: Vec<Sprite>,
    pub texts: Vec<Text>,
    pub over_panels: Vec<Panel>,
    pub over_texts: Vec<Text>,
}

/// 面板使用的字体；字体族里缺的字形由 DirectWrite 回退补上。
const FONT: PCWSTR = PCWSTR(w!("Microsoft YaHei UI").as_ptr());
/// 缓存被丢弃并重建之前保留的布局数量。徽标会重复，面板文字不会。
const LAYOUT_CACHE: usize = 2048;
/// 最多告知引擎的精灵数量。
const REPORTED_SPRITES: usize = arcradar_core::engine::MAX_SPRITES;

/// 标明这是两个窗口中的哪一个。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// 覆盖整个输出的标记层：置顶、分层，从不接收输入。
    Markers,
    /// 工具栏：盖在工具栏矩形上的小窗口，接收落在它上面的点击。
    Toolbar,
    /// 常驻事件悬浮窗：默认锁定（点击穿透），解锁后接收点击与拖动。
    EventHud,
}

/// 工具栏 / 事件悬浮窗窗口过程需要的数据。指针存放在窗口的 `GWLP_USERDATA` 里，
/// 由拥有该窗口的线程读取。
struct Clicks {
    /// 以窗口坐标表示的点击位置，由应用取走。
    queue: Arc<Mutex<Vec<(i32, i32)>>>,
    /// 解锁后的拖动产生的最新桌面左上角坐标，由应用取走并持久化。
    moves: Arc<Mutex<Vec<(i32, i32)>>>,
    /// 按钮是否是在该窗口上按下的。
    pressed: AtomicBool,
    /// 本次按下是否已构成拖动（超过 4 像素阈值）；是则抬起时不算点击。
    dragging: AtomicBool,
    /// 悬浮窗是否处于解锁态（仅 `Layer::EventHud` 使用）。锁定时返回 `HTTRANSPARENT`。
    unlocked: AtomicBool,
    /// 可见卡片内容高度（像素）：固定窗口高出它的透明尾部的鼠标命中也返回 HTTRANSPARENT。
    content_h: AtomicI32,
    /// 按下时的桌面光标坐标。
    press_cursor: std::cell::Cell<(i32, i32)>,
    /// 按下时的窗口桌面左上角。
    press_win: std::cell::Cell<(i32, i32)>,
}

pub struct Overlay {
    pub hwnd: HWND,
    /// 窗口在桌面上的位置与大小。
    pub rect: RECT,
    /// 场景 (0, 0) 在桌面上的位置：目标输出的左上角。
    origin: (i32, i32),
    /// 工具栏的点击状态；标记层为 `None`。窗口过程通过 `GWLP_USERDATA` 读取它，
    /// 所以它的生命周期与窗口相同。
    clicks: Option<Box<Clicks>>,
    swap: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    dc: ID2D1DeviceContext3,
    dwrite: IDWriteFactory,
    /// 交换链的帧延迟可等待对象：合成器准备好接收下一帧时它被置位。交换链创建时没带该
    /// 标志则为 `None`。
    latency: Option<HANDLE>,
    /// 询问过它是否就绪的帧数，以及它尚未就绪的帧数。
    pub latency_waits: u64,
    pub latency_skips: u64,
    /// 到目前为止绘制过的徽标位图，按显示内容索引。
    badges: Badges,
    /// 纯色画刷，按直通 RGBA 索引（alpha 量化到 8 位）。
    brushes: HashMap<[u8; 4], ID2D1SolidColorBrush>,
    /// 文本格式，按字号的位表示和字重索引。
    formats: HashMap<(u32, bool), IDWriteTextFormat>,
    /// 文本布局，按字符串、字号的位表示和字重索引。
    layouts: HashMap<(String, u32, bool), IDWriteTextLayout>,
    /// 实际呈现的帧数。`render` 只在内容变化时才呈现。
    pub presents: u64,
    pub redraws_skipped: u64,
    last_version: Option<u64>,
    last_rects: SelfCapture,
    offscreen: bool,
    /// 事件悬浮窗独立显隐：与 `offscreen`（地图关闭时的屏外停放）完全无关。
    hud_hidden: bool,
    /// 事件悬浮窗当前窗口不透明度（0..=255，供锁定/解锁样式切换后恢复）。
    hud_alpha: u8,
}

/// 叠加层对 `WM_NCHITTEST` 一律回答 `HTTRANSPARENT`，这才是让鼠标输入穿透到下层窗口的
/// 真正原因：单靠 `WS_EX_TRANSPARENT` 只影响绘制顺序，点击的路由由系统命中测试决定。
unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    if msg == WM_NCHITTEST {
        return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// 窗口没有内容可显示时停放的位置：虚拟桌面之外。
const OFFSCREEN_X: i32 = -32000;

/// 销毁窗口，除非创建它的构造函数已将其解除。
struct WindowGuard(HWND);

impl Drop for WindowGuard {
    fn drop(&mut self) {
        // SAFETY: 该守卫只为本线程创建且仍拥有的窗口而存在。
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// 工具栏窗口：只接收落在它上面的点击，别的什么都不做。
///
/// `WM_MOUSEACTIVATE` 回答 `MA_NOACTIVATE`，文档对它的定义是「不激活窗口，也不丢弃该鼠标
/// 消息」：游戏保持焦点，点击照常送达。点击不会被转发到任何地方。
///
/// 只有当按钮是在本窗口上按下的，抬起才算数。鼠标被按下时所在的窗口捕获，所以在别处
/// 按下的消息不会到这里；一次在工具栏上方结束的地图拖动会抬起一个从未在它上面按下的按钮。
unsafe extern "system" fn toolbar_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> windows::Win32::Foundation::LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = lparam.0 as *const CREATESTRUCTW;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*create).lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let clicks = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Clicks;
        if clicks.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_MOUSEACTIVATE => windows::Win32::Foundation::LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN => {
                (*clicks).pressed.store(true, Ordering::SeqCst);
                windows::Win32::Foundation::LRESULT(0)
            }
            WM_LBUTTONUP => {
                if (*clicks).pressed.swap(false, Ordering::SeqCst)
                    && let Ok(mut queue) = (*clicks).queue.lock()
                {
                    let packed = lparam.0 as u32;
                    queue.push(((packed & 0xFFFF) as u16 as i16 as i32, (packed >> 16) as u16 as i16 as i32));
                }
                windows::Win32::Foundation::LRESULT(0)
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                windows::Win32::Foundation::LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// 事件悬浮窗窗口过程：
/// - `WM_MOUSEACTIVATE` 一律 `MA_NOACTIVATE`（不抢游戏焦点）；
/// - 锁定态（`unlocked == false`）`WM_NCHITTEST` 返回 `HTTRANSPARENT`，配合 `WS_EX_TRANSPARENT |
///   WS_EX_LAYERED` 保证跨进程点击穿透；
/// - 解锁态返回 `HTCLIENT`，按住移动超过 3px 视为拖动并直接移动窗口（记录桌面位置供应用保存），
///   未拖动的抬起视为一次行点击；整个过程不激活窗口。
unsafe extern "system" fn event_hud_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> windows::Win32::Foundation::LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = lparam.0 as *const CREATESTRUCTW;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*create).lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let clicks = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Clicks;
        if clicks.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        match msg {
            WM_MOUSEACTIVATE => windows::Win32::Foundation::LRESULT(MA_NOACTIVATE as isize),
            WM_NCHITTEST => {
                if !(*clicks).unlocked.load(Ordering::SeqCst) {
                    return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                }
                // 固定窗口里超出实际卡片底部的区域同样穿透，不挡游戏鼠标。
                let mut cur = POINT::default();
                let mut win = RECT::default();
                if GetCursorPos(&mut cur).is_ok() && GetWindowRect(hwnd, &mut win).is_ok() {
                    let rel_y = cur.y - win.top;
                    if rel_y >= (*clicks).content_h.load(Ordering::SeqCst) {
                        return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                    }
                }
                windows::Win32::Foundation::LRESULT(HTCLIENT as isize)
            }
            WM_LBUTTONDOWN => {
                if !(*clicks).unlocked.load(Ordering::SeqCst) {
                    return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                }
                (*clicks).pressed.store(true, Ordering::SeqCst);
                (*clicks).dragging.store(false, Ordering::SeqCst);
                let mut cur = POINT::default();
                let mut win = RECT::default();
                if GetCursorPos(&mut cur).is_ok() {
                    (*clicks).press_cursor.set((cur.x, cur.y));
                }
                if GetWindowRect(hwnd, &mut win).is_ok() {
                    (*clicks).press_win.set((win.left, win.top));
                }
                SetCapture(hwnd);
                windows::Win32::Foundation::LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if (*clicks).unlocked.load(Ordering::SeqCst) && (*clicks).pressed.load(Ordering::SeqCst) {
                    let mut cur = POINT::default();
                    if GetCursorPos(&mut cur).is_ok() {
                        let (px, py) = (*clicks).press_cursor.get();
                        let (dx, dy) = (cur.x - px, cur.y - py);
                        if !(*clicks).dragging.load(Ordering::SeqCst) && (dx.abs() + dy.abs() > 4) {
                            (*clicks).dragging.store(true, Ordering::SeqCst);
                        }
                        if (*clicks).dragging.load(Ordering::SeqCst) {
                            let (wx, wy) = (*clicks).press_win.get();
                            let (nx, ny) = (wx + dx, wy + dy);
                            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                            if let Ok(mut q) = (*clicks).moves.lock() {
                                q.push((nx, ny));
                            }
                        }
                    }
                }
                windows::Win32::Foundation::LRESULT(0)
            }
            WM_LBUTTONUP => {
                let was_pressed = (*clicks).pressed.swap(false, Ordering::SeqCst);
                let was_dragging = (*clicks).dragging.swap(false, Ordering::SeqCst);
                if was_pressed {
                    let _ = ReleaseCapture();
                    if !was_dragging
                        && (*clicks).unlocked.load(Ordering::SeqCst)
                        && let Ok(mut queue) = (*clicks).queue.lock()
                    {
                        let packed = lparam.0 as u32;
                        queue.push(((packed & 0xFFFF) as u16 as i16 as i32, (packed >> 16) as u16 as i16 as i32));
                    }
                }
                windows::Win32::Foundation::LRESULT(0)
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                windows::Win32::Foundation::LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// 由直通 alpha 颜色得到画刷颜色。
///
/// 无论目标的 alpha 模式是什么，Direct2D 都把每个画刷颜色按直通 alpha 解释 ——「无论你
/// 使用画刷的渲染目标采用何种 alpha 模式，D2D1_COLOR_F 的值始终按直通 alpha 解释」——
/// 并且对预乘目标由它自己完成预乘。在这里再乘一次会让每条半透明描边和边框的透明度变成
/// 平方：10 % 的白色边框变成 1 %。
fn brush_color(rgb: [u8; 3], alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: rgb[0] as f32 / 255.0,
        g: rgb[1] as f32 / 255.0,
        b: rgb[2] as f32 / 255.0,
        a: alpha.clamp(0.0, 1.0),
    }
}

fn brush_key(c: D2D1_COLOR_F) -> [u8; 4] {
    [
        (c.r * 255.0).round() as u8,
        (c.g * 255.0).round() as u8,
        (c.b * 255.0).round() as u8,
        (c.a * 255.0).round() as u8,
    ]
}

/// 场景的内容哈希；相同的场景哈希相同，这正是抑制呈现的依据。
fn scene_version(scene: &Scene) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(scene.panels.len() as u64);
    for p in &scene.panels {
        for v in [p.x0, p.y0, p.x1, p.y1, p.radius, p.alpha] {
            mix(v.to_bits() as u64);
        }
        mix(rgb24(p.color));
    }
    mix(scene.strokes.len() as u64);
    for s in &scene.strokes {
        for v in [s.x0, s.y0, s.x1, s.y1, s.radius, s.alpha, s.width] {
            mix(v.to_bits() as u64);
        }
        mix(rgb24(s.color));
    }
    mix(scene.sprites.len() as u64);
    for s in &scene.sprites {
        for v in [s.x, s.y, s.size, s.alpha] {
            mix(v.to_bits() as u64);
        }
        mix(rgb24(s.color));
        mix(u64::from(s.icon) | ((s.shape as u64) << 16));
        mix(s.ring.map_or(u64::MAX, rgb24));
    }
    mix(scene.texts.len() as u64);
    for t in scene.texts.iter().chain(&scene.over_texts) {
        for v in [t.x, t.y, t.size] {
            mix(v.to_bits() as u64);
        }
        mix(rgb24(t.color));
        mix(t.bold as u64);
        for b in t.text.as_bytes() {
            mix(*b as u64);
        }
    }
    mix(scene.over_panels.len() as u64);
    for p in &scene.over_panels {
        for v in [p.x0, p.y0, p.x1, p.y1, p.radius, p.alpha] {
            mix(v.to_bits() as u64);
        }
        mix(rgb24(p.color));
    }
    h
}

fn opacity_to_alpha(opacity: f64) -> u8 {
    let o = if opacity.is_finite() { opacity.clamp(0.3, 1.0) } else { 0.85 };
    (o * 255.0).round().clamp(1.0, 255.0) as u8
}

fn rgb24(c: [u8; 3]) -> u64 {
    u32::from_le_bytes([c[0], c[1], c[2], 0]) as u64
}

fn to_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
    Rect::new(
        x0.floor() as i32,
        y0.floor() as i32,
        x1.ceil() as i32,
        y1.ceil() as i32,
    )
}

impl Overlay {
    /// 默认扩展样式：置顶、透明、分层、不激活、工具窗口、不重定向。
    ///
    /// 真正让窗口**跨进程**对输入透明的是 `WS_EX_LAYERED`。对 `WM_NCHITTEST` 回答
    /// `HTTRANSPARENT` 只会穿透到*同一线程*的窗口，所以同进程的探测能通过，而游戏 —— 另一个
    /// 进程 —— 什么也收不到。在运行中的游戏上实测：不带 `WS_EX_LAYERED` 时，圆环处的
    /// `WindowFromPoint` 返回叠加层；带上它之后，四个探测点全部返回游戏，圆环照常可见。
    ///
    /// `WS_EX_NOREDIRECTIONBITMAP` 保留：它省掉了重定向表面，而且交换链来自
    /// `CreateSwapChainForComposition` 并绑定到 DirectComposition 可视对象，窗口自己从不承载
    /// 交换链。
    pub const DEFAULT_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
        WS_EX_TOPMOST.0
            | WS_EX_TRANSPARENT.0
            | WS_EX_LAYERED.0
            | WS_EX_NOACTIVATE.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_NOREDIRECTIONBITMAP.0,
    );

    /// 工具栏窗口：置顶、不激活、工具窗口、不重定向，既不带 `WS_EX_TRANSPARENT` 也不带
    /// `WS_EX_LAYERED` —— 它参与命中测试，所以落在它矩形上的点击只会到达它，不会到别处。
    pub const TOOLBAR_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
        WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0,
    );

    /// 创建标记层：覆盖整个目标输出的鼠标穿透窗口。
    pub fn create(device: &ID3D11Device, output: RECT) -> Result<Self, String> {
        Self::create_window(device, (output.left, output.top), output, Layer::Markers)
    }

    /// 创建工具栏窗口：同一种合成表面，只覆盖 `rect` —— 以目标输出像素表示的矩形 ——
    /// 接收落在它上面的点击。
    pub fn create_toolbar(device: &ID3D11Device, output: RECT, rect: Rect) -> Result<Self, String> {
        if rect.is_empty() {
            return Err("工具栏矩形为空".to_string());
        }
        let window = RECT {
            left: output.left + rect.x0,
            top: output.top + rect.y0,
            right: output.left + rect.x1,
            bottom: output.top + rect.y1,
        };
        Self::create_window(device, (output.left, output.top), window, Layer::Toolbar)
    }

    /// 创建事件悬浮窗：局部小窗口（桌面左上角 `pos`、尺寸 `w × h`）。
    /// 窗口隐藏与地图开关互不干扰（`set_hud_hidden`），锁定/解锁切换不重建窗口。
    pub fn create_event_hud(
        device: &ID3D11Device,
        pos: (i32, i32),
        w: i32,
        h: i32,
        visible: bool,
        unlocked: bool,
        opacity: f64,
    ) -> Result<Self, String> {
        let rect = RECT {
            left: pos.0,
            top: pos.1,
            right: pos.0 + w.max(1),
            bottom: pos.1 + h.max(1),
        };
        let mut o = Self::create_window(device, pos, rect, Layer::EventHud)?;
        o.hud_alpha = opacity_to_alpha(opacity);
        o.hud_hidden = visible; // 让 set_hud_hidden 一定执行一次
        if !visible {
            o.set_hud_hidden(true);
        } else {
            o.set_hud_hidden(false);
        }
        o.set_hud_unlocked(unlocked);
        o.set_hud_opacity(opacity);
        o.offscreen = false;
        Ok(o)
    }

    /// 创建窗口、合成交换链和 Direct2D 对象。每一步出错时都在错误信息里写明是哪一步：
    /// 这里一旦失败就没有叠加层，消息必须说明是哪个部分没能创建成功。
    ///
    /// `origin` 是目标输出左上角在桌面上的位置，也就是场景 (0, 0) 所在处；`rect` 是本窗口的
    /// 位置与大小。
    fn create_window(device: &ID3D11Device, origin: (i32, i32), rect: RECT, kind: Layer) -> Result<Self, String> {
        let (w, h) = (
            (rect.right - rect.left).max(1) as u32,
            (rect.bottom - rect.top).max(1) as u32,
        );
        let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let toolbar = kind == Layer::Toolbar;
        let hud = kind == Layer::EventHud;
        let (class_name, title) = if toolbar {
            (w!("ArcRadarToolbar"), w!("ArcRadar toolbar"))
        } else if hud {
            (w!("ArcRadarEventHud"), w!("ArcRadar event hud"))
        } else {
            (w!("ArcRadarOverlay"), w!("ArcRadar overlay"))
        };
        // 该盒子与窗口同生共死：窗口过程通过 `GWLP_USERDATA` 读取它，而 `Drop` 会在该字段
        // 被释放之前销毁窗口。
        let clicks = (toolbar || hud).then(|| {
            Box::new(Clicks {
                queue: Arc::new(Mutex::new(Vec::new())),
                moves: Arc::new(Mutex::new(Vec::new())),
                pressed: AtomicBool::new(false),
                dragging: AtomicBool::new(false),
                unlocked: AtomicBool::new(false),
                content_h: AtomicI32::new(i32::MAX),
                press_cursor: std::cell::Cell::new((0, 0)),
                press_win: std::cell::Cell::new((0, 0)),
            })
        });
        let wndproc: WNDPROC = if toolbar {
            Some(toolbar_wndproc)
        } else if hud {
            Some(event_hud_wndproc)
        } else {
            Some(overlay_wndproc)
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: wndproc,
            hInstance: instance.into(),
            // 工具栏和解锁后的事件悬浮窗用箭头光标；标记层永远不会在光标下面。
            hCursor: if toolbar || hud {
                unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() }
            } else {
                HCURSOR::default()
            },
            hbrBackground: HBRUSH::default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe { RegisterClassExW(&wc) };

        // 鼠标穿透来自 WS_EX_LAYERED（参见 `DEFAULT_EX_STYLE`）；`overlay_wndproc` 里回答
        // HTTRANSPARENT 仍然保留，因为它对同线程的调用方依然正确。
        // 工具栏创建在屏外，地图打开时移入屏幕，就像标记层在地图关闭时移出屏幕一样。
        let x = if toolbar { OFFSCREEN_X } else { rect.left };
        let hwnd = unsafe {
            CreateWindowExW(
                if toolbar { Self::TOOLBAR_EX_STYLE } else { Self::DEFAULT_EX_STYLE },
                class_name,
                title,
                WS_POPUP | WS_VISIBLE,
                x,
                rect.top,
                w as i32,
                h as i32,
                None,
                None,
                Some(instance.into()),
                clicks.as_ref().map(|c| &**c as *const Clicks as *const core::ffi::c_void),
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?
        };
        // 从这里开始，一旦失败就会留下一个活着的窗口，它的 `GWLP_USERDATA` 指向随错误一起
        // 离开作用域的 `Clicks` 盒子。守卫负责销毁它。
        let guard = WindowGuard(hwnd);

        // 没有设置任何属性的分层窗口根本不会被合成，所以即使合成由 DirectComposition 完成、
        // alpha 不会改变任何像素，这次调用也必不可少。alpha 为 255 的 LWA_ALPHA 让窗口对
        // DWM 的命中测试排除而言保持完全不透明，这正是它对输入透明的原因。工具栏不是分层窗口。
        if !toolbar {
            unsafe {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
                    .map_err(|e| format!("SetLayeredWindowAttributes: {e}"))?;
            }
        }

        let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }
            .and_then(|f| f.cast())
            .map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        // 可等待交换链：上一帧呈现后 DXGI 会置位一个对象，所以只有那时才画下一帧。没有它，
        // `Present(1, 0)` 会在帧*画完之后*才阻塞 —— 画面排在合成器还没显示的帧后面，
        // 拖动地图时画出来的内容会越拖越滞后（Microsoft Learn 的 "Reduce latency with DXGI
        // 1.3 swap chains"；Chromium 的 `SwapChainPresenter` 在它的 DirectComposition 交换链上
        // 也设置了同样的标志）。
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
        };
        let swap = match unsafe { factory.CreateSwapChainForComposition(device, &desc, None) } {
            Ok(swap) => swap,
            Err(e) => {
                // 不是每个驱动都接受在合成交换链上使用该标志。不带它的交换链行为与以前一样。
                let plain = DXGI_SWAP_CHAIN_DESC1 { Flags: 0, ..desc };
                unsafe { factory.CreateSwapChainForComposition(device, &plain, None) }
                    .map_err(|_| format!("CreateSwapChainForComposition: {e}"))?
            }
        };
        // 延迟为 1：屏幕上那一帧后面最多排一帧。句柄归调用方所有，所以由 `Drop` 关闭。
        let latency = swap.cast::<IDXGISwapChain2>().ok().and_then(|s2| {
            // SAFETY: `s2` 是本线程交换链的有效接口。
            unsafe {
                s2.SetMaximumFrameLatency(1).ok()?;
                let handle = s2.GetFrameLatencyWaitableObject();
                (!handle.is_invalid()).then_some(handle)
            }
        });

        let dcomp: IDCompositionDevice = unsafe { DCompositionCreateDevice3(device) }
            .map_err(|e| format!("DCompositionCreateDevice3: {e}"))?;
        let target = unsafe { dcomp.CreateTargetForHwnd(hwnd, true) }
            .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
        let visual = unsafe { dcomp.CreateVisual() }.map_err(|e| format!("CreateVisual: {e}"))?;
        unsafe {
            visual.SetContent(&swap).map_err(|e| format!("SetContent: {e}"))?;
            target.SetRoot(&visual).map_err(|e| format!("SetRoot: {e}"))?;
            dcomp.Commit().map_err(|e| format!("Commit: {e}"))?;
        }

        // 每一帧都用同一个设备上下文：画刷、图集和文本布局属于设备，而不属于后台缓冲，
        // 所以它们在翻转之后依然有效。
        let d2d: ID2D1Factory1 = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None) }
            .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
        let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("ID3D11Device → IDXGIDevice: {e}"))?;
        let d2d_device = unsafe { d2d.CreateDevice(&dxgi) }.map_err(|e| format!("ID2D1Factory1::CreateDevice: {e}"))?;
        let dc: ID2D1DeviceContext3 = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .and_then(|c| c.cast())
            .map_err(|e| format!("CreateDeviceContext: {e}"))?;
        unsafe {
            dc.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory: {e}"))?;
        std::mem::forget(guard);

        let overlay = Self {
            hwnd,
            rect,
            origin,
            clicks,
            swap,
            dcomp,
            _target: target,
            _visual: visual,
            dc,
            dwrite,
            latency,
            latency_waits: 0,
            latency_skips: 0,
            badges: Badges::default(),
            brushes: HashMap::new(),
            formats: HashMap::new(),
            layouts: HashMap::new(),
            presents: 0,
            redraws_skipped: 0,
            last_version: None,
            last_rects: SelfCapture::default(),
            offscreen: toolbar,
            hud_hidden: false,
            hud_alpha: 255,
        };
        Ok(overlay)
    }

    /// 直通 alpha 颜色对应的纯色画刷，首次使用时创建。
    fn brush(&mut self, color: D2D1_COLOR_F) -> Result<&ID2D1SolidColorBrush, String> {
        let key = brush_key(color);
        if !self.brushes.contains_key(&key) {
            let brush = unsafe { self.dc.CreateSolidColorBrush(&color, None) }
                .map_err(|e| format!("CreateSolidColorBrush: {e}"))?;
            self.brushes.insert(key, brush);
        }
        Ok(&self.brushes[&key])
    }

    fn format(&mut self, size: f32, bold: bool) -> Result<&IDWriteTextFormat, String> {
        let key = (size.to_bits(), bold);
        if !self.formats.contains_key(&key) {
            let weight = if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let format = unsafe {
                self.dwrite.CreateTextFormat(
                    FONT,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-CN"),
                )
            }
            .map_err(|e| format!("CreateTextFormat: {e}"))?;
            unsafe {
                format
                    .SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)
                    .map_err(|e| format!("SetTextAlignment: {e}"))?;
                format
                    .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)
                    .map_err(|e| format!("SetParagraphAlignment: {e}"))?;
                format
                    .SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)
                    .map_err(|e| format!("SetWordWrapping: {e}"))?;
            }
            self.formats.insert(key, format);
        }
        Ok(&self.formats[&key])
    }

    /// 一行文字的布局。缓存超过 `LAYOUT_CACHE` 条时整体丢弃：被丢弃的布局会在下次使用时
    /// 重建，而面板文字很少变化。
    fn layout(&mut self, text: &str, size: f32, bold: bool) -> Result<&IDWriteTextLayout, String> {
        let key = (text.to_string(), size.to_bits(), bold);
        if !self.layouts.contains_key(&key) {
            if self.layouts.len() >= LAYOUT_CACHE {
                self.layouts.clear();
            }
            let format = self.format(size, bold)?.clone();
            let wide: Vec<u16> = text.encode_utf16().collect();
            // 不换行，宽度也设成这一行永远够不到的值：布局就是一行，只用来量尺寸供绘制。
            let layout = unsafe { self.dwrite.CreateTextLayout(&wide, &format, 8192.0, size * 2.0) }
                .map_err(|e| format!("CreateTextLayout: {e}"))?;
            self.layouts.insert(key.clone(), layout);
        }
        Ok(&self.layouts[&key])
    }

    /// 绘制一个场景。只有内容与上一次绘制的场景不同时才呈现，所以静止的叠加层不占用合成器
    /// 的开销。返回是否呈现了。
    pub fn render(&mut self, scene: &Scene) -> Result<bool, String> {
        if self.offscreen || self.hud_hidden {
            self.redraws_skipped += 1;
            return Ok(false);
        }
        let version = scene_version(scene);
        if self.last_version == Some(version) {
            self.redraws_skipped += 1;
            return Ok(false);
        }

        // 上一帧已经呈现：现在画这一帧，这样排进队列的是最新的画面，而不是排在队列后面等待。
        // 这个等待不会阻塞：本线程还要截屏并运行跟踪器，合成器还没显示上一帧是跳过这一帧的
        // 理由，而不是停止读取地图的理由。被跳过的帧不会记为已绘制，所以下次调用会把它画出来。
        if let Some(handle) = self.latency {
            self.latency_waits += 1;
            // SAFETY: 该句柄归本叠加层所有，在 `Drop` 之前一直打开。
            if unsafe { WaitForSingleObjectEx(handle, 0, false) } != WAIT_OBJECT_0 {
                self.latency_skips += 1;
                return Ok(false);
            }
        }
        self.last_version = Some(version);

        // 场景坐标相对目标输出的左上角；本窗口相对它偏移 `offset`（覆盖整个输出的标记层为零）。
        let (ox, oy) = (
            (self.rect.left - self.origin.0) as f32,
            (self.rect.top - self.origin.1) as f32,
        );
        // 徽标位图在这一帧之前画好，这样这一帧本身只做绘制。
        for s in &scene.sprites {
            self.badges.get(&self.dc, s)?;
        }

        unsafe {
            // 翻转模型交换链会轮换它的缓冲，所以每一帧都从当前的后台缓冲取目标，而不是缓存。
            let surface: IDXGISurface = self.swap.GetBuffer(0).map_err(|e| format!("GetBuffer: {e}"))?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                // DXGI 表面只能作为目标，不能作为源来绘制：`CreateBitmapFromDxgiSurface` 会
                // 以 E_INVALIDARG 拒绝任何别的选项组合。
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = self
                .dc
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))
                .map_err(|e| format!("CreateBitmapFromDxgiSurface: {e}"))?;
            self.dc.SetTarget(&target);
            self.dc.BeginDraw();
            self.dc.Clear(None);

            for p in &scene.panels {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: p.x0 - ox,
                        top: p.y0 - oy,
                        right: p.x1 - ox,
                        bottom: p.y1 - oy,
                    },
                    radiusX: p.radius,
                    radiusY: p.radius,
                };
                let brush = self.brush(brush_color(p.color, p.alpha))?.clone();
                self.dc.FillRoundedRectangle(&rounded, &brush);
            }

            for s in &scene.strokes {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: s.x0 - ox,
                        top: s.y0 - oy,
                        right: s.x1 - ox,
                        bottom: s.y1 - oy,
                    },
                    radiusX: s.radius,
                    radiusY: s.radius,
                };
                let brush = self.brush(brush_color(s.color, s.alpha))?.clone();
                self.dc.DrawRoundedRectangle(&rounded, &brush, s.width, None::<&ID2D1StrokeStyle>);
            }

            // 场景按优先级列出精灵，所以更重要的标记画在不那么重要的邻居上面，而不是下面。
            for s in &scene.sprites {
                let bitmap = self.badges.get(&self.dc, s)?.clone();
                // 位图尺寸就是精灵显示时的尺寸，所以它是按整像素拷贝上去的，不会重采样。
                let half = badge::extent(s) / 2.0;
                let left = (s.x - ox - half).round();
                let top = (s.y - oy - half).round();
                let side = badge::pixel_size(s) as f32;
                let dst = D2D_RECT_F {
                    left,
                    top,
                    right: left + side,
                    bottom: top + side,
                };
                self.dc
                    .DrawBitmap(&bitmap, Some(&dst), s.alpha, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
            }

            for t in &scene.texts {
                let brush = self.brush(brush_color(t.color, 1.0))?.clone();
                let layout = self.layout(&t.text, t.size, t.bold)?.clone();
                self.dc.DrawTextLayout(
                    windows::Foundation::Numerics::Vector2 {
                        x: t.x - ox,
                        y: t.y - oy,
                    },
                    &layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }

            // 最后：盖在精灵上面的内容。
            for p in &scene.over_panels {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: p.x0 - ox,
                        top: p.y0 - oy,
                        right: p.x1 - ox,
                        bottom: p.y1 - oy,
                    },
                    radiusX: p.radius,
                    radiusY: p.radius,
                };
                let brush = self.brush(brush_color(p.color, p.alpha))?.clone();
                self.dc.FillRoundedRectangle(&rounded, &brush);
            }
            for t in &scene.over_texts {
                let brush = self.brush(brush_color(t.color, 1.0))?.clone();
                let layout = self.layout(&t.text, t.size, t.bold)?.clone();
                self.dc.DrawTextLayout(
                    windows::Foundation::Numerics::Vector2 {
                        x: t.x - ox,
                        y: t.y - oy,
                    },
                    &layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
            // 先 `EndDraw`：在 `BeginDraw` 和 `EndDraw` 之间更换目标是 D2DERR_WRONG_STATE。
            // 目标在本块末尾、呈现之前被丢弃，所以位图绝不会比它所来自的表面活得更久。
            self.dc.EndDraw(None, None).map_err(|e| format!("EndDraw: {e}"))?;
            self.dc.SetTarget(None::<&ID2D1Image>);
        }

        unsafe {
            self.swap
                .Present(1, DXGI_PRESENT(0))
                .ok()
                .map_err(|e| format!("Present: {e}"))?;
            self.dcomp.Commit().map_err(|e| format!("Commit: {e}"))?;
        }
        self.last_rects = SelfCapture {
            filled: scene
                .panels
                .iter()
                .chain(&scene.over_panels)
                .map(|p| to_rect(p.x0, p.y0, p.x1, p.y1))
                .collect(),
            sprites: scene
                .sprites
                .iter()
                .take(REPORTED_SPRITES)
                .map(|s| {
                    let half = badge::extent(s) / 2.0;
                    to_rect(s.x - half, s.y - half, s.x + half, s.y + half)
                })
                .collect(),
        };
        self.presents += 1;
        Ok(true)
    }

    /// 上一次绘制的场景的矩形，供引擎的自截屏掩膜使用。
    pub fn last_scene_rects(&self) -> SelfCapture {
        self.last_rects.clone()
    }

    /// 各帧是否等待交换链呈现完上一帧。
    pub fn frame_latency_guarded(&self) -> bool {
        self.latency.is_some()
    }

    /// 自上次调用以来落在工具栏上的点击，以窗口坐标表示。标记层从不接收输入，所以总是空的。
    pub fn take_clicks(&self) -> Vec<(i32, i32)> {
        let Some(c) = &self.clicks else { return Vec::new() };
        std::mem::take(&mut *c.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// 把窗口移到屏外（或移回）而不销毁它。
    ///
    /// 常驻的置顶窗口会让 DWM 改变它的合成路径，代价是失去 VRR / G-Sync，所以地图一关闭窗口
    /// 就离开屏幕。合成表面在移动后依然有效，所以移回来时不需要重绘。
    pub fn set_offscreen(&mut self, off: bool) {
        let x = if off { OFFSCREEN_X } else { self.rect.left };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                self.rect.top,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE,
            );
        }
        self.offscreen = off;
    }

    /// 地图已关闭：不再遮挡屏幕。
    pub fn hide(&mut self) {
        if !self.offscreen {
            self.set_offscreen(true);
        }
    }

    /// 离屏渲染到像素缓冲（BGRA，直通 alpha 已预乘）：仅离线证据截图使用，不显示窗口、不参与 DWM 合成。
    pub fn render_to_pixels(&mut self, scene: &Scene, w: i32, h: i32) -> Result<Vec<u8>, String> {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F,
        };
        use windows::Win32::Graphics::Direct2D::{D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_INTERPOLATION_MODE_LINEAR};
        use windows::core::Interface;
        use windows::Win32::Graphics::Direct2D::{
            D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
            D2D1_ROUNDED_RECT,
        };
        use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_USAGE_DEFAULT};
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
        use windows::Foundation::Numerics::Vector2;

        let desc = windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC {
            Width: w.max(1) as u32,
            Height: h.max(1) as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // 取设备：从 swap chain 的设备创建临时纹理作为 D2D 目标。
        let device: windows::Win32::Graphics::Direct3D11::ID3D11Device = unsafe {
            self.swap.GetDevice().map_err(|e| format!("swap GetDevice: {e}"))?
        };
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|e| format!("CreateTexture2D: {e}"))?;
        }
        let texture = texture.ok_or("no texture")?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let surface: windows::Win32::Graphics::Dxgi::IDXGISurface = texture.cast().map_err(|e| format!("cast IDXGISurface: {e}"))?;
        let target = unsafe { self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }.map_err(|e| format!("CreateBitmapFromDxgiSurface: {e}"))?;
        let prev = unsafe { self.dc.GetTarget() };
        let (ox, oy) = ((self.rect.left - self.origin.0) as f32, (self.rect.top - self.origin.1) as f32);
        for s in &scene.sprites {
            self.badges.get(&self.dc, s)?;
        }
        unsafe {
            self.dc.SetTarget(&target);
            self.dc.BeginDraw();
            self.dc.Clear(None);
            for p in &scene.panels {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: p.x0 - ox, top: p.y0 - oy, right: p.x1 - ox, bottom: p.y1 - oy },
                    radiusX: p.radius, radiusY: p.radius,
                };
                let brush = self.brush(brush_color(p.color, p.alpha))?.clone();
                self.dc.FillRoundedRectangle(&rounded, &brush);
            }
            for s in &scene.strokes {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: s.x0 - ox, top: s.y0 - oy, right: s.x1 - ox, bottom: s.y1 - oy },
                    radiusX: s.radius, radiusY: s.radius,
                };
                let brush = self.brush(brush_color(s.color, s.alpha))?.clone();
                self.dc.DrawRoundedRectangle(&rounded, &brush, s.width, None::<&windows::Win32::Graphics::Direct2D::ID2D1StrokeStyle>);
            }
            for s in &scene.sprites {
                let bitmap = self.badges.get(&self.dc, s)?.clone();
                let half = badge::extent(s) / 2.0;
                let left = (s.x - ox - half).round();
                let top = (s.y - oy - half).round();
                let side = badge::pixel_size(s) as f32;
                let dst = D2D_RECT_F { left, top, right: left + side, bottom: top + side };
                self.dc.DrawBitmap(&bitmap, Some(&dst), s.alpha, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
            }
            for t in &scene.texts {
                let brush = self.brush(brush_color(t.color, 1.0))?.clone();
                let layout = self.layout(&t.text, t.size, t.bold)?.clone();
                self.dc.DrawTextLayout(Vector2 { x: t.x - ox, y: t.y - oy }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            for p in &scene.over_panels {
                let rounded = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: p.x0 - ox, top: p.y0 - oy, right: p.x1 - ox, bottom: p.y1 - oy },
                    radiusX: p.radius, radiusY: p.radius,
                };
                let brush = self.brush(brush_color(p.color, p.alpha))?.clone();
                self.dc.FillRoundedRectangle(&rounded, &brush);
            }
            for t in &scene.over_texts {
                let brush = self.brush(brush_color(t.color, 1.0))?.clone();
                let layout = self.layout(&t.text, t.size, t.bold)?.clone();
                self.dc.DrawTextLayout(Vector2 { x: t.x - ox, y: t.y - oy }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            self.dc.EndDraw(None, None).map_err(|e| format!("EndDraw: {e}"))?;
            if let Ok(prev_img) = prev { self.dc.SetTarget(&prev_img); }
        }
        // 读回：用 D3D11 staging 纹理拷贝像素。
        let mut sdesc = desc;
        sdesc.Usage = windows::Win32::Graphics::Direct3D11::D3D11_USAGE_STAGING;
        sdesc.BindFlags = 0;
        sdesc.CPUAccessFlags = windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe {
            device.CreateTexture2D(&sdesc, None, Some(&mut staging)).map_err(|e| format!("staging CreateTexture2D: {e}"))?;
        }
        let staging = staging.ok_or("no staging")?;
        let context = unsafe { device.GetImmediateContext() }.map_err(|e| format!("GetImmediateContext: {e}"))?;
        unsafe {
            context.CopyResource(&staging, &texture);
        }
        let mut mapped = windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.Map(&staging, 0, windows::Win32::Graphics::Direct3D11::D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("Map: {e}"))?;
            let mut out = vec![0u8; (w * h * 4) as usize];
            for row in 0..h as usize {
                let src = (mapped.pData as *const u8).add(row * mapped.RowPitch as usize);
                std::ptr::copy_nonoverlapping(src, out.as_mut_ptr().add(row * (w as usize) * 4), (w as usize) * 4);
            }
            context.Unmap(&staging, 0);
            Ok(out)
        }
    }

    /// 地图已打开：回到屏幕上。`set_offscreen` 会把窗口置顶；每秒一次的 `retop` 让它保持置顶。
    pub fn show(&mut self) {
        if self.offscreen {
            self.set_offscreen(false);
        }
    }

    pub fn is_offscreen(&self) -> bool {
        self.offscreen
    }

    /// 事件悬浮窗独立显隐（与 `offscreen` 无关）：显示时调用 `SW_SHOWNOACTIVATE` 不抢焦点，
    /// 并强制下一帧重绘；隐藏时 `SW_HIDE`。
    pub fn set_hud_hidden(&mut self, hidden: bool) {
        if self.hud_hidden == hidden {
            return;
        }
        self.hud_hidden = hidden;
        unsafe {
            if hidden {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            } else {
                // 回到当前记录的桌面坐标（拖动窗口过程里移动过的坐标已由 take_hud_moves 同步到 self.rect）。
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    self.rect.left,
                    self.rect.top,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
        if !hidden {
            self.last_version = None;
            self.retop();
        }
    }

    pub fn is_hud_hidden(&self) -> bool {
        self.hud_hidden
    }

    /// 切换事件悬浮窗的锁定/解锁。锁定态恢复 `WS_EX_TRANSPARENT`（连同保留的 `WS_EX_LAYERED`
    /// 与窗口过程 `HTTRANSPARENT`）实现跨进程点击穿透；解锁态去掉 `WS_EX_TRANSPARENT`、
    /// 保留 `WS_EX_LAYERED` 以维持 `LWA_ALPHA` 不透明度。
    pub fn set_hud_unlocked(&mut self, unlocked: bool) {
        if let Some(c) = &self.clicks {
            c.unlocked.store(unlocked, Ordering::SeqCst);
            if !unlocked {
                c.pressed.store(false, Ordering::SeqCst);
                c.dragging.store(false, Ordering::SeqCst);
                unsafe { let _ = ReleaseCapture(); }
                if let Ok(mut q) = c.moves.lock() { q.clear(); }
            }
        }
        unsafe {
            let cur = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let mut style = WINDOW_EX_STYLE(cur);
            if unlocked {
                style.0 &= !WS_EX_TRANSPARENT.0;
            } else {
                style.0 |= WS_EX_TRANSPARENT.0;
            }
            style.0 |= WS_EX_LAYERED.0;
            let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, style.0 as isize);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), self.hud_alpha, LWA_ALPHA);
        }
    }

    /// 设置事件悬浮窗窗口不透明度（0.3–1.0，经 `LWA_ALPHA` 作用于整窗，锁定/解锁均有效）。
    pub fn set_hud_opacity(&mut self, opacity: f64) {
        self.hud_alpha = opacity_to_alpha(opacity);
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), self.hud_alpha, LWA_ALPHA);
        }
    }

    /// 设置可见卡片的高度（窗口相对像素）：解锁态超出该高度的透明尾部不拦截鼠标。
    pub fn set_hud_content_height(&self, height: i32) {
        if let Some(c) = &self.clicks {
            c.content_h.store(height, Ordering::SeqCst);
        }
    }

    /// 移动事件悬浮窗到指定桌面坐标并同步内部 `rect` / `origin`（场景局部原点仍为窗口左上角）。
    pub fn set_hud_position(&mut self, x: i32, y: i32) {
        let w = self.rect.right - self.rect.left;
        let h = self.rect.bottom - self.rect.top;
        self.rect = RECT { left: x, top: y, right: x + w, bottom: y + h };
        self.origin = (x, y);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// 取走悬浮窗拖动产生的新桌面坐标（每次返回所有移动点，并同步 `self.rect` 到最后位置），
    /// 调用方取最后一个元素持久化即可。
    pub fn take_hud_moves(&mut self) -> Vec<(i32, i32)> {
        let Some(c) = &self.clicks else { return Vec::new() };
        let moves: Vec<(i32, i32)> = match c.moves.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(e) => std::mem::take(&mut *e.into_inner()),
        };
        if let Some(&(x, y)) = moves.last() {
            let w = self.rect.right - self.rect.left;
            let h = self.rect.bottom - self.rect.top;
            self.rect = RECT { left: x, top: y, right: x + w, bottom: y + h };
            self.origin = (x, y);
        }
        moves
    }

    /// 重新置顶。无边框游戏会把置顶抢走；这里每秒执行一次。
    pub fn retop(&self) {
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

impl Drop for Overlay {
    /// 在释放它拥有的任何对象之前先销毁窗口：合成目标引用窗口，交换链引用可视对象。
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if let Some(handle) = self.latency.take() {
                let _ = CloseHandle(handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::badge::Shape;

    fn sprite() -> Sprite {
        Sprite { x: 10.0, y: 20.0, size: 36.0, icon: 3, shape: Shape::Disc, color: [1, 2, 3], ring: None, alpha: 1.0 }
    }

    #[test]
    fn outlines_change_a_scenes_version() {
        // 内容哈希不变时会跳过呈现：改变了的描边必须改变哈希，否则切换胶囊时工具栏不会重绘。
        let mut scene = Scene::default();
        let v0 = scene_version(&scene);
        scene.strokes.push(Stroke {
            x0: 1.0, y0: 2.0, x1: 3.0, y1: 4.0, radius: 5.0, color: [255, 255, 255], alpha: 0.9, width: 1.5,
        });
        assert_ne!(scene_version(&scene), v0);
        assert_eq!(scene_version(&scene), scene_version(&scene.clone()));
    }

    #[test]
    fn every_part_of_a_sprite_changes_a_scenes_version() {
        // 变了却不改变哈希的徽标永远不会被重绘：悬停淡入淡出、模式圆环和计数圆点都只改变
        // 画面，别的什么都不改。
        let base = {
            let mut scene = Scene::default();
            scene.sprites.push(sprite());
            scene
        };
        let v0 = scene_version(&base);
        assert_eq!(v0, scene_version(&base.clone()), "equal scenes hash equally");
        let changed = |f: &dyn Fn(&mut Sprite)| {
            let mut scene = base.clone();
            f(&mut scene.sprites[0]);
            scene_version(&scene)
        };
        let variants: [(&str, Box<dyn Fn(&mut Sprite)>); 8] = [
            ("x", Box::new(|s: &mut Sprite| s.x += 0.5)),
            ("y", Box::new(|s: &mut Sprite| s.y += 0.5)),
            ("size", Box::new(|s: &mut Sprite| s.size += 1.0)),
            ("icon", Box::new(|s: &mut Sprite| s.icon += 1)),
            ("shape", Box::new(|s: &mut Sprite| s.shape = Shape::Tile)),
            ("color", Box::new(|s: &mut Sprite| s.color[0] ^= 1)),
            ("ring", Box::new(|s: &mut Sprite| s.ring = Some([249, 196, 23]))),
            ("alpha", Box::new(|s: &mut Sprite| s.alpha = 0.3)),
        ];
        for (what, f) in &variants {
            assert_ne!(changed(f), v0, "a sprite whose {what} changed hashes like the old scene");
        }
        // 第二个精灵同样会改变哈希。
        let mut two = base.clone();
        two.sprites.push(sprite());
        assert_ne!(scene_version(&two), v0);
    }

    #[test]
    fn a_brush_key_is_the_colour_in_eight_bits() {
        assert_eq!(brush_key(brush_color([255, 128, 0], 0.5)), [255, 128, 0, 128]);
        // 颜色是直通 alpha：各通道是颜色本身，而不是颜色乘以 alpha。
        assert_eq!(brush_key(brush_color([200, 200, 200], 0.1)), [200, 200, 200, 26]);
        assert_eq!(brush_key(brush_color([1, 2, 3], 2.0)), [1, 2, 3, 255]);
        assert_eq!(brush_key(brush_color([1, 2, 3], -1.0)), [1, 2, 3, 0]);
    }
}
