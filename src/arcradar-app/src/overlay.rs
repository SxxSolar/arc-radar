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
use windows::Win32::Foundation::{CloseHandle, COLORREF, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0, WPARAM};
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
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, GetWindowRect,
    LoadCursorW, RegisterClassExW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, CREATESTRUCTW,
    CS_HREDRAW, CS_VREDRAW, GWL_EXSTYLE, GWLP_USERDATA, HCURSOR, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST,
    IDC_ARROW, LWA_ALPHA, MA_NOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    WINDOW_EX_STYLE, WNDCLASSEXW, WNDPROC,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST,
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

/// 标明这是哪一种叠加层窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// 覆盖整个输出的标记层：置顶、分层，从不接收输入。
    Markers,
    /// 顶部状态条 / 筛选抽屉 / 下拉面板窗口：默认鼠标穿透，悬停展开后按热区接收点击与滚轮。
    Toolbar,
}

/// 工具栏与抽屉窗口过程需要的数据。指针存放在窗口的 `GWLP_USERDATA` 里，
/// 由拥有该窗口的线程读取。
struct Clicks {
    /// 以窗口坐标表示的点击位置，由应用取走。
    queue: Arc<Mutex<Vec<(i32, i32)>>>,
    /// 按钮是否是在该窗口上按下的。
    pressed: AtomicBool,
    /// 是否进入可交互态（展开抽屉时打开；默认收起精简条为 `false`，整窗穿透）。
    unlocked: AtomicBool,
    /// 可见内容高度（窗口相对像素）：超出它的区域不命中。
    content_h: AtomicI32,
    /// 窗口相对坐标下的可交互热区；非空时只在这些矩形内返回 `HTCLIENT`，其余一律穿透。
    hot: Arc<Mutex<Vec<(i32, i32, i32, i32)>>>,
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

/// 顶部状态条 / 抽屉窗口过程：
/// - `WM_MOUSEACTIVATE` 一律 `MA_NOACTIVATE`（不抢游戏焦点，左手无需键盘）；
/// - `WM_NCHITTEST`：非交互态（`unlocked == false`）整窗返回 `HTTRANSPARENT`；交互态只命中
///   `hot` 列表里的热区（窗口相对坐标），其余区域返回 `HTTRANSPARENT` 让鼠标直达游戏地图；
/// - `WM_MOUSEWHEEL`：读取 `HIWORD(wparam)` 的有符号滚轮增量并入队，供应用调大小/透明度。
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
            WM_NCHITTEST => {
                if !(*clicks).unlocked.load(Ordering::SeqCst) {
                    return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                }
                // WM_NCHITTEST 的屏幕坐标由 lparam 给出（WindowFromPoint 与真实鼠标都走这里）；
                // 读 GetCursorPos() 在合成命中测试或非物理鼠标位置上会拿错点。
                let mut win = RECT::default();
                if GetWindowRect(hwnd, &mut win).is_err() {
                    return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                }
                let packed = lparam.0 as u32;
                let cur_x = (packed & 0xFFFF) as u16 as i16 as i32;
                let cur_y = ((packed >> 16) & 0xFFFF) as u16 as i16 as i32;
                let rx = cur_x - win.left;
                let ry = cur_y - win.top;
                if ry >= (*clicks).content_h.load(Ordering::SeqCst) {
                    return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                }
                let hit = (*clicks)
                    .hot
                    .lock()
                    .map(|r| r.iter().any(|(x0, y0, x1, y1)| rx >= *x0 && rx < *x1 && ry >= *y0 && ry < *y1))
                    .unwrap_or(false);
                return windows::Win32::Foundation::LRESULT(if hit { HTCLIENT as isize } else { HTTRANSPARENT as isize });
            }
            WM_LBUTTONDOWN => {
                if !(*clicks).unlocked.load(Ordering::SeqCst) {
                    return windows::Win32::Foundation::LRESULT(HTTRANSPARENT as isize);
                }
                (*clicks).pressed.store(true, Ordering::SeqCst);
                windows::Win32::Foundation::LRESULT(0)
            }
            WM_LBUTTONUP => {
                if (*clicks).pressed.swap(false, Ordering::SeqCst)
                    && (*clicks).unlocked.load(Ordering::SeqCst)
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
        mix(s.rim.to_bits() as u64);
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

    /// 工具栏与抽屉窗口默认创建时的扩展样式：与标记层一致带 `WS_EX_TRANSPARENT | WS_EX_LAYERED`，
    /// 默认完全鼠标穿透；悬停展开进入交互态时由 [`Self::set_click_through`] 去掉 `WS_EX_TRANSPARENT`、
    /// 并由 `WM_NCHITTEST` 的热区列表精确放行控件点击。
    pub const TOOLBAR_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
        WS_EX_TOPMOST.0
            | WS_EX_TRANSPARENT.0
            | WS_EX_LAYERED.0
            | WS_EX_NOACTIVATE.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_NOREDIRECTIONBITMAP.0,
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
        let (class_name, title) = if toolbar {
            (w!("ArcRadarToolbar"), w!("ArcRadar toolbar"))
        } else {
            (w!("ArcRadarOverlay"), w!("ArcRadar overlay"))
        };
        // 该盒子与窗口同生共死：窗口过程通过 `GWLP_USERDATA` 读取它，而 `Drop` 会在该字段
        // 被释放之前销毁窗口。`unlocked` 默认 `false`：工具栏创建即完全鼠标穿透。
        let clicks = toolbar.then(|| {
            Box::new(Clicks {
                queue: Arc::new(Mutex::new(Vec::new())),
                pressed: AtomicBool::new(false),
                unlocked: AtomicBool::new(false),
                content_h: AtomicI32::new(i32::MAX),
                hot: Arc::new(Mutex::new(Vec::new())),
            })
        });
        let wndproc: WNDPROC = if toolbar {
            Some(toolbar_wndproc)
        } else {
            Some(overlay_wndproc)
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: wndproc,
            hInstance: instance.into(),
            // 工具栏交互态用箭头光标；标记层永远不会在光标下面。
            hCursor: if toolbar {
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

        // 所有带 WS_EX_LAYERED 的窗口都必须显式调用 SetLayeredWindowAttributes 设 alpha=255：
        // 未设置过分层属性的分层窗口输入 alpha 默认为 0，会被 WindowFromPoint 与跨进程点击命中跳过。
        unsafe {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
                .map_err(|e| format!("SetLayeredWindowAttributes: {e}"))?;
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
        if self.offscreen {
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

    /// 移动/调整工具栏或抽屉窗口到目标输出坐标下的 `rect`（显示器像素，相对目标输出左上角）。
    /// 若屏幕位置未变仅尺寸变化也会重设交换链大小并重绘，不销毁重建窗口。
    pub fn set_target_rect(&mut self, target_left: i32, target_top: i32, rect: Rect) {
        let left = target_left + rect.x0;
        let top = target_top + rect.y0;
        let w = (rect.x1 - rect.x0).max(1);
        let h = (rect.y1 - rect.y0).max(1);
        let changed = self.rect.left != left || self.rect.top != top || self.rect.right - self.rect.left != w || self.rect.bottom - self.rect.top != h;
        if !changed {
            return;
        }
        self.rect = RECT { left, top, right: left + w, bottom: top + h };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                left,
                top,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        let flag = if self.latency.is_some() {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
        } else {
            windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_FLAG(0)
        };
        let _ = unsafe { self.swap.ResizeBuffers(2, w as u32, h as u32, DXGI_FORMAT_B8G8R8A8_UNORM, flag) };
        self.last_version = None;
    }

    /// 设置窗口相对坐标下的可交互热区（只有这些矩形内 `WM_NCHITTEST` 才返回 `HTCLIENT`）。
    pub fn set_hot_rects(&self, rects: &[Rect]) {
        if let Some(c) = &self.clicks {
            if let Ok(mut r) = c.hot.lock() {
                r.clear();
                r.extend(rects.iter().map(|x| (x.x0, x.y0, x.x1, x.y1)));
            }
        }
    }

    /// 切换点击穿透：默认精简状态条 `pass_through = true`（整窗穿透，绝不挡游戏鼠标）；
    /// 悬停展开或钉住抽屉时 `pass_through = false`（去掉 `WS_EX_TRANSPARENT`、加 `WS_EX_LAYERED`
    /// 跨进程可命中，`WM_NCHITTEST` 再按热区把非控件区域继续穿透给游戏）。
    pub fn set_click_through(&mut self, pass_through: bool) {
        let unlocked = !pass_through;
        if let Some(c) = &self.clicks {
            let prev = c.unlocked.swap(unlocked, Ordering::SeqCst);
            if prev != unlocked {
                c.pressed.store(false, Ordering::SeqCst);
                if let Ok(mut q) = c.queue.lock() { q.clear(); }
            }
            if !unlocked && let Ok(mut r) = c.hot.lock() {
                r.clear();
            }
        }
        let cur = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 };
        let has_tp = cur & WS_EX_TRANSPARENT.0 != 0;
        let has_layered = cur & WS_EX_LAYERED.0 != 0;
        // 穿透态需要 WS_EX_TRANSPARENT | WS_EX_LAYERED 双保险；交互态两个都必须去掉，
        // 否则残留的 WS_EX_TRANSPARENT 会让 WindowFromPoint / 跨进程命中直接跳过本窗口。
        if has_tp == pass_through && has_layered == pass_through {
            return;
        }
        unsafe {
            let mut style = cur;
            if pass_through {
                style |= WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
            } else {
                style &= !(WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0);
            }
            let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, style as isize);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    /// 切换命中测试穿透（同步切换 `WS_EX_TRANSPARENT`，但保留 `WS_EX_LAYERED` 使分层合成不闪黑），
    /// 供右下角活动卡片随光标移入移出在 `HTCLIENT` 与 `HTTRANSPARENT` 之间逐帧即时切换。
    pub fn set_pass_through(&mut self, pass_through: bool) {
        if let Some(c) = &self.clicks {
            let prev = c.unlocked.swap(!pass_through, Ordering::SeqCst);
            if prev != pass_through {
                c.pressed.store(false, Ordering::SeqCst);
                if let Ok(mut q) = c.queue.lock() { q.clear(); }
            }
        }
        let cur = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32 };
        let has_tp = cur & WS_EX_TRANSPARENT.0 != 0;
        if has_tp == pass_through {
            return;
        }
        unsafe {
            let style = if pass_through { cur | WS_EX_TRANSPARENT.0 } else { cur & !WS_EX_TRANSPARENT.0 };
            let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, style as isize);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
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

    /// 离屏像素回读专用：把内部场景原点 `origin` 与 `rect` 对齐到 `(0,0)-(w,h)`，
    /// 使 `render_to_pixels` 绘制时 `ox = rect.left - origin.0 = 0`，与传入的场景坐标系完全一致。
    pub fn align_offscreen_origin(&mut self, w: i32, h: i32) {
        self.rect = RECT { left: 0, top: 0, right: w.max(1), bottom: h.max(1) };
        self.origin = (0, 0);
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
        Sprite { x: 10.0, y: 20.0, size: 36.0, icon: 3, shape: Shape::Disc, color: [1, 2, 3], ring: None, rim: 0.0, alpha: 1.0 }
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
