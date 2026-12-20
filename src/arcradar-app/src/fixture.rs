//! `--fixture <image>`：在目标输出上全屏显示一张截屏，并按游戏地图的方式移动它，这样
//! 没有游戏也能运行整个应用。
//!
//! 画面以屏幕中心为基准做平移和缩放来绘制，而图例左缘往右的那一条则用未移动的原图重画：
//! 图例是浮在移动地图之上的固定界面，游戏里就是这样。带上 `--fixture-other` 时屏幕在两张
//! 图之间交替，相当于地图打开又关闭。
//!
//! 编进调试构建；发布构建只有带 `fixture` 特性才编进：它的用途是在游戏没运行的机器上
//! 演练 截屏 → 引擎 → 叠加层。

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

use arcradar_core::gate;
use arcradar_core::layout::Layout;
use opencv::core::{AlgorithmHint, Mat, Vector};
use opencv::imgcodecs::{IMREAD_COLOR, imdecode};
use opencv::imgproc::{COLOR_BGR2BGRA, cvt_color};
use opencv::prelude::*;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
    InvalidateRect, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER,
    COLORONCOLOR, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    PostQuitMessage, RegisterClassExW, SetWindowPos, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINDOW_EX_STYLE,
    WNDCLASSEXW, WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP, WS_VISIBLE,
};
use windows::core::{w, PCWSTR};

use crate::capture::OutputInfo;

/// 画面如何运动。
pub struct Motion {
    /// 这次运行持续多少秒。
    pub seconds: f64,
    /// 每帧平移量，单位为输出像素。
    pub pan: (f64, f64),
    /// 每帧的缩放系数。
    pub zoom: f64,
    /// 起始缩放：大于 1 时平移不会露出边缘。
    pub scale: f64,
    /// 每秒帧数。
    pub fps: f64,
    /// 有两张图时，每张显示多少秒。
    pub period: f64,
}

struct Picture {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
}

impl Drop for Picture {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// 与输出等大的内存表面。画面在这里合成，再用一次调用拷到窗口：在窗口自己的 DC 上分两次
/// 调用，中间可能正好被呈现一次，这时截到的画面里图例该在的位置就是移动中的地图。在
/// 夹具上实测，2026-12-11：分两次位块传输时，图例明明静止在屏幕上，地图门控却在 18 秒
/// 内漏判了 16 次。
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Result<Self, String> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default(); 1],
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(|e| format!("CreateDIBSection (canvas): {e}"))?;
        let dc = unsafe { CreateCompatibleDC(None) };
        let old = unsafe { SelectObject(dc, bitmap.into()) };
        Ok(Self { dc, bitmap, old })
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// 窗口画的内容：一张图、它的源矩形，以及那条保持不动的条带。
struct View {
    pictures: Vec<Picture>,
    current: usize,
    src: RECT,
    /// 固定条带的左缘，单位为输出像素。
    fixed_x: i32,
    out_w: i32,
    out_h: i32,
    canvas: Canvas,
}

// 窗口在运行 `run` 的那个线程上创建、绘制和销毁。
thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

unsafe extern "system" fn fixture_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            VIEW.with(|v| {
                if let Some(v) = v.borrow().as_ref() {
                    let p = &v.pictures[v.current];
                    let (sw, sh) = (v.src.right - v.src.left, v.src.bottom - v.src.top);
                    unsafe {
                        // 先在内存表面上合成，再一次位块传输到窗口。
                        SetStretchBltMode(v.canvas.dc, COLORONCOLOR);
                        let _ = StretchBlt(v.canvas.dc, 0, 0, v.out_w, v.out_h, Some(p.dc), v.src.left, v.src.top, sw, sh, SRCCOPY);
                        // 图例及其右侧的边距不随地图移动。
                        let _ = BitBlt(
                            v.canvas.dc,
                            v.fixed_x,
                            0,
                            v.out_w - v.fixed_x,
                            v.out_h,
                            Some(p.dc),
                            v.fixed_x,
                            0,
                            SRCCOPY,
                        );
                        let _ = BitBlt(hdc, 0, 0, v.out_w, v.out_h, Some(v.canvas.dc), 0, 0, SRCCOPY);
                    }
                }
            });
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        // 每一帧都重画整个窗口；先擦除只会造成闪烁。
        WM_ERASEBKGND => LRESULT(1),
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn load(path: &Path) -> Result<Mat, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("无法读取 {}: {e}", path.display()))?;
    let buf = Vector::<u8>::from_slice(&bytes);
    let bgr = imdecode(&buf, IMREAD_COLOR).map_err(|e| format!("无法解码 {}: {e}", path.display()))?;
    if bgr.empty() {
        return Err(format!("无法解码 {}", path.display()));
    }
    Ok(bgr)
}

fn picture(bgr: &Mat) -> Result<Picture, String> {
    let mut bgra = Mat::default();
    cvt_color(bgr, &mut bgra, COLOR_BGR2BGRA, 0, AlgorithmHint::ALGO_HINT_DEFAULT)
        .map_err(|e| format!("bgr->bgra: {e}"))?;
    let (w, h) = (bgra.cols(), bgra.rows());
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // 自上而下的行
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [Default::default(); 1],
    };
    let mut bits: *mut c_void = ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|e| format!("CreateDIBSection: {e}"))?;
    let data = bgra.data_bytes().map_err(|e| format!("像素: {e}"))?;
    let len = (w as usize) * (h as usize) * 4;
    if data.len() < len || bits.is_null() {
        unsafe {
            let _ = DeleteObject(bitmap.into());
        }
        return Err("图像数据不连续".to_string());
    }
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), bits as *mut u8, len) };
    let dc = unsafe { CreateCompatibleDC(None) };
    let old = unsafe { SelectObject(dc, bitmap.into()) };
    Ok(Picture {
        dc,
        bitmap,
        old,
        width: w,
        height: h,
    })
}

/// 以输出为中心、缩放为 `scale`、带偏移时，`p` 的源矩形。
fn source_rect(p: &Picture, out_w: i32, out_h: i32, scale: f64, offset: (f64, f64)) -> RECT {
    let sw = (out_w as f64 / scale).round() as i32;
    let sh = (out_h as f64 / scale).round() as i32;
    let sw = sw.min(p.width).max(1);
    let sh = sh.min(p.height).max(1);
    let cx = out_w as f64 / 2.0 + offset.0;
    let cy = out_h as f64 / 2.0 + offset.1;
    let left = (cx - sw as f64 / 2.0).round() as i32;
    let top = (cy - sh as f64 / 2.0).round() as i32;
    let left = left.clamp(0, p.width - sw);
    let top = top.clamp(0, p.height - sh);
    RECT {
        left,
        top,
        right: left + sw,
        bottom: top + sh,
    }
}

/// 在 `output` 上显示 `image`（以及交替显示 `other`），持续 `motion.seconds` 秒。
pub fn run(output: &OutputInfo, image: &Path, other: Option<&Path>, motion: &Motion) -> Result<(), String> {
    let mut pictures = vec![picture(&load(image)?)?];
    if let Some(o) = other {
        pictures.push(picture(&load(o)?)?);
    }
    let (out_w, out_h) = (output.width() as i32, output.height() as i32);
    // 不动的那条带：从门控裁剪框的左缘到右缘，按本输出上这一帧所用的布局来算。第一个
    // 候选就是 16:9 或 21:9 输出显示的那个；它的图例位置就是夹具自己的图例位置。
    let layouts = arcradar_core::engine::layouts(out_w, out_h);
    let lay: Layout = layouts.last().copied().unwrap_or(Layout::new(arcradar_core::layout::Mode::Center, out_w, out_h));
    let fixed_x = gate::crop_rect(&lay).x0.clamp(0, out_w);

    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let class = w!("ArcRadarFixture");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(fixture_wndproc),
        hInstance: instance.into(),
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0),
            class,
            w!("ArcRadar fixture"),
            WS_POPUP | WS_VISIBLE,
            output.rect.left,
            output.rect.top,
            out_w,
            out_h,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW: {e}"))?;
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }

    let canvas = Canvas::new(out_w, out_h)?;
    VIEW.with(|v| {
        *v.borrow_mut() = Some(View {
            pictures,
            current: 0,
            src: RECT::default(),
            fixed_x,
            out_w,
            out_h,
            canvas,
        })
    });

    let started = Instant::now();
    let frame = Duration::from_secs_f64(1.0 / motion.fps.max(1.0));
    let (mut offset, mut scale) = ((0.0f64, 0.0f64), motion.scale.max(1.0));
    let (mut dir, mut zoom_dir) = ((1.0f64, 1.0f64), 1.0f64);
    let mut shown = usize::MAX;
    eprintln!(
        "fixture: {}x{}, fixed strip from x {fixed_x}, start zoom {:.2}, {:.0} s",
        out_w, out_h, motion.scale, motion.seconds
    );
    while started.elapsed().as_secs_f64() < motion.seconds {
        let t = started.elapsed().as_secs_f64();
        let current = if motion.period > 0.0 && VIEW.with(|v| v.borrow().as_ref().map(|v| v.pictures.len()).unwrap_or(1)) > 1 {
            (t / motion.period) as usize % 2
        } else {
            0
        };
        if current != shown {
            shown = current;
            eprintln!("fixture: {} at {t:.2} s", if current == 0 { "map" } else { "other picture" });
        }
        // 只对地图那张图做平移和缩放：另一张保持不动。
        if current == 0 {
            // 平移范围止于这张图自己的图例会进入移动部分的地方：`fixed_x` 往右的图例是用
            // 未移动的原图画的，再有一个放大后的图例滑到它上面，那只是夹具的假象，不是
            // 游戏的样子。往左和上下方向的界限是这张图的边缘。
            let grow = 1.0 - 1.0 / scale;
            let (min_x, max_x) = (-(out_w as f64 / 2.0) * grow, ((fixed_x - out_w / 2) as f64 * grow).max(0.0));
            let limit_y = (out_h as f64 / 2.0) * grow;
            offset.0 += motion.pan.0 * dir.0;
            offset.1 += motion.pan.1 * dir.1;
            if offset.0 > max_x || offset.0 < min_x {
                dir.0 = -dir.0;
                offset.0 = offset.0.clamp(min_x, max_x);
            }
            if offset.1.abs() > limit_y {
                dir.1 = -dir.1;
                offset.1 = offset.1.clamp(-limit_y, limit_y);
            }
            if motion.zoom != 1.0 {
                scale *= motion.zoom.powf(zoom_dir);
                if scale > 2.5 || scale < 1.05 {
                    zoom_dir = -zoom_dir;
                    scale = scale.clamp(1.05, 2.5);
                }
            }
        }
        VIEW.with(|v| {
            if let Some(v) = v.borrow_mut().as_mut() {
                v.current = current;
                let p = &v.pictures[current];
                v.src = source_rect(p, out_w, out_h, scale, offset);
            }
        });
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(frame);
    }
    VIEW.with(|v| *v.borrow_mut() = None);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    eprintln!("fixture: done");
    Ok(())
}
