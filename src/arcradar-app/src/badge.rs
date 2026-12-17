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
    /// 只有字形，颜色取 `color`：工具栏的分类胶囊。
    Bare,
    /// 颜色为 `color` 的实心圆，上面什么都没有：计数后面的圆点。
    Dot,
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
/// 圆环的宽度，以及圆环与徽标之间的间隙，占徽标直径的比例（18 像素徽标上的 2 个和 1 个
/// 参考像素）。
pub const RING_W: f32 = 2.0 / 18.0;
pub const RING_GAP: f32 = 1.0 / 18.0;
/// 出口方块的圆角半径，占其边长的比例。
const TILE_RADIUS: f32 = 0.20;
/// 出口的字形，画在它的白色方块上。
const TILE_INK: [u8; 3] = [16, 18, 22];
/// 最大的徽标位图，每边像素数。徽标按显示尺寸绘制，所以只有测试精灵会超过它。
const MAX_PX: f32 = 256.0;

/// 精灵从中心向各个方向伸出多远：它的主体，加上它有环时的圆环 —— 最多 [`MAX_PX`]，
/// 也就是最大位图的尺寸。
pub fn extent(s: &Sprite) -> f32 {
    let ring = if s.ring.is_some() { 2.0 * (RING_W + RING_GAP) } else { 0.0 };
    (s.size * (1.0 + ring)).min(MAX_PX)
}

/// 精灵所绘制自的位图的边长，单位像素：它的伸展范围向上取整。
pub fn pixel_size(s: &Sprite) -> u32 {
    extent(s).ceil().clamp(2.0, MAX_PX) as u32
}

/// 徽标主体的直径，不含圆环。
fn body_size(s: &Sprite) -> f32 {
    let total = extent(s);
    total / if s.ring.is_some() { 1.0 + 2.0 * (RING_W + RING_GAP) } else { 1.0 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    icon: u16,
    shape: Shape,
    color: [u8; 3],
    ring: [u8; 3],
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
    let glyph_box = if s.shape == Shape::Bare { body } else { GLYPH_SHARE * body };
    let ink = hex(match s.shape {
        Shape::Tile => TILE_INK,
        Shape::Bare => s.color,
        _ => [255, 255, 255],
    });
    let dc5: ID2D1DeviceContext5 = dc
        .cast()
        .map_err(|e| format!("ID2D1DeviceContext3 → ID2D1DeviceContext5: {e}"))?;
    // SAFETY: 流一直活到本函数末尾文档被释放为止，而文档只在同一个块内被绘制。
    let document = if s.shape == Shape::Dot {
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
        Shape::Bare => None,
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
                // 圆环的描边以它的椭圆为中心，所以它从间隙的外沿一直铺到圆环的外缘。
                let inner = r + RING_GAP * body;
                let width = RING_W * body;
                let mid = inner + width / 2.0;
                dc.DrawEllipse(
                    &D2D1_ELLIPSE { point: Vector2 { x: c, y: c }, radiusX: mid, radiusY: mid },
                    ring,
                    width,
                    None::<&ID2D1StrokeStyle>,
                );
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
                Shape::Bare => {}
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
    Sprite { x: 0.0, y: 0.0, size, icon: 0, shape, color: [1, 2, 3], ring, alpha: 1.0 }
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
    fn a_ring_makes_a_badge_a_third_wider() {
        // 18 像素的徽标放大 2 倍：36 px，带圆环时 48 px（2 px 的环，1 px 的间隙）。
        let disc = sprite(36.0, Shape::Disc, None);
        assert_eq!(extent(&disc), 36.0);
        assert_eq!(pixel_size(&disc), 36);
        let ringed = sprite(36.0, Shape::Disc, Some([249, 196, 23]));
        assert!((extent(&ringed) - 48.0).abs() < 0.01, "{}", extent(&ringed));
        assert_eq!(pixel_size(&ringed), 48);
        // 裸字形按给定尺寸绘制。
        assert_eq!(pixel_size(&sprite(20.0, Shape::Bare, None)), 20);
        // 尺寸向上取整到整像素，徽标绝不会超出自己的位图。
        assert_eq!(pixel_size(&sprite(35.2, Shape::Tile, None)), 36);
        assert_eq!(extent(&sprite(1e6, Shape::Disc, None)), MAX_PX);
        assert_eq!(pixel_size(&sprite(1e6, Shape::Disc, None)), MAX_PX as u32);
        assert_eq!(extent(&sprite(1e6, Shape::Disc, Some([1, 2, 3]))), MAX_PX);
        assert_eq!(body_size(&sprite(1e6, Shape::Disc, Some([1, 2, 3]))), 192.0);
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

    #[test]
    fn a_ring_is_an_amber_annulus_around_the_badge_with_a_gap_between() {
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
        // 128 px 位图里的 96 px 主体：主体半径 48，间隙到 53.3，圆环到 64。圆环带覆盖
        // 3,933 个像素（pi * (64^2 - 53.3^2)）；完全呈琥珀色的是那些两个边缘都没被抗锯齿
        // 碰到的像素。
        let ring = count(&px, 128, |p| p == [23, 196, 249, 255]);
        assert!((3400..=4000).contains(&ring), "the ring covers {ring} px");
        // 圆环与徽标之间的间隙是空的，沿中间一列看。
        for y in 11..15 {
            assert_eq!(at(&px, 128, 64, y), [0, 0, 0, 0], "the gap at y = {y}");
        }
        // 徽标在它里面，圆环之外什么都没有。
        assert!(at(&px, 128, 64, 20)[3] > 100, "the body's edge");
        assert_eq!(at(&px, 128, 0, 0), [0, 0, 0, 0]);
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
