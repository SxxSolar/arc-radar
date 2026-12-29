//! 从图例的第一行读出这场突袭的事件。
//!
//! 在突袭中，游戏图例开头就是这场突袭自己的事件 —— 一个图标加事件名，在图标行上面一行
//! （2026-12-12 的诊断帧和 2026-12-13 的蓝门实机帧里都是「收获季节」）。活动排期是一份轮换
//! 列表，所以它可能报出与这场突袭实际拥有的事件不同的另一个事件（2026-12-13 的缺陷）。
//! 这一行的文字用 Windows 自带的 OCR 引擎读取；事件表认识的名字随后会覆盖排期给这张地图
//! 的名称和事件位。没有可读的事件行 —— 目的地预览里没有，没装中文 OCR 语言的机器也什么都
//! 读不出来 —— 就让排期继续当它一直以来的兜底。
//!
//! Windows.Media.Ocr 通过一小段 PowerShell 脚本调用：WinRT API 没有普通的 C 入口。每次锁定
//! 读一次，用的是锁定那一帧，耗时约半秒。

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use arcradar_core::events::{Schedule, cn_event_name, event_bits};
use arcradar_core::layout::Layout;
use arcradar_core::panels::Panels;
use opencv::core::{BORDER_CONSTANT, Mat, Rect as CvRect, Scalar, copy_make_border};
use opencv::imgproc::{INTER_CUBIC, resize};
use opencv::prelude::*;

/// CREATE_NO_WINDOW：OCR 助手不能在游戏上方闪出一个控制台。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 对一个图像文件做 OCR，并把读出的各行写进一个 UTF-8 文本文件（`$args[0]`、`$args[1]`）。
const OCR_SCRIPT: &str = r##"$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Storage.StorageFile, Windows.Storage, ContentType = WindowsRuntime]
$null = [Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics.Imaging, ContentType = WindowsRuntime]
$null = [Windows.Media.Ocr.OcrEngine, Windows.Media.Ocr, ContentType = WindowsRuntime]
function Await($WinRtTask, $ResultType) {
  $asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]
  $asTask = $asTaskGeneric.MakeGenericMethod($ResultType)
  $netTask = $asTask.Invoke($null, @($WinRtTask))
  $netTask.Wait(-1) | Out-Null
  return $netTask.Result
}
$file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($args[0])) ([Windows.Storage.StorageFile])
$stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
$decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
$bitmap = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if ($null -eq $engine) { exit 3 }
$result = Await ($engine.RecognizeAsync($bitmap)) ([Windows.Media.Ocr.OcrResult])
$lines = @()
foreach ($line in $result.Lines) { $lines += $line.Text }
[System.IO.File]::WriteAllLines($args[1], [string[]]$lines, (New-Object System.Text.UTF8Encoding($false)))
"##;

/// 图例第一行对应的 BGR 图像，放大两倍供 OCR 使用。
///
/// 这一行的顶部就是图例的第一行图标行；它的高度是实测行距乘以布局缩放。裁剪框在这一行
/// 上下各留一点空隙（字形没被切掉时 OCR 才能读完整），宽度取一个长事件名的宽度。
pub fn row_crop(frame: &Mat, lay: &Layout, panels: &Panels) -> Option<Mat> {
    let legend = panels.legend?;
    let s = lay.scale;
    let y0 = (legend.top as f64 - 8.0).max(0.0);
    let y1 = (legend.top as f64 + legend.pitch * s + 8.0).min(frame.rows() as f64);
    let x0 = legend.left as f64;
    let x1 = (x0 + 320.0 * s).min(panels.window.x1 as f64).min(frame.cols() as f64);
    if x1 - x0 < 40.0 || y1 - y0 < 8.0 {
        return None;
    }
    let r = CvRect::new(
        x0 as i32,
        y0 as i32,
        (x1 - x0) as i32,
        (y1 - y0) as i32,
    );
    let crop = arcradar_core::frame::bgr(frame, r).ok()?;
    let mut big = Mat::default();
    resize(
        &crop,
        &mut big,
        opencv::core::Size::new(crop.cols() * 2, crop.rows() * 2),
        0.0,
        0.0,
        INTER_CUBIC,
    )
    .ok()?;
    Some(big)
}

/// OCR 对一张裁剪图读出的各行；OCR 不可用或失败时为 `None`。
///
/// 一行都没读出来时，用四周补了黑边的同一张裁图再读一次：字形贴着裁剪框边缘时引擎
/// 会整张图都答不出来（2026-12-26 大坝突袭 1920×1080：`raid_dam_L0_plain_01.png` 的裁图
/// 3/3 次读出空串，而补 16 px 黑边后每次都读出「深 度 探 测」）。引擎本身不可用时
/// （`None`）不重试 —— 那是没有中文 OCR 语言包，再读一次也是一样的。读出了行却不匹配
/// 任何事件名时同样不重试：图例第一行本来就不是事件行。
pub fn read_lines(crop: &Mat) -> Option<Vec<String>> {
    let lines = ocr_once(crop, "a")?;
    if !lines.is_empty() {
        return Some(lines);
    }
    let mut padded = Mat::default();
    if copy_make_border(crop, &mut padded, 16, 16, 16, 16, BORDER_CONSTANT, Scalar::all(0.0)).is_err() {
        return Some(lines);
    }
    Some(ocr_once(&padded, "b").unwrap_or_default())
}

/// 对 `crop` 跑一次 OCR 助手，读出它的各行。`tag` 只用来让两次尝试各用各的临时文件。
fn ocr_once(crop: &Mat, tag: &str) -> Option<Vec<String>> {
    let mut buf = opencv::core::Vector::<u8>::new();
    if opencv::imgcodecs::imencode(".png", crop, &mut buf, &opencv::core::Vector::<i32>::new()).is_err() {
        return None;
    }
    let dir = std::env::temp_dir();
    let id = std::process::id();
    let png = dir.join(format!("arcradar-legend-{id}-{tag}.png"));
    let script = dir.join(format!("arcradar-legend-{id}-{tag}.ps1"));
    let out = dir.join(format!("arcradar-legend-{id}-{tag}.txt"));
    std::fs::write(&png, buf.as_slice()).ok()?;
    std::fs::write(&script, OCR_SCRIPT).ok()?;
    let _ = std::fs::remove_file(&out);
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(&png)
        .arg(&out)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    let text = std::fs::read_to_string(&out).ok();
    let _ = std::fs::remove_file(&png);
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&out);
    if !status.success() {
        return None;
    }
    let text = text?;
    Some(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 图例某一行带着的事件名，如果它确实带着的话。
///
/// 图例最前面的几行是：地图标题，然后是一行图标加名称。地图有进行中的事件时，那一行就是
/// 事件行（2026-12-12 突袭中的蓝门：收获季节；2026-12-15 航天港预览与突袭：机械坟场）。
/// 大厅里「查看」打开的目的地预览显示的图例与突袭里一样（2026-12-15 实测）。
///
/// 这一行的图标有时会被 OCR 读成开头的一个字符（「0 机 械 坟 场」）：图标的字形不属于
/// 名称的一部分，所以会尝试去掉空白后的那一行的每个后缀。像奇袭者暗门这样的种类行，或
/// 像古代要塞这样的地图要素，都不是事件名，会被跳过。
pub fn event_name_of_line(line: &str, schedule: Option<&Schedule>, _map: &str) -> Option<(String, String)> {
    let text = squash(line);
    for (i, _) in text.char_indices() {
        let cand = &text[i..];
        if let Some(e) = schedule.and_then(|s| {
            s.ongoing.iter().chain(s.upcoming.iter()).find(|e| squash(&e.cn_name) == cand)
        }) {
            return Some((e.cn_name.clone(), e.name.clone()));
        }
        if let Some(name) = cn_event_name(cand) {
            return Some((cand.to_string(), name.to_string()));
        }
    }
    None
}

/// OCR 读出的图例各行所指的事件：事件显示名、它的规范名称，以及这张地图的事件位
/// （这张地图的表里没有它的位时为空 —— 那时它只是指明了模式）。
///
/// 每一行先与排期里的离线名称匹配（排期条目自带规范名称），再与 [`cn_event_name`] 匹配。
/// 其余的都不是事件行。
pub fn event_from_text(lines: &[String], schedule: Option<&Schedule>, map: &str) -> Option<(String, String, Vec<u8>)> {
    for line in lines {
        let Some((cn, name)) = event_name_of_line(line, schedule, map) else { continue };
        let bits: Vec<u8> = event_bits(map)
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, b)| *b)
            .collect();
        return Some((cn, name, bits));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_ocr_line_names_the_event_and_its_bit() {
        // 「收 获 季 节」：OCR 引擎会把字形之间隔开。
        let got = event_from_text(&lines(&["收 获 季 节"]), None, "blue-gate").expect("an event");
        assert_eq!(got.0, "收获季节");
        assert_eq!(got.1, "Lush Blooms");
        assert_eq!(got.2, vec![6]);
    }

    #[test]
    fn a_leading_icon_glyph_does_not_hide_the_event_name() {
        // 航天港，2026-12-15：事件行的图标被 OCR 读成了开头的「0」。
        let got = event_from_text(&lines(&["0 机 械 坟 场"]), None, "spaceport").expect("an event");
        assert_eq!(got.0, "机械坟场");
        assert_eq!(got.1, "Husk Graveyard");
        assert_eq!(got.2, vec![4]);
    }

    #[test]
    fn the_first_line_that_is_not_an_event_is_skipped() {
        // 目的地预览的图例以奇袭者暗门开头：没有事件行，也不覆盖。
        assert!(event_from_text(&lines(&["奇袭者暗门", "通风井"]), None, "blue-gate").is_none());
        // 事件行前面多出来的表头不会把它遮住。
        let got = event_from_text(&lines(&["蓝门", "收获季节"]), None, "blue-gate").expect("an event");
        assert_eq!(got.1, "Lush Blooms");
    }

    #[test]
    fn an_event_the_map_has_no_bit_for_still_names_the_mode() {
        // 安保协议 / Secured Grounds：没有哪张地图有它的事件位（2026-12-13 实测）。
        let got = event_from_text(&lines(&["安保协议"]), None, "blue-gate").expect("an event");
        assert_eq!(got.0, "安保协议");
        assert_eq!(got.1, "Secured Grounds");
        assert!(got.2.is_empty(), "no bit: no own markers, but the name is shown");
    }

    #[test]
    fn a_name_only_the_static_table_knows_still_names_the_mode() {
        // 大坝，2026-12-26：图例的事件行是「深度探测」，图标被读成了开头的「善」。
        let got = event_from_text(&lines(&["善 深 度 探 测"]), None, "dam").expect("an event");
        assert_eq!(got.0, "深度探测");
        assert_eq!(got.1, "Landing ProbesFinalFight");
        assert!(got.2.is_empty(), "no map has a bit for it: the name is shown, no marker is filtered");
    }

    #[test]
    fn a_tier_suffix_is_not_an_event_name() {
        // 「进阶」后缀不认（见 `cn_event_name`）：只试后缀，所以这一行整体匹配不上，
        // 回落排期，而不是猜成收割者。
        assert!(event_from_text(&lines(&["收 割 者 进 阶"]), None, "spaceport").is_none());
    }

    #[test]
    fn the_schedule_entry_wins_over_the_static_table() {
        // 排期列出了这个事件时，用排期自己的离线名称和规范名称。
        let body = r#"{"code":0,"data":{"serverTime":1000,"ongoing":[{"mapId":"TheBlueGate","eventName":" 收获季节 ","eventNameEn":"Harvest Season ","startTime":900,"endTime":2000}],"upcoming":[]}}"#;
        let schedule = Schedule::parse(body, 1.0).expect("schedule");
        let got = event_from_text(&lines(&["收获季节"]), Some(&schedule), "blue-gate").expect("an event");
        assert_eq!(got.0, "收获季节");
        assert_eq!(got.1, "Lush Blooms");
        assert_eq!(got.2, vec![6]);
    }
}
