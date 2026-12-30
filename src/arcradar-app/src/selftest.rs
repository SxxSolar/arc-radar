//! 对叠加层交互保证的自检（A2–A4），全部针对本进程自己创建的窗口：不重复呈现、测试圆环的
//! 像素确实显示在屏幕上、前台窗口不变、点击穿过圆环送达下层窗口，以及相对一个置顶测试
//! 窗口的 z 序。
//!
//! `WindowFromPoint` 报告的是 z 序，不是输入路由：置顶的叠加层本来就会从它那里返回。
//! 所以输入穿透靠投递一次真实点击来检查，可见性靠分别读取叠加层在位与移到屏外两种情况
//! 下的同一区域来检查。
//!
//! `--dump <prefix>` 把截取到的区域写成 BMP，方便用肉眼看结果。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, PeekMessageW,
    PostMessageW, RegisterClassExW, SendMessageW, SetWindowPos, TranslateMessage, WindowFromPoint,
    CS_HREDRAW, CS_VREDRAW, GWL_EXSTYLE, HWND_TOPMOST, MA_NOACTIVATE, MSG, PM_REMOVE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WNDCLASSEXW, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{w, PCWSTR};

use arcradar_core::kinds::KindTable;

use crate::badge::Shape;
use crate::capture::{DesktopDup, GdiCapture, OutputInfo};
use crate::icons;
use crate::overlay::{Overlay, Scene, Sprite, Text};
use crate::render::{self, Category, ToolbarAction, ToolbarInput};

/// 点击落在徽标的什么位置，以距中心的尺寸比例表示：落在彩色填充里、字形框（占徽标 62 %）
/// 之外。
const STROKE: f32 = 0.40;
/// 截取区域在精灵四周留的边距。
const MARGIN: i32 = 16;
/// 测试徽标的直径，单位像素。
const BADGE: f32 = 240.0;

/// 测试画面：输出正中间一个徽标，再加一行文字。`wobble` 缩放徽标，让相邻的场景互不相同。
fn scene(output: &OutputInfo, wobble: f32) -> Scene {
    let (w, h) = (output.width() as f32, output.height() as f32);
    Scene {
        panels: Vec::new(),
        strokes: Vec::new(),
        sprites: vec![Sprite {
            x: w / 2.0,
            y: h / 2.0,
            size: BADGE * wobble,
            icon: icons::for_kind("containers", "ammo_crate"),
            shape: Shape::Disc,
            color: [51, 255, 115],
            ring: None,
            rim: 0.0,
            alpha: 1.0,
        }],
        texts: vec![Text {
            x: 12.0,
            y: 12.0,
            size: 20.0,
            color: [255, 255, 255],
            bold: false,
            text: "ArcRadar selftest".to_string(),
        }],
        ..Scene::default()
    }
}

pub fn run(
    device: &ID3D11Device,
    ov: &mut Overlay,
    gdi: &mut GdiCapture,
    mut dup: Option<&mut DesktopDup>,
    output: &OutputInfo,
    dump: Option<&str>,
) -> Result<(), String> {
    println!();
    println!("selftest: overlay interaction guarantees");
    let base = scene(output, 1.0);
    let sprite = base.sprites[0];
    let half = sprite.size / 2.0;
    let region = RECT {
        left: ((sprite.x - half) as i32 - MARGIN).max(output.rect.left),
        top: ((sprite.y - half) as i32 - MARGIN).max(output.rect.top),
        right: ((sprite.x + half) as i32 + MARGIN).min(output.rect.right),
        bottom: ((sprite.y + half) as i32 + MARGIN).min(output.rect.bottom),
    };
    // 整个精灵：圆环的描边就在它里面的某个位置。
    let stroke = RECT {
        left: (sprite.x - half) as i32,
        top: (sprite.y - half) as i32,
        right: (sprite.x + half) as i32,
        bottom: (sprite.y + half) as i32,
    };
    let rw = (region.right - region.left) as u32;
    let rh = (region.bottom - region.top) as u32;

    // --- A2：内容不变时呈现次数保持不动。
    for i in 0..20 {
        ov.render(&scene(output, 1.0 + 0.02 * i as f32))?;
    }
    let skipped = ov.redraws_skipped;
    ov.render(&base)?;
    let after_change = ov.presents;
    for _ in 0..20 {
        ov.render(&base)?;
    }
    println!(
        "  present count: {} after 20 changing frames and one more, {} after 20 identical frames (skipped {})",
        after_change, ov.presents, ov.redraws_skipped - skipped
    );
    println!(
        "  no redundant present: {}",
        if ov.presents == after_change { "PASS" } else { "FAIL" }
    );

    // --- A2：圆环在屏幕上。对同一区域截两次，叠加层在位一次、屏外一次。
    pump(80);
    let a_gdi = gdi.grab(region).map_err(|e| format!("gdi: {e}"))?.to_vec();
    let a_dup = capture_dup(dup.as_deref_mut(), region)?;
    ov.set_offscreen(true);
    pump(150);
    let b_gdi = gdi.grab(region).map_err(|e| format!("gdi: {e}"))?.to_vec();
    let b_dup = capture_dup(dup.as_deref_mut(), region)?;
    ov.set_offscreen(false);
    pump(150);

    if let Some(prefix) = dump {
        write_bmp(&format!("{prefix}-overlay-on-gdi.bmp"), &a_gdi, rw, rh)?;
        write_bmp(&format!("{prefix}-overlay-off-gdi.bmp"), &b_gdi, rw, rh)?;
        if let Some(a) = &a_dup {
            write_bmp(&format!("{prefix}-overlay-on-dup.bmp"), a, rw, rh)?;
        }
        if let Some(b) = &b_dup {
            write_bmp(&format!("{prefix}-overlay-off-dup.bmp"), b, rw, rh)?;
        }
        println!("  dumped captures with prefix {prefix}-*.bmp");
    }

    let gdi_changed = count_diff_px(&a_gdi, &b_gdi, region, stroke, 40);
    let gdi_band = mean_abs_diff_rect(&a_gdi, &b_gdi, region, stroke);
    println!("  gdi: stroke band diff {gdi_band:.3} / 255, {gdi_changed} px changed by >40");
    let ring_visible;
    if let (Some(a), Some(b)) = (&a_dup, &b_dup) {
        let dup_changed = count_diff_px(a, b, region, stroke, 40);
        let dup_band = mean_abs_diff_rect(a, b, region, stroke);
        println!("  duplication: stroke band diff {dup_band:.3} / 255, {dup_changed} px changed by >40");
        ring_visible = dup_changed > 500;
    } else {
        ring_visible = gdi_changed > 500;
    }
    println!("  ring visible on screen: {}", if ring_visible { "PASS" } else { "FAIL" });

    // --- A5：两条截取路径互相对照。两次抓取是先后进行的，桌面可能在其间重绘；再抓一次
    // GDI 把桌面复制那次读取夹在中间，量出这段画面变化。只有路径差值相对于桌面差值才有
    // 意义。
    let gdi_after_b = gdi.grab(region).map_err(|e| format!("gdi: {e}"))?.to_vec();
    let desktop_delta_b = crate::capture::mean_abs_diff(&b_gdi, &gdi_after_b);
    if let Some(b) = &b_dup {
        let path_delta = crate::capture::mean_abs_diff(b, &b_gdi);
        println!(
            "  capture path diff, overlay hidden: {path_delta:.3} / 255 (duplication vs gdi); \
             desktop moved {desktop_delta_b:.3} / 255 between the two gdi grabs"
        );
    }
    let gdi_after_a = gdi.grab(region).map_err(|e| format!("gdi: {e}"))?.to_vec();
    let desktop_delta_a = crate::capture::mean_abs_diff(&a_gdi, &gdi_after_a);
    if let Some(a) = &a_dup {
        let path_delta = crate::capture::mean_abs_diff(a, &a_gdi);
        println!(
            "  capture path diff, overlay shown:  {path_delta:.3} / 255 (duplication vs gdi; overlay counts on the duplication side only); \
             desktop moved {desktop_delta_a:.3} / 255 between the two gdi grabs"
        );
    }

    // --- A3：前台窗口不能因为叠加层而改变。
    let fg_before = unsafe { GetForegroundWindow() };
    for i in 0..10 {
        ov.render(&scene(output, 1.0 + 0.02 * i as f32))?;
        ov.retop();
        pump(10);
    }
    let fg_after = unsafe { GetForegroundWindow() };
    println!(
        "  foreground window before {:?} after {:?} -> {}",
        fg_before,
        fg_after,
        if fg_before == fg_after { "PASS" } else { "FAIL" }
    );

    // --- A3：圆环下面的测试窗口仍能收到落在圆环描边上的点击。
    let probe = create_probe_window(region, false)?;
    pump(120);
    let center = POINT {
        x: (sprite.x + STROKE * sprite.size) as i32,
        y: sprite.y as i32,
    };
    println!("  probe window {probe:?} created; click target ({}, {}) on the ring stroke", center.x, center.y);
    let before = PROBE_CLICKS.load(Ordering::SeqCst);
    click_at(center);
    pump(150);
    let seen = PROBE_CLICKS.load(Ordering::SeqCst) - before;
    println!(
        "  click through the ring reached the probe window: {} (clicks={seen})",
        if seen > 0 { "PASS" } else { "FAIL" }
    );

    // --- A4：探测窗口抢到置顶，叠加层重新置顶。隔离对照：探测窗口在位时，分别截取叠加层
    // 在位和移到屏外两种情况。
    unsafe {
        let _ = SetWindowPos(probe, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    pump(100);
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(ov.hwnd, &mut r);
        let vis = IsWindowVisible(ov.hwnd);
        println!("  A4 setup: overlay rect ({},{})-({},{}), visible={vis:?}", r.left, r.top, r.right, r.bottom);
    }
    // A4 的仅探测窗口参照：探测窗口在位，叠加层在屏外。
    ov.set_offscreen(true);
    pump(150);
    let base_for_a4 = capture_dup(dup.as_deref_mut(), region)?
        .unwrap_or_else(|| gdi.grab(region).map(|b| b.to_vec()).unwrap_or_default());
    ov.set_offscreen(false);
    pump(120);
    ov.retop();
    ov.render(&scene(output, 1.05))?;
    pump(120);
    let c_dup = capture_dup(dup.as_deref_mut(), region)?;
    let c_gdi = gdi.grab(region).map_err(|e| format!("gdi: {e}"))?.to_vec();
    let hit_after_retop = unsafe { WindowFromPoint(center) };
    let topmost_before = PROBE_CLICKS.load(Ordering::SeqCst);
    click_at(center);
    pump(150);
    let topmost_seen = PROBE_CLICKS.load(Ordering::SeqCst) - topmost_before;

    ov.set_offscreen(true);
    pump(150);
    let d_dup = capture_dup(dup.as_deref_mut(), region)?;
    let d_gdi = gdi.grab(region).map_err(|e| format!("gdi: {e}"))?.to_vec();
    ov.set_offscreen(false);
    pump(120);

    if let Some(prefix) = dump {
        write_bmp(
            &format!("{prefix}-probe-topmost-retop-dup.bmp"),
            c_dup.as_deref().unwrap_or(&c_gdi),
            rw,
            rh,
        )?;
        write_bmp(
            &format!("{prefix}-probe-topmost-overlay-off-dup.bmp"),
            d_dup.as_deref().unwrap_or(&d_gdi),
            rw,
            rh,
        )?;
    }

    let retop_changed = match &c_dup {
        Some(c) => count_diff_px(c, &base_for_a4, region, stroke, 40),
        None => count_diff_px(&c_gdi, &base_for_a4, region, stroke, 40),
    };
    println!(
        "  probe topmost: after retop {retop_changed} px changed in stroke band, WindowFromPoint={hit_after_retop:?} (overlay={}); clicks through ring: {topmost_seen}",
        hit_after_retop == ov.hwnd,
    );
    println!(
        "  ring above probe after retop: {}",
        if retop_changed > 500 { "PASS" } else { "FAIL" }
    );

    unsafe {
        let _ = DestroyWindow(probe);
    }
    toolbar_checks(device, ov, output, gdi, dup, dump)?;
    println!("selftest: done; output {}x{}", output.width(), output.height());
    Ok(())
}

/// A18：工具栏是盖在工具栏矩形上的独立窗口。落在它上面的点击归它 —— 不落在它上面的不归
/// —— 而且它不抢焦点。
fn toolbar_checks(
    device: &ID3D11Device,
    ov: &mut Overlay,
    output: &OutputInfo,
    gdi: &mut GdiCapture,
    mut dup: Option<&mut DesktopDup>,
    dump: Option<&str>,
) -> Result<(), String> {
    println!();
    println!("selftest: toolbar");
    let (w, h) = (output.width() as i32, output.height() as i32);
    let lay = *arcradar_core::engine::layouts(w, h)
        .first()
        .ok_or("no layout for the output")?;
    let init_rect = render::toolbar_rect(&lay);
    let mut bar = Overlay::create_toolbar(device, output.rect, init_rect).map_err(|e| format!("工具栏创建失败: {e}"))?;
    let kinds = KindTable::builtin();
    let defaults = kinds.defaults();
    // 自检窄薄一行直显工具条：窗口矩形就是窄工具条矩形，直接处于可点击态（无需悬停展开抽屉）。
    let built = render::toolbar(&ToolbarInput {
        lay: &lay,
        map_zh: "蓝门",
        recognition: None,
        kinds: &kinds,
        enabled: &defaults,
        categories: render::category_counts(&kinds, &defaults),
        preset: "默认",
        category_open: None,
        right_limit: render::safe_right_limit(&lay, None),
    });
    let _ = Category::Containers;
    let rect = built.rect;
    bar.set_target_rect(output.rect.left, output.rect.top, rect);
    bar.set_click_through(false);
    bar.set_hot_rects(&built.hot_rects_local());
    bar.show();
    bar.render(&built.scene)?;
    bar.retop();
    pump(150);

    let (mut win, ex) = (RECT::default(), unsafe { GetWindowLongPtrW(bar.hwnd, GWL_EXSTYLE) } as u32);
    unsafe { let _ = GetWindowRect(bar.hwnd, &mut win); }
    let want = RECT {
        left: output.rect.left + rect.x0,
        top: output.rect.top + rect.y0,
        right: output.rect.left + rect.x1,
        bottom: output.rect.top + rect.y1,
    };
    let styles = [
        ("WS_EX_TRANSPARENT", WS_EX_TRANSPARENT.0, false),
        ("WS_EX_NOACTIVATE", WS_EX_NOACTIVATE.0, true),
        ("WS_EX_TOOLWINDOW", WS_EX_TOOLWINDOW.0, true),
        ("WS_EX_TOPMOST", WS_EX_TOPMOST.0, true),
    ];
    let styles_ok = styles.iter().all(|(_, flag, on)| (ex & flag != 0) == *on);
    println!(
        "  window rect ({},{})-({},{}) = bar {:?}; styles {}",
        win.left, win.top, win.right, win.bottom, rect,
        styles
            .iter()
            .map(|(n, f, on)| format!("{n} {}", if (ex & f != 0) == *on { "ok" } else { "WRONG" }))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "  window is the bar's rectangle with the toolbar's styles: {}",
        if win == want && styles_ok { "PASS" } else { "FAIL" }
    );

    // 工具栏下面的一个窗口，比工具栏大：它必须收到工具栏四周的点击，而收不到落在工具栏
    // 上的点击。
    let under = RECT {
        left: want.left - 48,
        top: want.top - 24,
        right: want.right + 48,
        bottom: want.bottom + 24,
    };
    let probe = create_probe_window(under, true)?;
    pump(120);
    bar.retop();
    pump(120);

    // 工具栏在屏幕上：同一区域，工具栏在位一次、移开一次。
    let region = RECT { left: want.left - 16, top: want.top - 16, right: want.right + 16, bottom: want.bottom + 16 };
    let (rw, rh) = ((region.right - region.left) as u32, (region.bottom - region.top) as u32);
    let with_bar = capture_dup(dup.as_deref_mut(), region)?
        .unwrap_or_else(|| gdi.grab(region).map(|b| b.to_vec()).unwrap_or_default());
    bar.set_offscreen(true);
    pump(150);
    let without = capture_dup(dup.as_deref_mut(), region)?
        .unwrap_or_else(|| gdi.grab(region).map(|b| b.to_vec()).unwrap_or_default());
    bar.set_offscreen(false);
    bar.retop();
    pump(150);
    if let Some(prefix) = dump {
        write_bmp(&format!("{prefix}-toolbar-on.bmp"), &with_bar, rw, rh)?;
        write_bmp(&format!("{prefix}-toolbar-off.bmp"), &without, rw, rh)?;
        println!("  dumped the bar region as {prefix}-toolbar-on.bmp and {prefix}-toolbar-off.bmp");
    }
    let diff = mean_abs_diff_rect(&with_bar, &without, region, want);
    let area = (want.right - want.left) as usize * (want.bottom - want.top) as usize;
    // 白色文字和胶囊描边：只有探测窗口时，这些一个都没有。
    let bright_with = count_bright(&with_bar, region, want);
    let bright_without = count_bright(&without, region, want);
    println!(
        "  bar on screen: mean diff {diff:.2} / 255 over the bar ({area} px); white px with the bar {bright_with}, without {bright_without}"
    );
    println!(
        "  bar visible on screen: {}",
        if bright_with > 500 && bright_without == 0 { "PASS" } else { "FAIL" }
    );

    // 1. 落在胶囊上的点击到达工具栏，而不到下层窗口。
    let fg_before = unsafe { GetForegroundWindow() };
    let (px, py) = built
        .centre(ToolbarAction::QuickKind("containers", "weapon_case"))
        .ok_or("the toolbar has no quick weapon-case pill")?;
    let on_pill = POINT { x: output.rect.left + px, y: output.rect.top + py };
    let hit_pill = unsafe { WindowFromPoint(on_pill) };
    let probe_before = PROBE_CLICKS.load(Ordering::SeqCst);
    click_at(on_pill);
    pump(150);
    let clicks = bar.take_clicks();
    let probe_seen = PROBE_CLICKS.load(Ordering::SeqCst) - probe_before;
    let landed = clicks
        .first()
        .map(|(x, y)| built.hit(x + rect.x0, y + rect.y0) == Some(ToolbarAction::QuickKind("containers", "weapon_case")))
        .unwrap_or(false);
    println!(
        "  click at ({}, {}) on the weapon-case pill: WindowFromPoint={hit_pill:?} (toolbar={:?}), toolbar got {} click(s) on that pill: {}, probe got {probe_seen}",
        on_pill.x, on_pill.y, bar.hwnd, clicks.len(), landed
    );
    println!(
        "  click on the bar reaches the toolbar and not the window underneath: {}",
        if hit_pill == bar.hwnd && clicks.len() == 1 && landed && probe_seen == 0 { "PASS" } else { "FAIL" }
    );

    // 2. 落在工具栏之外、标记层圆环上的点击到达下层窗口，而不到工具栏。探测窗口先创建，
    //    标记层之后再盖到它上面，所以点击必须穿过标记层才能到达。
    let ring = scene(output, 1.0).sprites[0];
    let outside = POINT {
        x: (ring.x + STROKE * ring.size) as i32,
        y: ring.y as i32,
    };
    let ring_probe = create_probe_window(
        RECT {
            left: (ring.x - ring.size / 2.0) as i32 - MARGIN,
            top: (ring.y - ring.size / 2.0) as i32 - MARGIN,
            right: (ring.x + ring.size / 2.0) as i32 + MARGIN,
            bottom: (ring.y + ring.size / 2.0) as i32 + MARGIN,
        },
        true,
    )?;
    pump(120);
    ov.retop();
    bar.retop();
    pump(120);
    let hit_ring = unsafe { WindowFromPoint(outside) };
    let probe_before = PROBE_CLICKS.load(Ordering::SeqCst);
    click_at(outside);
    pump(150);
    let probe_seen = PROBE_CLICKS.load(Ordering::SeqCst) - probe_before;
    let bar_seen = bar.take_clicks().len();
    println!(
        "  click at ({}, {}) on the ring: WindowFromPoint={hit_ring:?} (ring probe={ring_probe:?}, marker layer={:?} on top), probe got {probe_seen}, toolbar got {bar_seen}",
        outside.x, outside.y, ov.hwnd
    );
    println!(
        "  click outside the bar reaches the window underneath and not the toolbar: {}",
        if hit_ring == ring_probe && probe_seen > 0 && bar_seen == 0 { "PASS" } else { "FAIL" }
    );

    // 落在工具栏上的点击没有激活任何东西，窗口自己也这么说：问它未激活时收到鼠标按下会
    // 怎么办，它回答「不激活」。
    let fg_after = unsafe { GetForegroundWindow() };
    let answer = unsafe { SendMessageW(bar.hwnd, WM_MOUSEACTIVATE, Some(WPARAM(0)), Some(LPARAM(0))) };
    println!(
        "  foreground window before {:?} after {:?}; WM_MOUSEACTIVATE answered {} (MA_NOACTIVATE = {}) -> {}",
        fg_before,
        fg_after,
        answer.0,
        MA_NOACTIVATE,
        if fg_before == fg_after && answer.0 == MA_NOACTIVATE as isize { "PASS" } else { "FAIL" }
    );

    // 4. F10 隐藏工具条（鼠标穿透态）：整窗鼠标穿透，落在原工具条矩形上的点击穿透到下层窗口、不到工具栏。
    bar.set_click_through(true);
    bar.retop();
    pump(150);
    let hit_collapsed = unsafe { WindowFromPoint(on_pill) };
    let probe_before_c = PROBE_CLICKS.load(Ordering::SeqCst);
    click_at(on_pill);
    pump(150);
    let probe_seen_c = PROBE_CLICKS.load(Ordering::SeqCst) - probe_before_c;
    let bar_seen_c = bar.take_clicks().len();
    println!(
        "  collapsed pass-through bar at ({}, {}): WindowFromPoint={hit_collapsed:?} (toolbar={:?}), probe got {probe_seen_c}, toolbar got {bar_seen_c}",
        on_pill.x, on_pill.y, bar.hwnd
    );
    println!(
        "  collapsed bar is fully click-through to the window underneath: {}",
        if hit_collapsed != bar.hwnd && probe_seen_c > 0 && bar_seen_c == 0 { "PASS" } else { "FAIL" }
    );

    unsafe {
        let _ = DestroyWindow(ring_probe);
        let _ = DestroyWindow(probe);
    }
    Ok(())
}

/// 通过桌面复制读取该区域；复制没有带图像的帧时返回 `None` —— 那时调用方用 GDI 读同一区域。
fn capture_dup(dup: Option<&mut DesktopDup>, region: RECT) -> Result<Option<Vec<u8>>, String> {
    let Some(d) = dup else { return Ok(None) };
    if !d.acquire_regions(200, &[region]).map_err(|e| format!("acquire: {e}"))? {
        return Ok(None);
    }
    Ok(Some(d.read_region(0).map_err(|e| format!("readback: {e}"))?.to_vec()))
}

/// `sub` 内通道差超过 `thresh` 的像素个数。
fn count_diff_px(a: &[u8], b: &[u8], whole: RECT, sub: RECT, thresh: i32) -> usize {
    let w = (whole.right - whole.left) as usize;
    let h = (whole.bottom - whole.top) as usize;
    let x0 = (sub.left - whole.left).clamp(0, whole.right - whole.left) as usize;
    let y0 = (sub.top - whole.top).clamp(0, whole.bottom - whole.top) as usize;
    let x1 = ((sub.right - whole.left).clamp(0, whole.right - whole.left) as usize).min(w);
    let y1 = ((sub.bottom - whole.top).clamp(0, whole.bottom - whole.top) as usize).min(h);
    let mut n = 0usize;
    for y in y0..y1 {
        let row = y * w * 4;
        for x in x0..x1 {
            let i = row + x * 4;
            if i + 3 < a.len() && i + 3 < b.len() {
                let d = (a[i] as i32 - b[i] as i32)
                    .abs()
                    .max((a[i + 1] as i32 - b[i + 1] as i32).abs())
                    .max((a[i + 2] as i32 - b[i + 2] as i32).abs());
                if d > thresh {
                    n += 1;
                }
            }
        }
    }
    n
}

/// `sub` 内为白色（每个通道都不低于 200）的像素个数。
fn count_bright(a: &[u8], whole: RECT, sub: RECT) -> usize {
    let w = (whole.right - whole.left) as usize;
    let x0 = (sub.left - whole.left).clamp(0, whole.right - whole.left) as usize;
    let y0 = (sub.top - whole.top).clamp(0, whole.bottom - whole.top) as usize;
    let x1 = ((sub.right - whole.left).clamp(0, whole.right - whole.left) as usize).min(w);
    let y1 = ((sub.bottom - whole.top).clamp(0, whole.bottom - whole.top) as usize).min(a.len() / (w * 4).max(1));
    let mut n = 0usize;
    for y in y0..y1 {
        let row = y * w * 4;
        for x in x0..x1 {
            let i = row + x * 4;
            if i + 3 < a.len() && a[i] >= 200 && a[i + 1] >= 200 && a[i + 2] >= 200 {
                n += 1;
            }
        }
    }
    n
}

/// 写出自上而下的 32 位 BGRA BMP。
fn write_bmp(path: &str, buf: &[u8], w: u32, h: u32) -> Result<(), String> {
    let row = (w as usize) * 4;
    let data_len = row * h as usize;
    let mut out = Vec::with_capacity(54 + data_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in 0..h as usize {
        let s = y * row;
        if s + row <= buf.len() {
            out.extend_from_slice(&buf[s..s + row]);
        } else {
            out.extend(std::iter::repeat_n(0u8, row));
        }
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write {path}: {e}"))
}

/// 两个 BGRA 缓冲区在 `sub` 上的平均绝对差，两个缓冲区覆盖的都是 `whole`。
fn mean_abs_diff_rect(a: &[u8], b: &[u8], whole: RECT, sub: RECT) -> f64 {
    let w = (whole.right - whole.left) as usize;
    let h = (whole.bottom - whole.top) as usize;
    let x0 = (sub.left - whole.left).clamp(0, whole.right - whole.left) as usize;
    let y0 = (sub.top - whole.top).clamp(0, whole.bottom - whole.top) as usize;
    let x1 = ((sub.right - whole.left).clamp(0, whole.right - whole.left) as usize).min(w);
    let y1 = ((sub.bottom - whole.top).clamp(0, whole.bottom - whole.top) as usize).min(h);
    if x1 <= x0 || y1 <= y0 {
        return 0.0;
    }
    let mut sum = 0u64;
    let mut n = 0u64;
    for y in y0..y1 {
        let row = y * w * 4;
        for x in x0..x1 {
            let i = row + x * 4;
            if i + 3 < a.len() && i + 3 < b.len() {
                for c in 0..3 {
                    sum += (a[i + c] as i32 - b[i + c] as i32).unsigned_abs() as u64;
                    n += 1;
                }
            }
        }
    }
    if n == 0 { 0.0 } else { sum as f64 / n as f64 }
}

/// 在 `ms` 毫秒内排空消息队列，让 `WM_LBUTTONDOWN` 到达探测窗口，也让叠加层自己的命中测试
/// 消息得到处理。
fn pump(ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    unsafe {
        let mut msg = MSG::default();
        while Instant::now() < deadline {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

static PROBE_CLICKS: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn probe_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_LBUTTONDOWN {
        PROBE_CLICKS.fetch_add(1, Ordering::SeqCst);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_probe_window(region: RECT, popup: bool) -> Result<HWND, String> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let class = w!("ArcRadarProbe");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(probe_wndproc),
        hInstance: instance.into(),
        hbrBackground: unsafe { CreateSolidBrush(COLORREF(0x00_2A_2A_2A)) },
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };
    let w = (region.right - region.left).max(64);
    let h = (region.bottom - region.top).max(64);
    // 弹出窗口没有边框：它的客户区就是它的矩形，所以瞄准矩形里某个像素的点击就是落在
    // 窗口那个像素上的点击。
    let style = if popup { WS_POPUP | WS_VISIBLE } else { WS_OVERLAPPEDWINDOW | WS_VISIBLE };
    unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class,
            w!("ArcRadar probe"),
            style,
            region.left,
            region.top,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW (probe): {e}"))
    }
}

/// 把一次左键按下投递给系统命中测试在 `p` 处解析出的那个窗口。
///
/// 这就是操作系统在真实点击时做的事，只少了移动光标：`WindowFromPoint` 套用同样的 z 序
/// 和命中测试规则，消息穿过那个被叠加层的 `WM_NCHITTEST` 回答变透明的窗口。绝对坐标的
/// `SetCursorPos` 在这里不能用 —— 两个虚拟显示适配器会重映射它（PowerShell 自己的
/// `Cursor.Position = (2321,720)` 读回来是 `(2304,1339)`），所以在本机上无法把合成的光标
/// 点击瞄准某个像素。
///
/// 位置会像系统那样转换成目标窗口的客户区坐标，所以读取自己点击位置的窗口看到的是这次
/// 点击所瞄准的像素。
///
/// 只有当该点下面的窗口属于本进程时才投递消息。自检只会点击它自己创建的窗口；万一
/// z 序解析到了别的东西 —— 游戏、桌面 —— 这次点击绝不能送到那里。
fn click_at(p: POINT) {
    unsafe {
        let target = WindowFromPoint(p);
        let mut pid = 0u32;
        GetWindowThreadProcessId(target, Some(&mut pid));
        if pid != GetCurrentProcessId() {
            println!("  click at ({}, {}) skipped: the window under it belongs to process {pid}", p.x, p.y);
            return;
        }
        let mut client = p;
        let _ = ScreenToClient(target, &mut client);
        let pos = ((client.y as isize) << 16) | (client.x as isize & 0xFFFF);
        let _ = PostMessageW(Some(target), WM_LBUTTONDOWN, WPARAM(1), LPARAM(pos));
        let _ = PostMessageW(Some(target), WM_LBUTTONUP, WPARAM(0), LPARAM(pos));
    }
}
