//! 标记徽标：精灵是什么，以及它是从哪张位图画出来的。
//!
//! 徽标由 Direct2D 画进一张尺寸等于其显示尺寸的位图 —— 每种
//! `(icon, shape, colour, ring, size)` 组合只画一次 —— 之后像任何别的位图一样绘制：每个
//! 精灵每帧一次 `DrawBitmap`，落在整像素上，所以没有任何重采样。
//!
//! 字形是来自 [`crate::icons`] 的 SVG 路径（game-icons.net，或本项目自己画的少数几个），
//! 由 Direct2D 自带的 SVG 支持渲染（`ID2D1DeviceContext5`，需要 Windows 10 创意者更新及
//! 更高版本）：一个 `viewBox`、一条 `path`、一个 `fill`。

use std::collections::HashMap;

use windows::Foundation::Numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1DeviceContext3, ID2D1DeviceContext5, ID2D1Image, ID2D1SolidColorBrush,
    ID2D1StrokeStyle, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_ELLIPSE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::Interface;

use crate::icons;

/// 精灵被画成什么样子。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    /// 带深色描边和白色字形的彩色圆盘：除出口之外的所有种类。
    Disc,
    /// 带深色字形的白色圆角方块：出口。
    Tile,
    /// 纯字形原语（测试直接检验字形几何与缓存复用）。
    #[allow(dead_code)]
    Bare,
    /// 颜色为 `color` 的实心圆，上面什么都没有：计数后面的圆点。
    Dot,
    /// 实心琥珀五角星（带深色细描边）：活动专属点的左上角星角标。
    Star,
}

/// 一个精灵，以 (x, y) 为中心。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sprite {
    pub x: f32,
    pub y: f32,
    /// 徽标的直径，单位为显示器像素；对裸字形则是字形框的边长。
    pub size: f32,
    /// [`crate::icons::ICONS`] 的下标；圆点不用。
    pub icon: u16,
    pub shape: Shape,
    /// 圆盘的填充色，裸字形时的字形颜色，圆点的颜色。
    pub color: [u8; 3],
    /// 徽标外面的圆环，有环时才填。
    pub ring: Option<[u8; 3]>,
    /// 是否为活动专属加粗环：`0.0` 为普通细贴边环，`1.0` 为加粗外扩 2–3px 的醒目琥珀外环。
    pub rim: f32,
    /// 整个精灵的不透明度。
    pub alpha: f32,
}

/// 徽标填充和字形的不透明度。
const FILL_ALPHA: f32 = 0.78;
const GLYPH_ALPHA: f32 = 0.95;
/// 圆盘的深色描边：它的不透明度，以及它占徽标直径的比例（18 像素徽标上的 1.5 个参考像素）。
const OUTLINE_ALPHA: f32 = 0.60;
const OUTLINE_W: f32 = 1.5 / 18.0;
/// 字形框占徽标直径的比例。
const GLYPH_SHARE: f32 = 0.62;
/// 圆环的宽度，以及圆环与徽标之间的间隙，占徽标直径的比例。
///
/// 2026-12-27：环原来宽 2/18、离徽标 1/18（18 像素徽标上的 2 个和 1 个参考像素），实机反馈
/// 是「图标与外圈之间有空隙、边框线过粗」。现在环贴着徽标、宽 1/18：空隙没有了，线细了一半，
/// 环的外缘从徽标外 3/18 收到 1/18。徽标因此略小一圈（带环的圆盘从 4/3 收到 10/9 倍直径），
/// 而 `render::REACH` 是按旧尺寸取的上界，仍然够用。
pub const RING_W: f32 = 1.0 / 18.0;
pub const RING_GAP: f32 = 0.0;
/// 活动专属琥珀细外环：与常驻环同一宽度比例（1/18）、贴边无间隙，不臃肿；
/// 活动专属点的主要辨识度交给左上角的实心琥珀星角标。
pub const THICK_RING_W: f32 = 1.0 / 18.0;
pub const THICK_RING_GAP: f32 = 0.0;
pub const THICK_RING_MIN_W_PX: f32 = 1.25;
pub const THICK_RING_MIN_GAP_PX: f32 = 0.0;

/// 活动专属细外环的实际像素线宽。
pub fn thick_ring_width_px(body_diameter: f32) -> f32 {
    (THICK_RING_W * body_diameter).max(THICK_RING_MIN_W_PX)
}

/// 活动专属外环到徽标本体边缘的实际像素间隙。
pub fn thick_ring_gap_px(body_diameter: f32) -> f32 {
    (THICK_RING_GAP * body_diameter).max(THICK_RING_MIN_GAP_PX)
}
/// 出口方块的圆角半径，占其边长的比例。
const TILE_RADIUS: f32 = 0.20;
/// 带环的出口方块，位图每边比方块多出多少，占方块边长的比例。
///
/// 出口的环跟着方块的形状走（一条圆角方块描边），而不是套一个圆环：圆环要包住方块的四角，
/// 外缘半径就得是 (0.5 − 0.2)·√2 + 0.2 ≈ 0.62 倍边长，而环贴住方块之后外缘只在
/// 0.5 + 1/18 ≈ 0.56 —— 方块的四角会从环里戳出来。画成方块描边，环紧贴方块的边，只有四角
/// 伸得更远：0.62 + 1/18 ≈ 0.65，即每边多出 0.15；位图留到 0.16，36 px 的方块带环仍是
/// 48 px 的位图，与改之前一样。
const TILE_RING_REACH: f32 = 0.16;
/// 出口的字形，画在它的白色方块上。
const TILE_INK: [u8; 3] = [16, 18, 22];
/// 最大的徽标位图，每边像素数。徽标按显示尺寸绘制，所以只有测试精灵会超过它。
const MAX_PX: f32 = 256.0;

/// 环从主体边缘向外伸出多远，占主体直径的比例；没有环时为零。
///
/// 圆盘是 [`RING_W`] + [`RING_GAP`]；出口方块的环沿方块的边走，位图按四角留 [`TILE_RING_REACH`]。
fn ring_reach(s: &Sprite) -> f32 {
    match (s.ring, s.shape) {
        (None, _) => 0.0,
        (Some(_), Shape::Tile) => TILE_RING_REACH,
        (Some(_), _) => RING_W + RING_GAP,
    }
}

/// 精灵从中心向各个方向伸出多远：它的主体，加上它有环时的圆环 —— 最多 [`MAX_PX`]，
/// 也就是最大位图的尺寸。
pub fn extent(s: &Sprite) -> f32 {
    if s.rim > 0.5 {
        return (s.size + 2.0 * (thick_ring_gap_px(s.size) + thick_ring_width_px(s.size))).min(MAX_PX);
    }
    (s.size * (1.0 + 2.0 * ring_reach(s))).min(MAX_PX)
}

/// 精灵所绘制自的位图的边长，单位像素：它的伸展范围向上取整。
pub fn pixel_size(s: &Sprite) -> u32 {
    extent(s).ceil().clamp(2.0, MAX_PX) as u32
}

/// 徽标主体的直径，不含圆环。
fn body_size(s: &Sprite) -> f32 {
    if s.rim > 0.5 {
        s.size
    } else {
        let total = extent(s);
        total / (1.0 + 2.0 * ring_reach(s))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    icon: u16,
    shape: Shape,
    color: [u8; 3],
    ring: [u8; 3],
    thick: bool,
    px: u32,
}

/// 到目前为止生成的徽标位图。
#[derive(Default)]
pub struct Badges {
    cache: HashMap<Key, ID2D1Bitmap1>,
}

impl Badges {
    /// 精灵徽标的位图，首次使用时绘制。
    pub fn get(&mut self, dc: &ID2D1DeviceContext3, s: &Sprite) -> Result<&ID2D1Bitmap1, String> {
        let key = Key {
            icon: if s.shape == Shape::Dot { 0 } else { s.icon },
            shape: s.shape,
            color: s.color,
            ring: s.ring.unwrap_or([0; 3]),
            thick: s.rim > 0.5,
            px: pixel_size(s),
        };
        if !self.cache.contains_key(&key) {
            let bitmap = draw(dc, s, key.px)?;
            self.cache.insert(key, bitmap);
        }
        Ok(&self.cache[&key])
    }
}

/// 颜色的 `#rrggbb` 表示。
fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// 直通 alpha 颜色对应的画刷颜色。无论目标的 alpha 模式是什么，Direct2D 都把画刷颜色按
/// 直通 alpha 读取，并自己为预乘目标完成预乘；位图出来是预乘的 BGRA。
fn color(rgb: [u8; 3], alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: rgb[0] as f32 / 255.0,
        g: rgb[1] as f32 / 255.0,
        b: rgb[2] as f32 / 255.0,
        a: alpha.clamp(0.0, 1.0),
    }
}

/// 单位变换。`Matrix3x2::default()` 是零矩阵，会把它绘制的一切都塌缩成一个点 —— 在另一个
/// 徽标之后画的徽标丢掉了填充、描边和圆环，只剩下字形。
const IDENTITY: Matrix3x2 = Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: 0.0, m32: 0.0 };

/// 把一个徽标画进 `px` 像素的位图：圆环、主体、字形。
fn draw(dc: &ID2D1DeviceContext3, s: &Sprite, px: u32) -> Result<ID2D1Bitmap1, String> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        // 一个同时也能被作为源来绘制的目标：只有交换链的后台缓冲被标成不能。
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: 尺寸最多 256，又没有源数据，所以不会读到步幅。
    let bitmap = unsafe { dc.CreateBitmap(D2D_SIZE_U { width: px, height: px }, None, 0, &props) }
        .map_err(|e| format!("CreateBitmap（徽章）: {e}"))?;

    let d = px as f32;
    let c = d / 2.0;
    let body = body_size(s);
    let r = body / 2.0;
    let glyph_box = match s.shape {
        Shape::Bare => body,
        Shape::Star => body * 1.25,
        _ => GLYPH_SHARE * body,
    };
    let ink = hex(match s.shape {
        Shape::Tile => TILE_INK,
        Shape::Bare => s.color,
        _ => [255, 255, 255],
    });
    let dc5: ID2D1DeviceContext5 = dc
        .cast()
        .map_err(|e| format!("ID2D1DeviceContext3 → ID2D1DeviceContext5: {e}"))?;
    // SAFETY: 流一直活到本函数末尾文档被释放为止，而文档只在同一个块内被绘制。
    let document = if s.shape == Shape::Star {
        // 实心五角星：外深内亮，放在活动专属点左上角时不与右下角计数圆点冲突。
        let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\">\
            <path fill=\"#F9C417\" stroke=\"#101216\" stroke-width=\"4\" stroke-linejoin=\"round\" \
            d=\"M32 4 L39.6 23.4 L60.5 24.4 L44.2 37.8 L49.6 58 L32 46.4 L14.4 58 L19.8 37.8 L3.5 24.4 L24.4 23.4 Z\"/></svg>";
        unsafe {
            let stream = SHCreateMemStream(Some(svg.as_bytes())).ok_or("SHCreateMemStream 失败")?;
            Some(
                dc5.CreateSvgDocument(&stream, D2D_SIZE_F { width: glyph_box, height: glyph_box })
                    .map_err(|e| format!("CreateSvgDocument（星标）: {e}"))?,
            )
        }
    } else if s.shape == Shape::Dot {
        None
    } else {
        // 浅色圆盘上的白色字形 —— 突袭者补给箱几乎是白的 —— 没有自己的描边就看不清：
        // 圆盘的描边是它周围唯一深色的东西。描边宽 1 个参考像素，以字形边缘为中心，
        // 所以只露出一半；宽度以字形的 512 单位空间计。
        let edge = (s.shape == Shape::Disc).then_some(("#000000", 512.0 / (GLYPH_SHARE * 18.0)));
        let svg = icons::glyph_svg(s.icon, &ink, GLYPH_ALPHA, edge)
            .ok_or_else(|| format!("图标 {} 没有字形路径", s.icon))?;
        unsafe {
            let stream = SHCreateMemStream(Some(svg.as_bytes())).ok_or("SHCreateMemStream 失败")?;
            Some(
                dc5.CreateSvgDocument(&stream, D2D_SIZE_F { width: glyph_box, height: glyph_box })
                    .map_err(|e| format!("CreateSvgDocument（图标 {}）: {e}", s.icon))?,
            )
        }
    };
    let brush = |rgb: [u8; 3], alpha: f32| -> Result<ID2D1SolidColorBrush, String> {
        // SAFETY: 只是一个普通颜色；画刷属于该上下文所在的设备。
        unsafe { dc.CreateSolidColorBrush(&color(rgb, alpha), None) }
            .map_err(|e| format!("CreateSolidColorBrush（徽章）: {e}"))
    };
    let ring = match s.ring {
        Some(rgb) => Some(brush(rgb, 1.0)?),
        None => None,
    };
    let fill = match s.shape {
        Shape::Disc => Some(brush(s.color, FILL_ALPHA)?),
        Shape::Tile => Some(brush([255, 255, 255], GLYPH_ALPHA)?),
        Shape::Dot => Some(brush(s.color, 1.0)?),
        Shape::Bare | Shape::Star => None,
    };
    let outline = match s.shape {
        Shape::Disc => Some(brush([0, 0, 0], OUTLINE_ALPHA)?),
        _ => None,
    };

    // SAFETY: 该上下文没有在别的目标上绘制（调用方处在两帧之间），这里用到的每个对象都
    // 属于它的设备。无论结果如何，函数返回前都会清空目标。
    unsafe {
        dc.SetTarget(&bitmap);
        dc.BeginDraw();
        dc.Clear(None);
        let drawn = (|| -> Result<(), String> {
            if let Some(ring) = &ring {
                let thick = s.rim > 0.5;
                let width = if thick { THICK_RING_W * body } else { RING_W * body };
                if s.shape == Shape::Tile {
                    // 方块的环是一条圆角方块描边：它的内缘贴着方块，外缘在方块外一个环宽。
                    let grow = (if thick { thick_ring_gap_px(body) } else { RING_GAP * body }) + width / 2.0;
                    let rect = D2D_RECT_F {
                        left: c - r - grow,
                        top: c - r - grow,
                        right: c + r + grow,
                        bottom: c + r + grow,
                    };
                    let radius = TILE_RADIUS * body + grow;
                    dc.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius },
                        ring,
                        width,
                        None::<&ID2D1StrokeStyle>,
                    );
                } else {
                    // 圆环的描边以它的椭圆为中心，所以它从间隙的外沿一直铺到圆环的外缘。
                    let inner = r + if thick { thick_ring_gap_px(body) } else { RING_GAP * body };
                    let mid = inner + width / 2.0;
                    dc.DrawEllipse(
                        &D2D1_ELLIPSE { point: Vector2 { x: c, y: c }, radiusX: mid, radiusY: mid },
                        ring,
                        width,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
            }
            match s.shape {
                Shape::Disc => {
                    // 描边的外缘就是徽标的边缘：它的半径比徽标的小半个描边宽度。
                    let w = OUTLINE_W * body;
                    let edge = D2D1_ELLIPSE {
                        point: Vector2 { x: c, y: c },
                        radiusX: r - w / 2.0,
                        radiusY: r - w / 2.0,
                    };
                    if let Some(fill) = &fill {
                        dc.FillEllipse(&edge, fill);
                    }
                    if let Some(outline) = &outline {
                        dc.DrawEllipse(&edge, outline, w, None::<&ID2D1StrokeStyle>);
                    }
                }
                Shape::Tile => {
                    let rect = D2D_RECT_F { left: c - r, top: c - r, right: c + r, bottom: c + r };
                    let radius = TILE_RADIUS * body;
                    if let Some(fill) = &fill {
                        dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }, fill);
                    }
                }
                Shape::Dot => {
                    if let Some(fill) = &fill {
                        dc.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { x: c, y: c }, radiusX: r, radiusY: r }, fill);
                    }
                }
                Shape::Bare | Shape::Star => {}
            }
            if let Some(document) = &document {
                // 文档的视口就是它在当前变换原点处的框。
                dc.SetTransform(&Matrix3x2 {
                    m11: 1.0,
                    m12: 0.0,
                    m21: 0.0,
                    m22: 1.0,
                    m31: c - glyph_box / 2.0,
                    m32: c - glyph_box / 2.0,
                });
                dc5.DrawSvgDocument(document);
                dc.SetTransform(&IDENTITY);
            }
            Ok(())
        })();
        let ended = dc.EndDraw(None, None).map_err(|e| format!("EndDraw（徽章）: {e}"));
        dc.SetTarget(None::<&ID2D1Image>);
        drawn?;
        ended?;
    }
    Ok(bitmap)
}

/// 测试用的设备上下文：建立在叠加层所用的同一个 D3D11 设备上的 D2D 设备。
#[cfg(test)]
fn test_context() -> Result<ID2D1DeviceContext3, String> {
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1Factory1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_MULTI_THREADED,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;

    let (device, _) = crate::capture::create_device().map_err(|e| format!("D3D11 设备: {e}"))?;
    // SAFETY: 普通的对象创建；函数返回时除交出去的那个上下文外，每个对象都被释放。
    unsafe {
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)
            .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
        let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("IDXGIDevice: {e}"))?;
        let d2d = factory.CreateDevice(&dxgi).map_err(|e| format!("CreateDevice: {e}"))?;
        d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
            .and_then(|c| c.cast())
            .map_err(|e| format!("CreateDeviceContext: {e}"))
    }
}

/// 画进 CPU 可读位图里的徽标像素：`px * px` 的预乘 BGRA。
///
/// 徽标画进与叠加层所用的同一种位图 —— 一个同时也能被作为源来绘制的目标 —— 再拷进一张
/// 可读的位图。`CPU_READ` 要求 `CANNOT_DRAW` 且不能带任何别的标志，所以一张位图不能两者
/// 兼得。
#[cfg(test)]
fn pixels(dc: &ID2D1DeviceContext3, s: &Sprite) -> Result<Vec<u8>, String> {
    use windows::Win32::Graphics::Direct2D::{
        D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_MAP_OPTIONS_READ,
    };

    let px = pixel_size(s);
    let drawn = draw(dc, s, px)?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: 尺寸最多 256，又没有源数据，所以不会读到步幅。
    let readable = unsafe { dc.CreateBitmap(D2D_SIZE_U { width: px, height: px }, None, 0, &props) }
        .map_err(|e| format!("CreateBitmap（读回）: {e}"))?;
    // SAFETY: 两张位图都是同一设备上 `px` 见方的，拷贝的是各自的全部。
    unsafe { readable.CopyFromBitmap(None, &drawn, None) }.map_err(|e| format!("CopyFromBitmap: {e}"))?;
    // SAFETY: 位图创建时带了 CPU_READ，而缓冲区每 `px` 个像素就是完整的一行。
    unsafe {
        let mapped = readable.Map(D2D1_MAP_OPTIONS_READ).map_err(|e| format!("Map: {e}"))?;
        let mut out = vec![0u8; (px * px * 4) as usize];
        for y in 0..px as usize {
            let row = std::slice::from_raw_parts(mapped.bits.add(y * mapped.pitch as usize), px as usize * 4);
            out[y * px as usize * 4..(y + 1) * px as usize * 4].copy_from_slice(row);
        }
        readable.Unmap().map_err(|e| format!("Unmap: {e}"))?;
        Ok(out)
    }
}

#[cfg(test)]
fn at(px: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * size + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

#[cfg(test)]
fn sprite(size: f32, shape: Shape, ring: Option<[u8; 3]>) -> Sprite {
    Sprite { x: 0.0, y: 0.0, size, icon: 0, shape, color: [1, 2, 3], ring, rim: 0.0, alpha: 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `size` 见方的位图里有多少像素满足 `pred`。
    fn count(px: &[u8], size: u32, pred: impl Fn([u8; 4]) -> bool) -> usize {
        (0..size)
            .flat_map(|y| (0..size).map(move |x| (x, y)))
            .filter(|&(x, y)| pred(at(px, size, x, y)))
            .count()
    }

    /// 从顶部沿中间一列往下走，第一个画了东西的像素。
    fn top_edge(px: &[u8], size: u32) -> [u8; 4] {
        (0..size)
            .map(|y| at(px, size, size / 2, y))
            .find(|p| p[3] > 0)
            .expect("something is drawn")
    }

    #[test]
    fn a_ring_reaches_as_far_as_its_own_width() {
        // 18 像素的徽标放大 2 倍：36 px。环贴住徽标、宽 1/18，所以带环的圆盘是 40 px
        // （改之前是 48 px：2/18 的环加 1/18 的空隙）。
        let disc = sprite(36.0, Shape::Disc, None);
        assert_eq!(extent(&disc), 36.0);
        assert_eq!(pixel_size(&disc), 36);
        let ringed = sprite(36.0, Shape::Disc, Some([249, 196, 23]));
        assert!((extent(&ringed) - 40.0).abs() < 0.01, "{}", extent(&ringed));
        assert_eq!(pixel_size(&ringed), 40);
        assert!((body_size(&ringed) - 36.0).abs() < 0.01, "{}", body_size(&ringed));
        // 出口方块的环跟着方块走，位图按四角留 0.16：36 px 的方块带环仍是 48 px 的位图，
        // 与改之前一样，而主体仍是 36 px。
        let tile = sprite(36.0, Shape::Tile, Some([53, 224, 106]));
        assert!((extent(&tile) - 47.52).abs() < 0.01, "{}", extent(&tile));
        assert_eq!(pixel_size(&tile), 48);
        assert!((body_size(&tile) - 36.0).abs() < 0.01, "{}", body_size(&tile));
        // 裸字形按给定尺寸绘制。
        assert_eq!(pixel_size(&sprite(20.0, Shape::Bare, None)), 20);
        // 尺寸向上取整到整像素，徽标绝不会超出自己的位图。
        assert_eq!(pixel_size(&sprite(35.2, Shape::Tile, None)), 36);
        assert_eq!(extent(&sprite(1e6, Shape::Disc, None)), MAX_PX);
        assert_eq!(pixel_size(&sprite(1e6, Shape::Disc, None)), MAX_PX as u32);
        assert_eq!(extent(&sprite(1e6, Shape::Disc, Some([1, 2, 3]))), MAX_PX);
        // 位图到顶时主体按比例缩小：带环的圆盘占 1 + 2/18，主体仍是位图的 9/10。
        assert_eq!(body_size(&sprite(1e6, Shape::Disc, Some([1, 2, 3]))), 230.4);
        assert_eq!(pixel_size(&sprite(0.0, Shape::Disc, None)), 2);
    }

    #[test]
    fn colours_are_written_as_six_hex_digits() {
        assert_eq!(hex([255, 255, 255]), "#ffffff");
        assert_eq!(hex([16, 18, 22]), "#101216");
        assert_eq!(hex([0, 0, 0]), "#000000");
    }

    #[test]
    fn a_dot_is_a_filled_circle_with_nothing_on_it() {
        let dc = test_context().expect("device context");
        let s = Sprite { size: 64.0, icon: 7, shape: Shape::Dot, color: [200, 100, 50], ..sprite(64.0, Shape::Dot, None) };
        let px = pixels(&dc, &s).expect("pixels");
        // 中心处是它自己的颜色且不透明；四角什么都没有。
        assert_eq!(at(&px, 64, 32, 32), [50, 100, 200, 255]);
        for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
            assert_eq!(at(&px, 64, x, y), [0, 0, 0, 0], "corner ({x}, {y})");
        }
        // 64 px 的圆覆盖 3,217 个像素（pi * 32^2）；抗锯齿的边缘像素再加几个百分点。其中
        // 每一个都是预乘后的圆点颜色：没有画任何字形。
        let drawn = count(&px, 64, |p| p[3] > 0);
        assert!((3000..=3450).contains(&drawn), "the dot covers {drawn} px");
        let other = count(&px, 64, |p| p[3] > 0 && (p[2] as i32 - 200 * p[3] as i32 / 255).abs() > 3);
        assert_eq!(other, 0, "pixels that are not the dot's colour");
        // 给它什么图标都没有区别。
        let other_icon = pixels(&dc, &Sprite { icon: 40, ..s.clone() }).expect("pixels");
        assert_eq!(other_icon, px);
    }

    #[test]
    fn a_disc_is_its_colour_at_78_percent_under_a_white_glyph_and_a_dark_rim() {
        let dc = test_context().expect("device context");
        let icon = icons::for_kind("containers", "security_breach");
        let s = Sprite { size: 128.0, icon, shape: Shape::Disc, color: [255, 0, 0], ..sprite(128.0, Shape::Disc, None) };
        let px = pixels(&dc, &s).expect("pixels");
        // 边缘：从顶部数第一个像素是盖在填充之上、60 % 的深色描边。
        let rim = top_edge(&px, 128);
        assert!(rim[0] < 40 && rim[1] < 40 && rim[2] < 40 && (100..=170).contains(&rim[3]), "rim {rim:?}");
        // 填充：种类颜色里的红色，78 %，已预乘，所以它的 alpha 就是它的红通道。
        let fill = count(&px, 128, |p| (190..=205).contains(&p[2]) && p[0] < 10 && p[1] < 10 && (p[3] as i32 - p[2] as i32).abs() <= 3);
        assert!(fill > 2000, "the fill covers {fill} px");
        // 字形：盖在填充之上、95 % 的白色。
        let glyph = count(&px, 128, |p| p[0] >= 238 && p[1] >= 238 && p[2] >= 238 && p[3] >= 238);
        assert!(glyph > 400, "the glyph covers {glyph} px");
        // 圆盘之外什么都没画。
        assert_eq!(at(&px, 128, 0, 0), [0, 0, 0, 0]);
        // 128 px 的圆盘半径是 64：没有像素落在它外面。
        let outside = (0..128u32)
            .flat_map(|y| (0..128u32).map(move |x| (x, y)))
            .filter(|&(x, y)| at(&px, 128, x, y)[3] > 0 && (f64::from(x) - 63.5).hypot(f64::from(y) - 63.5) > 64.5)
            .count();
        assert_eq!(outside, 0);
    }

    #[test]
    fn an_exit_is_a_white_tile_with_a_dark_glyph() {
        let dc = test_context().expect("device context");
        let icon = icons::for_kind("locations", "extraction");
        let s = Sprite { size: 88.0, icon, shape: Shape::Tile, color: [53, 224, 106], ..sprite(88.0, Shape::Tile, None) };
        let px = pixels(&dc, &s).expect("pixels");
        // 方块在一条边的中点处到达它的边缘（四角是圆的）：95 % 的白色，画了字形的地方是
        // 深色。
        let edge = top_edge(&px, 88);
        assert!(edge[0] > 200 && edge[1] > 200 && edge[2] > 200 && edge[3] > 200, "tile edge {edge:?}");
        let dark = count(&px, 88, |p| p[3] > 200 && p[0] < 60 && p[1] < 60 && p[2] < 60);
        assert!(dark > 200, "the exit's glyph has {dark} dark pixels");
        assert_eq!(at(&px, 88, 0, 0), [0, 0, 0, 0]);
    }

    /// 圆盘上的环：一圈琥珀色，直接贴在徽标上，中间没有空隙。
    #[test]
    fn a_disc_wears_a_thin_ring_that_touches_it() {
        let dc = test_context().expect("device context");
        let icon = icons::for_kind("containers", "med_crate");
        let s = Sprite {
            size: 96.0,
            icon,
            shape: Shape::Disc,
            color: [77, 210, 255],
            ring: Some([249, 196, 23]),
            ..sprite(96.0, Shape::Disc, None)
        };
        let px = pixels(&dc, &s).expect("pixels");
        // 96 px 的主体半径 48，环宽 1/18（5.3 px），外缘在 53.3：107 px 的位图。环带覆盖
        // 1,611 个像素（pi * (53.3^2 − 48^2)）；完全呈琥珀色的是那些两个边缘都没被抗锯齿
        // 碰到的像素。
        assert_eq!(pixel_size(&s), 107);
        let ring = count(&px, 107, |p| p == [23, 196, 249, 255]);
        assert!((1300..=1800).contains(&ring), "the ring covers {ring} px");
        // 沿中间一列：琥珀色从位图最外沿开始，3 px 之后就是徽标自己的深色描边 —— 中间
        // 没有任何透明的空隙。
        let column: Vec<[u8; 4]> = (0..20).map(|y| at(&px, 107, 53, y)).collect();
        let amber = column.iter().take_while(|p| p[0] < 60 && p[1] > 150 && p[2] > 200).count();
        assert!((2..=5).contains(&amber), "the ring is {amber} px tall on the column: {column:?}");
        let rim = column[amber + 1];
        assert!(rim[0] < 60 && rim[1] < 60 && rim[2] < 60, "the badge's dark rim follows the ring at once: {rim:?}");
        // 环之外什么都没有。
        assert_eq!(at(&px, 107, 0, 0), [0, 0, 0, 0]);
        assert_eq!(at(&px, 107, 106, 0), [0, 0, 0, 0]);
    }

    /// 活动专属点：细琥珀外环（1/18 宽、贴边）不臃肿；星角标是醒目的实心琥珀五角星。
    #[test]
    fn an_event_special_badge_wears_a_slim_ring_and_star_corner() {
        let dc = test_context().expect("device context");
        let s = Sprite {
            size: 36.0,
            rim: 1.0,
            ring: Some([249, 196, 23]),
            ..sprite(36.0, Shape::Disc, None)
        };
        // 主体半径 18px，细环宽 max(1/18*36, 1.25)=2.0px、间隙 0px → 环外缘半径 20.0px。
        assert!(body_size(&s) - 36.0 < 1e-4);
        let outer_r = extent(&s) / 2.0;
        assert!((outer_r - 20.0).abs() < 1e-3, "outer radius {outer_r}");
        let px = pixels(&dc, &s).expect("pixels");
        let side = pixel_size(&s);
        let mid = side / 2;
        // 沿水平中线：细环宽 2px，不会盖住相邻点位。
        let row_amber = (0..mid).map(|x| at(&px, side, x, mid)).filter(|p| p[0] < 80 && p[1] > 140 && p[2] > 200).count();
        assert!((1..=2).contains(&row_amber), "slim ring width {row_amber}");

        let star = Sprite { x: 0.0, y: 0.0, size: 20.0, shape: Shape::Star, color: [249, 196, 23], ..sprite(20.0, Shape::Star, None) };
        let spx = pixels(&dc, &star).expect("star pixels");
        let amber_px = count(&spx, pixel_size(&star), |p| p[2] > 220 && p[1] > 150 && p[0] < 90 && p[3] > 200);
        assert!(amber_px >= 55, "star draws solid amber interior pixels: {amber_px}");
        let lit = count(&spx, pixel_size(&star), |p| p[3] > 100);
        assert!(lit > 130, "star shape covers area: {lit}");
        // 四角透明，不遮徽标中心主体。
        assert_eq!(at(&spx, pixel_size(&star), 0, 0)[3], 0);
    }

    #[test]
    fn min_kind_thick_ring_width_gap_and_star_meet_pixel_floors() {
        // 1920×1080 下 lay.scale = 1.5：最小 kind 为出口 size_for = 14 → body = 21px；普通 kind body = 24px。
        // 同时验证更小基准分辨率（scale = 1.0, body = 14px）也有像素下限保底。
        let scale_1080p = arcradar_core::layout::Layout::new(arcradar_core::layout::Mode::Center, 1920, 1080).scale as f32;
        for icon_scale in [1.0f32, 0.6] {
            for base in [14.0f32, 16.0] {
                let body = base * icon_scale * scale_1080p;
                let s = Sprite { size: body, rim: 1.0, ring: Some([249, 196, 23]), shape: Shape::Disc, color: [80, 120, 200], ..sprite(body, Shape::Disc, None) };
                let rw = thick_ring_width_px(body_size(&s));
                let gap = thick_ring_gap_px(body_size(&s));
                assert!(rw >= 1.25, "ring width {rw} < 1.25px for body {body}");
                assert!(gap >= 0.0, "ring gap {gap} < 0px for body {body}");
                // 位图边长必须完整容纳外环外缘，不能削掉环。
                let r_out = body_size(&s) / 2.0 + gap + rw;
                assert!(extent(&s) >= 2.0 * r_out, "bitmap clips outer ring: extent {} vs outer {}", extent(&s), 2.0 * r_out);
                let star_size = (11.5 * icon_scale * scale_1080p).clamp(13.0, 44.0);
                assert!(star_size >= 11.0, "star sprite size {star_size} < 11px");
            }
        }
        // 最低基准分辨率 1280×720（scale=1.0）最小 body=14px 也有细环下限保护。
        assert!(thick_ring_width_px(14.0) >= 1.25);
        assert!(thick_ring_gap_px(14.0) >= 0.0);
    }

    /// 出口方块的环沿方块的边走，四角把它整个包住。
    /// 出口方块的环沿方块的边走，四角把它整个包住。
    #[test]
    fn an_exit_wears_a_ring_that_follows_its_corners() {
        let dc = test_context().expect("device context");
        let icon = icons::for_kind("locations", "extraction");
        let s = Sprite { size: 96.0, icon, shape: Shape::Tile, color: [53, 224, 106], ring: Some([53, 224, 106]), ..sprite(96.0, Shape::Tile, None) };
        let px = pixels(&dc, &s).expect("pixels");
        // 96 px 的方块带环：位图每边多出 0.16 → 127 px，主体从 15.4 到 111.6。沿中间一列，
        // 第一个画了东西的像素就是绿色，5 px 之后是方块的白色 —— 边与环之间没有空隙。
        assert_eq!(pixel_size(&s), 127);
        let green = |p: &[u8; 4]| p[3] > 128 && p[0] < 120 && p[1] > 150 && p[2] < 160;
        let white = |p: &[u8; 4]| p[3] > 200 && p[0] > 200 && p[1] > 200 && p[2] > 200;
        let column: Vec<[u8; 4]> = (0..40).map(|y| at(&px, 127, 63, y)).collect();
        let first = column.iter().position(|p| p[3] > 0).expect("something is drawn");
        let ring = column[first..].iter().take_while(|p| green(p)).count();
        assert!((3..=7).contains(&ring), "the ring is {ring} px tall on the column: {column:?}");
        assert!(white(&column[first + ring + 1]), "the white tile follows the ring at once: {:?}", column[first + ring + 1]);
        // 四个角都在环里面：沿对角线从左上角往里走，先是环（绿色），后才是方块的角（白色）——
        // 角尖没有从环里戳出来。
        let diagonal: Vec<[u8; 4]> = (0..60).map(|i| at(&px, 127, i, i)).collect();
        let first = diagonal.iter().position(|p| p[3] > 0).expect("something is drawn");
        let corner = diagonal[first..].iter().position(|p| white(p)).expect("the tile's corner is white") + first;
        let ring = &diagonal[first..corner];
        assert!((2..=8).contains(&ring.len()), "the ring is {} px along the diagonal: {diagonal:?}", ring.len());
        assert!(
            ring.iter().all(|p| p[1] >= p[0] && p[1] >= p[2]),
            "the ring is green all the way to the corner (BGRA): {ring:?}"
        );
    }

    #[test]
    fn a_badge_drawn_after_a_glyph_keeps_its_body() {
        // 每个徽标都用叠加层那一个设备上下文绘制，而字形是在带着变换的状态下画的。留着
        // 错误变换的上下文会把下一个徽标的填充、描边和圆环都画进一个点里，只剩下字形。
        let dc = test_context().expect("device context");
        let glyph = Sprite {
            size: 64.0,
            icon: icons::for_kind("nature", "mushroom"),
            shape: Shape::Bare,
            color: [255, 255, 255],
            ..sprite(64.0, Shape::Bare, None)
        };
        pixels(&dc, &glyph).expect("glyph");
        let ringed = Sprite {
            size: 96.0,
            icon: icons::for_kind("containers", "med_crate"),
            shape: Shape::Disc,
            color: [77, 210, 255],
            ring: Some([249, 196, 23]),
            ..sprite(96.0, Shape::Disc, None)
        };
        let after = pixels(&dc, &ringed).expect("ringed");
        let fresh = pixels(&test_context().expect("another device context"), &ringed).expect("ringed");
        assert_eq!(after, fresh, "a badge depends on what was drawn before it");
    }

    #[test]
    fn a_bare_glyph_is_the_icon_in_its_colour_and_covers_most_of_its_box() {
        let dc = test_context().expect("device context");
        for (category, subcategory) in [
            ("containers", "ammo_crate"),
            ("locations", "extraction"),
            ("nature", "mushroom"),
            ("events", "mine"),
            ("containers", "drawers_cabinets"),
        ] {
            let icon = icons::for_kind(category, subcategory);
            let s = Sprite { size: 64.0, icon, shape: Shape::Bare, color: [255, 255, 255], ..sprite(64.0, Shape::Bare, None) };
            let px = pixels(&dc, &s).expect("pixels");
            let lit = (0..64).flat_map(|y| (0..64).map(move |x| (x, y)))
                .filter(|&(x, y)| at(&px, 64, x, y)[3] > 128).count();
            let share = lit as f64 / (64.0 * 64.0);
            assert!((0.12..=0.85).contains(&share), "{subcategory}: glyph covers {share:.3} of its box");
            // 框的四角保持为空：字形不是正方形。
            for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
                assert_eq!(at(&px, 64, x, y)[3], 0, "{subcategory}: corner ({x}, {y})");
            }
        }
    }
}
