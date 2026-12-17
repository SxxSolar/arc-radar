//! 屏幕截取：DXGI 桌面复制加暂存纹理回读，以及 GDI 兜底。
//!
//! 这里没有任何代码碰游戏进程或它的窗口：两条路径读的都是桌面表面。

use std::ffi::c_void;
use std::time::Instant;

use opencv::core::{AlgorithmHint, Mat};
use opencv::imgproc::{COLOR_BGRA2BGR, cvt_color};
use opencv::prelude::*;
use windows::Win32::Foundation::{E_FAIL, HMODULE, POINT, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_DENIED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIOutput,
    IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIFactory1, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, SRCCOPY,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::core::Interface;

/// 为本线程初始化 COM。已经是套间的线程保持原样：这时 `CoInitializeEx` 会报告
/// `RPC_E_CHANGED_MODE`，而 DXGI 两种线程模型都能用。
fn com_init() -> windows::core::Result<()> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        return Err(hr.into());
    }
    Ok(())
}

/// 一个桌面输出，也就是用户在显示设置里看到的那样。
#[derive(Clone, Debug)]
pub struct OutputInfo {
    pub device_name: String,
    pub rect: RECT,
    pub rotation: i32,
    pub is_primary: bool,
}

impl OutputInfo {
    pub fn width(&self) -> u32 {
        (self.rect.right - self.rect.left).max(0) as u32
    }
    pub fn height(&self) -> u32 {
        (self.rect.bottom - self.rect.top).max(0) as u32
    }
}

fn fail(msg: &'static str) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, msg)
}

fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

/// 按 `DXGI_OUTPUT_DESC.DesktopCoordinates` 枚举输出。
///
/// `monitor = 1` 是桌面原点为 (0, 0) 的输出 —— 主显示器。更大的序号按桌面坐标顺序排列，
/// 绝不按适配器/枚举顺序：本机有两个虚拟显示适配器，否则选中哪个不可预测。
pub fn list_outputs() -> windows::core::Result<Vec<OutputInfo>> {
    com_init()?;
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut out = Vec::new();
    let mut ai = 0u32;
    loop {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(ai) } {
            Ok(a) => a,
            Err(_) => break,
        };
        let mut oi = 0u32;
        loop {
            let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(oi) } {
                Ok(o) => o,
                Err(_) => break,
            };
            let desc: DXGI_OUTPUT_DESC = unsafe { output.GetDesc()? };
            let r = desc.DesktopCoordinates;
            if r.right > r.left && r.bottom > r.top {
                out.push(OutputInfo {
                    device_name: wide(desc.DeviceName.as_ptr()),
                    rect: r,
                    rotation: desc.Rotation.0,
                    is_primary: r.left == 0 && r.top == 0,
                });
            }
            oi += 1;
        }
        ai += 1;
    }
    out.sort_by_key(|o| (!o.is_primary, o.rect.left, o.rect.top, o.device_name.clone()));
    Ok(out)
}

pub fn pick_output(list: &[OutputInfo], monitor: usize) -> Option<OutputInfo> {
    if monitor == 0 {
        return None;
    }
    list.get(monitor - 1).cloned()
}

/// 一个输出报告的自身颜色信息：DXGI 色彩空间、它是否为高动态范围，以及显示器的峰值亮度
/// （单位尼特）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputColor {
    pub color_space: i32,
    pub hdr: bool,
    pub max_luminance: f32,
}

/// 覆盖 `rect` 的输出的色彩空间。找不到该输出或报告其色彩空间的接口时为 `None`。
pub fn output_hdr(rect: RECT) -> Option<OutputColor> {
    let _ = com_init();
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1().ok()? };
    let mut ai = 0u32;
    loop {
        let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(ai) } {
            Ok(a) => a,
            Err(_) => return None,
        };
        let mut oi = 0u32;
        loop {
            let output: IDXGIOutput = match unsafe { adapter.EnumOutputs(oi) } {
                Ok(o) => o,
                Err(_) => break,
            };
            if unsafe { output.GetDesc().ok()? }.DesktopCoordinates == rect {
                let o6: IDXGIOutput6 = output.cast().ok()?;
                let desc = unsafe { o6.GetDesc1().ok()? };
                let space = desc.ColorSpace.0;
                // PQ（ST.2084）和 HLG 传递函数正是让输出成为 HDR 的原因；列出的其它空间
                // 都是标准动态范围。15 是带 P2020 基色的 YCbCr studio G22：广色域 SDR 输出。
                let hdr = matches!(space, 12 | 13 | 14 | 16 | 18 | 19);
                return Some(OutputColor {
                    color_space: space,
                    hdr,
                    max_luminance: desc.MaxLuminance,
                });
            }
            oi += 1;
        }
        ai += 1;
    }
}

/// 优先用硬件 D3D11 设备；只有在没有 GPU 时才用 WARP，好让回读路径仍能被验证。
pub fn create_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let levels = [D3D_FEATURE_LEVEL_11_0];
    unsafe {
        let mut device = None;
        let mut context = None;
        let hw = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            7,
            Some(&mut device),
            None,
            Some(&mut context),
        );
        if hw.is_ok() {
            return Ok((device.unwrap(), context.unwrap()));
        }
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            7,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        eprintln!("note: no hardware D3D11 device; using WARP");
        Ok((device.unwrap(), context.unwrap()))
    }
}

/// 用的是哪个复制入口。把它报告出来，测得的数字才能说明来源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DupPath {
    Output5,
    Output1,
}

impl DupPath {
    pub fn label(self) -> &'static str {
        match self {
            DupPath::Output5 => "IDXGIOutput5::DuplicateOutput1",
            DupPath::Output1 => "IDXGIOutput1::DuplicateOutput",
        }
    }
}

/// 从一帧里拷出来的一个矩形：它的暂存纹理和 CPU 缓冲区。
struct Region {
    width: u32,
    height: u32,
    tex: ID3D11Texture2D,
    buf: Vec<u8>,
}

impl Region {
    fn new(device: &ID3D11Device, width: u32, height: u32) -> windows::core::Result<Self> {
        Ok(Self {
            width,
            height,
            tex: make_texture(device, width, height)?,
            buf: vec![0u8; width as usize * height as usize * 4],
        })
    }
}

/// 要从一帧里拷出什么。复制的纹理只在帧被释放之前有效，所以调用方必须在取帧之前说明。
enum Keep<'a> {
    /// 整个输出，拷进整帧暂存纹理。
    Full,
    /// 这些矩形，拷进各区域暂存纹理，顺序与给出时一致。
    Regions(&'a [RECT]),
}

pub struct DesktopDup {
    pub path: DupPath,
    pub output: OutputInfo,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    /// 取得的桌面图像的整帧 BGRA 暂存副本。
    frame: ID3D11Texture2D,
    /// 上一次 `acquire_regions` 调用里各矩形的暂存纹理和 CPU 缓冲区，顺序与给出时一致。
    /// 尺寸不变时复用。
    regions: Vec<Region>,
    /// `frame` 里是否存着最近一次取得的桌面图像。只为区域而取的帧不会填充它，
    /// 于是它里面是更旧的图像，或者什么都没有。
    full_current: bool,
    /// 这一帧的脏矩形和移动目标矩形，以屏幕像素表示。只用于诊断；参见 `device` 旁边的说明。
    change_rects: Vec<RECT>,
    /// 为整个输出预分配的 CPU 缓冲区，用于行带填充的情况。
    full_buf: Vec<u8>,
    move_rects: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    dirty_rects: Vec<RECT>,
    pub last_frame_info: Option<DXGI_OUTDUPL_FRAME_INFO>,
    pub last_dirty: usize,
    pub last_move: usize,
    pub timeouts: u64,
    pub frames: u64,
}

impl DesktopDup {
    pub fn create(output: &OutputInfo) -> windows::core::Result<Self> {
        let (device, context) = create_device()?;
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };

        // 按桌面矩形匹配；不信任枚举顺序。
        let mut target: Option<IDXGIOutput> = None;
        let mut ai = 0u32;
        'outer: loop {
            let adapter: IDXGIAdapter1 = match unsafe { factory.EnumAdapters1(ai) } {
                Ok(a) => a,
                Err(_) => break,
            };
            let mut oi = 0u32;
            loop {
                let o: IDXGIOutput = match unsafe { adapter.EnumOutputs(oi) } {
                    Ok(o) => o,
                    Err(_) => break,
                };
                if unsafe { o.GetDesc()? }.DesktopCoordinates == output.rect {
                    target = Some(o);
                    break 'outer;
                }
                oi += 1;
            }
            ai += 1;
        }
        let target = target.ok_or_else(|| fail("target output not found by DesktopCoordinates"))?;
        let formats = [DXGI_FORMAT_B8G8R8A8_UNORM];
        let (dup, path) = unsafe {
            match target.cast::<IDXGIOutput5>() {
                Ok(o5) => match o5.DuplicateOutput1(&device, 0, &formats) {
                    Ok(d) => (d, DupPath::Output5),
                    Err(e) => {
                        eprintln!(
                            "note: DuplicateOutput1 failed ({e}); trying IDXGIOutput1::DuplicateOutput"
                        );
                        let o1: IDXGIOutput1 = target.cast()?;
                        (o1.DuplicateOutput(&device)?, DupPath::Output1)
                    }
                },
                Err(_) => {
                    let o1: IDXGIOutput1 = target.cast()?;
                    (o1.DuplicateOutput(&device)?, DupPath::Output1)
                }
            }
        };

        let (w, h) = (output.width(), output.height());
        let frame = make_texture(&device, w, h)?;
        Ok(Self {
            path,
            output: output.clone(),
            device,
            context,
            dup,
            frame,
            regions: Vec::new(),
            full_current: false,
            change_rects: Vec::new(),
            full_buf: vec![0u8; (w as usize) * (h as usize) * 4],
            move_rects: vec![
                DXGI_OUTDUPL_MOVE_RECT {
                    SourcePoint: POINT { x: 0, y: 0 },
                    DestinationRect: RECT::default(),
                };
                64
            ],
            dirty_rects: vec![RECT::default(); 256],
            last_frame_info: None,
            last_dirty: 0,
            last_move: 0,
            timeouts: 0,
            frames: 0,
        })
    }

    /// 取一帧，并把整幅桌面图像拷进整帧暂存纹理。`Ok(false)` 表示桌面在超时时间内没有变化，
    /// 或者会话还没交付过带图像的帧。
    pub fn acquire(&mut self, timeout_ms: u32) -> windows::core::Result<bool> {
        self.take(timeout_ms, Keep::Full)
    }

    /// 取一帧，只把其中的 `rects`（桌面像素）拷进 [`read_region`](Self::read_region) 读取的
    /// 暂存纹理。
    ///
    /// 空闲探测读的是 3440x1440 桌面上的两条带，500 万像素里的 31 000 个：它以前做的整帧
    /// 拷贝在动画桌面上实测每轮 1.1 ms。
    pub fn acquire_regions(&mut self, timeout_ms: u32, rects: &[RECT]) -> windows::core::Result<bool> {
        self.take(timeout_ms, Keep::Regions(rects))
    }

    /// 以输出像素表示的桌面矩形，裁剪到输出范围内，至少 1x1：`(left, top, width, height)`。
    fn clip(&self, r: RECT) -> (u32, u32, u32, u32) {
        let left = (r.left - self.output.rect.left).max(0) as u32;
        let top = (r.top - self.output.rect.top).max(0) as u32;
        let right = (r.right - self.output.rect.left)
            .min(self.output.width() as i32)
            .max(left as i32 + 1) as u32;
        let bottom = (r.bottom - self.output.rect.top)
            .min(self.output.height() as i32)
            .max(top as i32 + 1) as u32;
        (left, top, right - left, bottom - top)
    }

    fn take(&mut self, timeout_ms: u32, keep: Keep<'_>) -> windows::core::Result<bool> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        unsafe {
            match self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    self.timeouts += 1;
                    // 什么都没变，所以就是什么都没变：询问发生了什么的调用方必须得到
                    // 「什么都没有」，而不是又被塞一次上一帧的矩形。
                    self.change_rects.clear();
                    self.last_dirty = 0;
                    self.last_move = 0;
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        if info.LastPresentTime == 0 {
            // 会话创建之后桌面还没呈现过任何内容时，会话也会报告一帧，而那一帧的纹理是空的。
            // 实测：新建会话的第一次获取读到全零且没有脏矩形，下一次才读到桌面。没有呈现
            // 时间的帧不算帧。
            unsafe { let _ = self.dup.ReleaseFrame(); }
            self.change_rects.clear();
            self.last_dirty = 0;
            self.last_move = 0;
            return Ok(false);
        }
        self.frames += 1;
        self.last_frame_info = Some(info);

        self.read_change_rects();

        // 一切都在帧被释放之前拷出来。复制的纹理只在那之前有效：在那之后做的拷贝读到的是
        // 该表面被回收后的内容，也就是后来某次呈现的帧，或者什么都没有。
        let copied = (|| -> windows::core::Result<()> {
            let src: ID3D11Texture2D = resource
                .as_ref()
                .ok_or_else(|| fail("AcquireNextFrame returned no desktop resource"))?
                .cast()?;
            match keep {
                Keep::Full => {
                    self.full_current = true;
                    unsafe { self.context.CopyResource(&self.frame, &src) }
                }
                Keep::Regions(rects) => {
                    self.full_current = false;
                    for (i, r) in rects.iter().enumerate() {
                        let (left, top, w, h) = self.clip(*r);
                        if self.regions.len() <= i {
                            self.regions.push(Region::new(&self.device, w, h)?);
                        } else if self.regions[i].width != w || self.regions[i].height != h {
                            self.regions[i] = Region::new(&self.device, w, h)?;
                        }
                        let dst: ID3D11Resource = self.regions[i].tex.clone().cast()?;
                        let src_box = D3D11_BOX {
                            left,
                            top,
                            front: 0,
                            right: left + w,
                            bottom: top + h,
                            back: 1,
                        };
                        unsafe {
                            self.context
                                .CopySubresourceRegion(&dst, 0, 0, 0, 0, &src, 0, Some(&src_box));
                        }
                    }
                }
            }
            Ok(())
        })();
        unsafe { let _ = self.dup.ReleaseFrame(); }
        copied.map(|()| true)
    }

    /// `(frames, timeouts)`：复制交付了多少帧，以及有多少次获取没发现新内容。
    pub fn counters(&self) -> (u64, u64) {
        (self.frames, self.timeouts)
    }

    /// [`read_full_bgr`](Self::read_full_bgr) 读到的会不会是最近一次取得的桌面图像，
    /// 而不是更旧的图像或空纹理。
    pub fn full_current(&self) -> bool {
        self.full_current
    }

    /// 上一次 `acquire_regions` 调用里第 `i` 个矩形的像素：`width * height * 4` 字节的 BGRA。
    pub fn read_region(&mut self, i: usize) -> windows::core::Result<&[u8]> {
        let region = self.regions.get_mut(i).ok_or_else(|| fail("no such region"))?;
        let row = region.width as usize * 4;
        // D3D11 的调用接收 `ID3D11Resource`；纹理就是，而 `cast` 是一次 `AddRef`，
        // 所以同一纹理的第二个句柄没有开销。
        let tex: ID3D11Resource = region.tex.clone().cast()?;
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let src = mapped.pData as *const u8;
            for y in 0..region.height as usize {
                std::ptr::copy_nonoverlapping(
                    src.add(y * mapped.RowPitch as usize),
                    region.buf.as_mut_ptr().add(y * row),
                    row,
                );
            }
            self.context.Unmap(&tex, 0);
        }
        Ok(&region.buf[..row * region.height as usize])
    }

    /// 最近一次取得的整帧，保持截取交付时的样子 —— BGRA —— 只在 `read` 运行期间有效。
    /// 图像借用已映射的暂存纹理，`read` 返回时就解除映射；调用结束后不得再持有该图像。
    pub fn with_full_frame<R>(&mut self, read: impl FnOnce(&Mat) -> Result<R, String>) -> Result<R, String> {
        let (w, h) = (self.output.width() as i32, self.output.height() as i32);
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.frame, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("map: {e}"))?;
            // SAFETY: 已映射的子资源在 `Unmap` 之前有 `RowPitch * h` 字节可读，而 `Unmap`
            // 发生在 `read` 返回之后，图像头描述的正是这么多字节。
            let result = match Mat::new_rows_cols_with_data_unsafe(
                h,
                w,
                opencv::core::CV_8UC4,
                mapped.pData,
                mapped.RowPitch as usize,
            ) {
                Ok(image) => read(&image),
                Err(e) => Err(format!("frame header: {e}")),
            };
            self.context.Unmap(&self.frame, 0);
            result
        }
    }

    /// 最近一次取得的整帧，转成 BGR，直接从已映射的暂存纹理转换而来。
    ///
    /// 先把帧读进 CPU 缓冲区再做转换，每帧要多付一次 20 MB 的拷贝，而这次拷贝是转换用不
    /// 着的：颜色转换本身就是对像素的那唯一一遍遍历。
    ///
    /// 这一遍是 500 万像素，跑在调用方设置好的线程池上。它不自己设置线程池大小：改线程池
    /// 大小会重建 OpenCV 的线程池，每帧重建两次。
    pub fn read_full_bgr(&mut self, dst: &mut Mat) -> Result<(), String> {
        self.read_full_bgr_timed(dst).map(|_| ())
    }

    /// 同上，另外返回 GPU 到 CPU 的映射耗时和颜色转换耗时，单位毫秒：回读的两个半程。
    pub fn read_full_bgr_timed(&mut self, dst: &mut Mat) -> Result<(f64, f64), String> {
        let (w, h) = (self.output.width() as usize, self.output.height() as usize);
        let row = w * 4;
        unsafe {
            let t_map = Instant::now();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.frame, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("map: {e}"))?;
            let map_ms = t_map.elapsed().as_secs_f64() * 1000.0;
            let pitch = mapped.RowPitch as usize;
            let t_convert = Instant::now();
            let result = if pitch == row {
                // SAFETY: 已映射的子资源在 `Unmap` 之前有 `pitch * h` 字节可读，而
                // `pitch == row` 让各行连成一整块 `row * h` 字节。
                let pixels = std::slice::from_raw_parts(mapped.pData as *const u8, row * h);
                bgr_from_bgra(pixels, w as i32, h as i32, dst)
            } else {
                // 行带填充：必须先把各行紧凑排好，才能成为一幅图像。
                let src = mapped.pData as *const u8;
                for y in 0..h {
                    std::ptr::copy_nonoverlapping(
                        src.add(y * pitch),
                        self.full_buf.as_mut_ptr().add(y * row),
                        row,
                    );
                }
                bgr_from_bgra(&self.full_buf, w as i32, h as i32, dst)
            };
            let convert_ms = t_convert.elapsed().as_secs_f64() * 1000.0;
            self.context.Unmap(&self.frame, 0);
            result.map(|()| (map_ms, convert_ms))
        }
    }

    /// 把这一帧的脏矩形和移动矩形读进 `self.change_rects`。
    fn read_change_rects(&mut self) {
        unsafe {
            let mut need = 0u32;
            let _ = self.dup.GetFrameMoveRects(0, std::ptr::null_mut(), &mut need);
            self.last_move = 0;
            if need > 0 {
                let n = (need as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>())
                    .min(self.move_rects.len());
                let mut got = (n * std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32;
                if self
                    .dup
                    .GetFrameMoveRects(got, self.move_rects.as_mut_ptr(), &mut got)
                    .is_ok()
                {
                    self.last_move = got as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                }
            }
            let mut need = 0u32;
            let _ = self
                .dup
                .GetFrameDirtyRects(0, std::ptr::null_mut(), &mut need);
            self.last_dirty = 0;
            if need > 0 {
                let n = (need as usize / std::mem::size_of::<RECT>()).min(self.dirty_rects.len());
                let mut got = (n * std::mem::size_of::<RECT>()) as u32;
                if self
                    .dup
                    .GetFrameDirtyRects(got, self.dirty_rects.as_mut_ptr(), &mut got)
                    .is_ok()
                {
                    self.last_dirty = got as usize / std::mem::size_of::<RECT>();
                }
            }
        }
        self.change_rects.clear();
        for r in self.dirty_rects.iter().take(self.last_dirty) {
            self.change_rects.push(*r);
        }
        // 移动矩形意味着目标区域变了；它的源区域现在是过期的。
        for m in self.move_rects.iter().take(self.last_move) {
            self.change_rects.push(m.DestinationRect);
        }
    }

    // 故意不使用帧的脏矩形。在本机上实测（3440x1440，`IDXGIOutput5::DuplicateOutput1`）：
    // 屏幕以 60 Hz 动画时，每一帧都报告零个脏矩形和零个移动矩形，所以拿它们回答
    // 「这块区域变了吗」永远是「没有」。只用了 `acquire` 回答的「桌面到底有没有变」。

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }
}

/// 把 BGRA 像素（`width * height * 4` 字节）转成 BGR 写进 `dst`，`dst` 的尺寸和类型已经
/// 合适时会被复用。转换跑在调用方设置好的 OpenCV 线程池上。
pub fn bgr_from_bgra(pixels: &[u8], width: i32, height: i32, dst: &mut Mat) -> Result<(), String> {
    let need = (width as usize) * (height as usize) * 4;
    if pixels.len() < need {
        return Err(format!("frame has {} bytes, need {need}", pixels.len()));
    }
    // 把一行字节重塑成 `height` 行 BGRA：只是一个视图，没有拷贝。
    let flat = Mat::from_slice(&pixels[..need]).map_err(|e| format!("wrap: {e}"))?;
    let bgra = flat.reshape(4, height).map_err(|e| format!("reshape: {e}"))?;
    cvt_color(&bgra, dst, COLOR_BGRA2BGR, 0, AlgorithmHint::ALGO_HINT_DEFAULT)
        .map_err(|e| format!("bgra->bgr: {e}"))
}

fn make_texture(device: &ID3D11Device, w: u32, h: u32) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w.max(1),
        Height: h.max(1),
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(|| fail("CreateTexture2D returned nothing"))
}

/// GDI 屏幕截取：每种不同的区域尺寸一个内存 DC 加一个 DIB。
///
/// 区域被位块传输到尺寸恰好等于该区域的 DIB 的 (0, 0) 处，所以 `GetDIBits` 读的是宽度为
/// `rw` 的 DIB 的 `rh` 行：图像头、步幅和行数三者一致，读取只花该区域那几个字节。之前有
/// 两种写法是错的，保留在这里作为现在这种写法的原因：从整输出 DIB 读 `rh` 行写进全宽步幅
/// 会让每一行都错位；而为一个小区域读整张 DIB，每轮空闲探测要花 19.8 MB（19.6 ms，预算
/// 只有 1 ms）。
///
/// 每个表面既拥有自己的位图，也拥有自己的内存 DC，因为一个 DC 同时只能选入一张位图：
/// 多个表面共用一个 DC 会让选入状态取决于抓取顺序，进而悄悄返回另一个表面的像素。表面
/// 按尺寸缓存，因为空闲探测要读三个不同尺寸的区域，每次抓取都重新分配比截取本身还贵。
pub struct GdiCapture {
    /// 缓存的屏幕 DC，在截取对象的整个生命周期内保留（常驻 DC / DIB）。
    screen_dc: HDC,
    surfaces: Vec<GdiSurface>,
}

struct GdiSurface {
    width: u32,
    height: u32,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    buf: Vec<u8>,
    info: BITMAPINFO,
}

impl GdiCapture {
    pub fn create(output: &OutputInfo) -> windows::core::Result<Self> {
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(fail("GetDC failed"));
            }
            let mut me = Self {
                screen_dc: screen,
                surfaces: Vec::new(),
            };
            me.surface(output.width().max(1), output.height().max(1))?;
            Ok(me)
        }
    }

    /// 找到或创建 `w x h` 的表面。每种尺寸只分配一次。
    fn surface(&mut self, w: u32, h: u32) -> windows::core::Result<&mut GdiSurface> {
        if let Some(i) = self.surfaces.iter().position(|s| s.width == w && s.height == h) {
            return Ok(&mut self.surfaces[i]);
        }
        unsafe {
            let screen = self.screen_dc;
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, w as i32, h as i32);
            if dc.is_invalid() || bitmap.is_invalid() {
                return Err(fail("CreateCompatibleDC/Bitmap failed"));
            }
            let old = SelectObject(dc, bitmap.into());
            self.surfaces.push(GdiSurface {
                width: w,
                height: h,
                dc,
                bitmap,
                old,
                buf: vec![0u8; (w as usize) * (h as usize) * 4],
                info: BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: w as i32,
                        biHeight: -(h as i32), // 自上而下的行
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0 as u32,
                        biSizeImage: 0,
                        biXPelsPerMeter: 0,
                        biYPelsPerMeter: 0,
                        biClrUsed: 0,
                        biClrImportant: 0,
                    },
                    bmiColors: [Default::default(); 1],
                },
            });
        }
        Ok(self.surfaces.last_mut().unwrap())
    }

    /// 把 `region`（屏幕像素）`BitBlt` 进匹配的 DIB，再用 `GetDIBits` 读进它的 CPU 缓冲区。
    /// 返回恰好 `rw * rh * 4` 字节。
    pub fn grab(&mut self, region: RECT) -> windows::core::Result<&[u8]> {
        let rw = (region.right - region.left).max(1) as u32;
        let rh = (region.bottom - region.top).max(1) as u32;
        let screen = self.screen_dc;
        let surf = self.surface(rw, rh)?;
        unsafe {
            let ok = BitBlt(
                surf.dc,
                0,
                0,
                rw as i32,
                rh as i32,
                Some(screen),
                region.left,
                region.top,
                SRCCOPY,
            );
            ok?;
            let lines = GetDIBits(
                surf.dc,
                surf.bitmap,
                0,
                rh,
                Some(surf.buf.as_mut_ptr() as *mut c_void),
                &mut surf.info,
                DIB_RGB_COLORS,
            );
            if lines == 0 {
                return Err(fail("GetDIBits failed"));
            }
        }
        let len = (rw as usize) * (rh as usize) * 4;
        Ok(&surf.buf[..len])
    }

}

impl Drop for GdiCapture {
    fn drop(&mut self) {
        unsafe {
            for s in &self.surfaces {
                SelectObject(s.dc, s.old);
                let _ = DeleteObject(s.bitmap.into());
                let _ = DeleteDC(s.dc);
            }
            ReleaseDC(None, self.screen_dc);
        }
    }
}

/// 两个 BGRA 缓冲区之间的平均绝对差，0..=255。用来比较桌面复制的回读与同一区域的 GDI 抓取。
pub fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    let n = a.len().min(b.len());
    if n == 0 {
        return 0.0;
    }
    let mut sum = 0u64;
    for i in 0..n {
        sum += (a[i] as i32 - b[i] as i32).unsigned_abs() as u64;
    }
    sum as f64 / n as f64
}

pub fn is_access_denied(e: &windows::core::Error) -> bool {
    e.code() == DXGI_ERROR_ACCESS_DENIED
}
