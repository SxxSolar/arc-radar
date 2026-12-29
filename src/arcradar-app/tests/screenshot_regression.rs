//! 外部截图回归网：把 `--analyze` 与 `--ocr-row` 在外部测试截图目录上逐帧跑一遍，
//! 并与该目录的 `index.json` 基线逐项比对。
//!
//! 截图、缩略图和基线都不入库，这里只有测试代码。素材来自：
//!
//! - `ARCRADAR_SCREENSHOTS_DIR`（默认 `<仓库根>/screenshots`，再试 `<仓库根>/../screenshots`）
//!   —— 必须含 `index.json` 与它列出的每一帧；
//! - `ARCRADAR_DATA_DIR`（默认 `<仓库根>/data`，再试 `<仓库根>/../data`）—— 只读使用；
//! - `ARCRADAR_SCREENSHOT_BASELINE`（默认 `<截图目录>/index.json`）—— 换一个基线文件比对。
//!
//! 目录或数据包不存在时整组跳过并打印一行说明（没有素材的机器上 `cargo test` 仍然全绿）；
//! 素材存在而结果与基线不符就是失败。加 `--nocapture` 能看到逐帧的实测行与耗时。
//!
//! 比对项与容差：
//!
//! | 项 | 要求 |
//! |---|---|
//! | 尺寸 | 与基线相同（整屏截图不裁剪、不缩放） |
//! | 布局 | 候选的个数、模式、缩放与基线相同；必须恰好一个打开且是 Center；3440 帧的 Edge 必须关闭 |
//! | 门控 | 标题亮面积、暗占比、图标行数与基线相同（阈值改动会在这里露出来） |
//! | 锁定 | 键等于文件名里的地图与层、也等于基线；内点 ≥ 采纳门且 ≥ 基线的一半；缩放相对差 ≤ 0.1% |
//! | 地图可见范围 | 与基线相同 |
//! | 任务面板 | `raid_*` 必须没有 |
//! | 图例 | 上边缘、左边缘与基线相同；行距差 ≤ 0.5 参考像素；行数差 ≤ 1 行；下边缘差 ≤ 1 行 |
//! | 点位 | 只查不变量（落在可见范围内 ≤ 选中 ≤ 数据包条数），数量与基线一起打印出来 |
//! | OCR | 图例第一行的原始行与基线逐字相同；识别出的事件与基线相同 |
//!
//! 点位数量不与基线比对：基线是用旧版离线点位包的可执行文件记的，
//! 而当前版本读的是 `cn/*.cn` 离线点位包，两者条数本来就不同（蓝门 L0：79 对 66）。
//! 数据源或种类默认值有意改动时数量会变，那是数据包的回归而不是引擎的回归，
//! 由不变量与打印出来的实测值兜住。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde::Deserialize;
use serde_json::Value;

const EXE: &str = env!("CARGO_BIN_EXE_arcradar-app");
const SHOTS_ENV: &str = "ARCRADAR_SCREENSHOTS_DIR";
const BASELINE_ENV: &str = "ARCRADAR_SCREENSHOT_BASELINE";
const DATA_ENV: &str = "ARCRADAR_DATA_DIR";

/// 图例行距与基线允许的差（参考像素），以及行数允许的差。行距是图例几何的量度，
/// 行数是「找到几行」这种诊断量，所以两者分开给容差。
const PITCH_TOLERANCE: f64 = 0.5;
const ROWS_TOLERANCE: usize = 1;
/// 锁定缩放与基线的相对容差：变换变了就等于锁定变了，但末位舍入不该报警。
const SCALE_TOLERANCE: f64 = 1e-3;
/// 门控三个读数的容差：亮面积（参考像素平方）、暗占比、图标行数。它们是像素上的确定量，
/// 容差只用来吸收浮点打印的末位。
const AREA_TOLERANCE: f64 = 0.05;
const DARK_TOLERANCE: f64 = 5e-4;

/// `index.json` 里已被有意的改动超越的基线项：这一项现在的期望值，以及为什么。
///
/// 基线记录于 2026-12-27（master 的可执行文件），而本分支已经合入「补全事件名映射并
/// 加固图例事件行读取」。外部 `index.json` 基线更新 之后，删掉这里对应的条目即可；
/// 条目与基线不一致时，失败信息会提到这一点。
struct Superseded {
    frame: &'static str,
    field: &'static str,
    /// 该项现在的期望值，JSON。
    value: &'static str,
    why: &'static str,
}

const SUPERSEDED: &[Superseded] = &[
    Superseded {
        frame: "raid_dam_L0_plain_01.png",
        field: "ocr",
        value: r#"["深 度 探 测"]"#,
        why: "基线记录这一帧 OCR 为空；图例事件行读到空行时补黑边重试之后读得出「深度探测」",
    },
    Superseded {
        frame: "raid_dam_L0_plain_01.png",
        field: "event",
        value: r#"{"cn":"深度探测","name":"Landing ProbesFinalFight"}"#,
        why: "基线记录这一帧按排期兜底；补了事件名映射之后认得出「深度探测」",
    },
    Superseded {
        frame: "raid_dam_L0_plain_02.png",
        field: "event",
        value: r#"{"cn":"深度探测","name":"Landing ProbesFinalFight"}"#,
        why: "基线记录这一帧按排期兜底；补了事件名映射之后认得出「深度探测」",
    },
    Superseded {
        frame: "raid_dam_L0_zoom_01.png",
        field: "event",
        value: r#"{"cn":"深度探测","name":"Landing ProbesFinalFight"}"#,
        why: "基线记录这一帧按排期兜底；补了事件名映射之后认得出「深度探测」",
    },
];

#[derive(Deserialize)]
struct Baseline {
    frames: BTreeMap<String, Frame>,
}

#[derive(Deserialize)]
struct Frame {
    size: [i32; 2],
    gate: Value,
    task_panel: bool,
    window: [i32; 4],
    lock: LockBase,
    legend: LegendBase,
    markers: MarkersBase,
    ocr: Vec<String>,
    event: Option<EventName>,
}

#[derive(Deserialize)]
struct LockBase {
    key: String,
    inliers: i32,
    scale: f64,
}

#[derive(Deserialize)]
struct LegendBase {
    top: i32,
    bottom: i32,
    pitch: f64,
    rows: usize,
    left: i32,
}

#[derive(Deserialize)]
struct MarkersBase {
    selected: usize,
    in_window: usize,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct EventName {
    cn: String,
    name: String,
}

/// 一个候选布局上的门控读数。
#[derive(Clone, Debug, PartialEq)]
struct Gate {
    mode: String,
    scale: f64,
    area: f64,
    dark: f64,
    rows: i32,
    open: bool,
}

/// 截图目录与基线。
struct Shots {
    dir: PathBuf,
    baseline: Baseline,
}

fn repo_root() -> PathBuf {
    // `CARGO_MANIFEST_DIR` 是 `src/arcradar-app`。
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("仓库根")
        .to_path_buf()
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// 候选目录里第一个含有 `marker` 文件的。
fn pick(dirs: &[PathBuf], marker: &str) -> Option<PathBuf> {
    dirs.iter().find(|d| d.join(marker).is_file()).cloned()
}

fn shots() -> Option<Shots> {
    let root = repo_root();
    let dir = match env_path(SHOTS_ENV) {
        Some(dir) => dir,
        None => pick(
            &[root.join("screenshots"), root.join("../screenshots")],
            "index.json",
        )?,
    };
    let baseline_path = env_path(BASELINE_ENV).unwrap_or_else(|| dir.join("index.json"));
    let text = std::fs::read_to_string(&baseline_path)
        .unwrap_or_else(|e| panic!("基线 {} 无法读取：{e}", baseline_path.display()));
    let baseline: Baseline = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("基线 {} 无法解析：{e}", baseline_path.display()));
    Some(Shots { dir, baseline })
}

/// 数据包目录；没有可用数据包时为 `None`。
fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = env_path(DATA_ENV) {
        return dir.join("manifest.json").is_file().then_some(dir);
    }
    let root = repo_root();
    pick(&[root.join("data"), root.join("../data")], "manifest.json")
}

fn skip(what: &str, why: String) {
    println!("跳过截图回归（{what}）：{why}");
}

/// 跑一次可执行文件：退出是否成功、标准输出、标准错误。
fn run(args: &[String]) -> (bool, String, String) {
    let out = Command::new(EXE)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("无法启动 {EXE}：{e}"));
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `name` 之后（跳过空格与冒号、逗号）紧跟的那个数字记号：`"x0: 44"` 里的 `44`。
fn field_token<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let at = s.find(name)? + name.len();
    let tail = s[at..].trim_start_matches([' ', '：', ':', ',', '，']);
    let end = tail
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(tail.len());
    (!tail[..end].is_empty()).then(|| &tail[..end])
}

/// `name` 之前紧挨着的那个数字记号：`"238 内点"` 里的 `238`。
fn token_before<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let head = s[..s.find(name)?].trim_end_matches([' ', '：', ':', ',', '，']);
    let start = head
        .char_indices()
        .rfind(|(_, c)| !(c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+'))
        .map_or(0, |(i, c)| i + c.len_utf8());
    (!head[start..].is_empty()).then(|| &head[start..])
}

fn field_i32(s: &str, name: &str) -> Option<i32> {
    field_token(s, name)?.parse().ok()
}

fn field_f64(s: &str, name: &str) -> Option<f64> {
    field_token(s, name)?.parse().ok()
}

fn rect_of(s: &str) -> Option<[i32; 4]> {
    Some([
        field_i32(s, "x0")?,
        field_i32(s, "y0")?,
        field_i32(s, "x1")?,
        field_i32(s, "y1")?,
    ])
}

/// 解析 Rust 的 `{:?}` 输出里的 `Some(Rect { x0: 44, .. })` / `None`。
fn opt_rect(s: &str) -> Option<Option<[i32; 4]>> {
    let t = s.trim();
    if t == "None" {
        Some(None)
    } else {
        rect_of(t).map(Some)
    }
}

#[derive(Default)]
struct Analyze {
    size: Option<(i32, i32)>,
    gates: Vec<Gate>,
    lock: Option<(String, i32, f64)>,
    window: Option<[i32; 4]>,
    legend: Option<(i32, i32, f64, usize, i32)>,
    /// 任务面板：`Some(None)` 是「没有」，`None` 是这一行没出现。
    task: Option<Option<[i32; 4]>>,
    /// 数据包里的点位条数（只在打印了它时有）、选中数、落在地图可见范围内数。
    markers: Option<(Option<usize>, usize, usize)>,
    engine_ms: Option<f64>,
}

fn parse_analyze(out: &str) -> Analyze {
    let mut a = Analyze::default();
    for line in out.lines() {
        let t = line.trim();
        if a.size.is_none()
            && let Some((_, rest)) = t.rsplit_once('：')
            && let Some((w, h)) = rest.split_once('x')
            && let (Ok(w), Ok(h)) = (w.parse::<i32>(), h.parse::<i32>())
        {
            a.size = Some((w, h));
        } else if let Some(rest) = t.strip_prefix("布局 ") {
            let (Some(scale), Some(area), Some(dark), Some(rows)) = (
                field_f64(rest, "scale"),
                field_f64(rest, "标题亮面积"),
                field_f64(rest, "暗占比"),
                field_i32(rest, "图标行"),
            ) else {
                panic!("无法解析布局行 {t:?}");
            };
            a.gates.push(Gate {
                mode: rest.split(' ').next().unwrap_or_default().to_string(),
                scale,
                area,
                dark,
                rows,
                open: t.ends_with("→ 打开"),
            });
        } else if let Some(rest) = t.strip_prefix("锁定 ") {
            let key = rest.split('：').next().unwrap_or_default().to_string();
            let inliers = token_before(rest, "内点").and_then(|v| v.parse::<i32>().ok());
            if let (Some(inliers), Some(scale)) = (inliers, field_f64(rest, "scale")) {
                a.lock = Some((key, inliers, scale));
            }
        } else if let Some((window, rest)) = t.split_once("，图例 ")
            && let Some((legend, task)) = rest.split_once("，任务面板 ")
        {
            a.window = rect_of(window);
            a.legend = legend
                .strip_prefix("Some(")
                .and_then(|l| l.strip_suffix(')'))
                .and_then(|l| {
                    Some((
                        field_i32(l, "top")?,
                        field_i32(l, "bottom")?,
                        field_f64(l, "pitch")?,
                        usize::try_from(field_i32(l, "rows")?).ok()?,
                        field_i32(l, "left")?,
                    ))
                });
            a.task = opt_rect(task);
        } else if let Some(rest) = t.strip_prefix("点位：") {
            let total = field_token(rest, "离线").and_then(|v| v.parse::<usize>().ok());
            let selected = field_token(rest, "选中").and_then(|v| v.parse::<usize>().ok());
            let inside =
                field_token(rest, "落在地图可见范围内").and_then(|v| v.parse::<usize>().ok());
            if let (Some(selected), Some(inside)) = (selected, inside) {
                a.markers = Some((total, selected, inside));
            }
        } else if t.starts_with("引擎用时 ") {
            a.engine_ms = field_f64(t, "引擎用时");
        }
    }
    a
}

enum Ocr {
    /// 这一帧读出了图例第一行的各行，以及它匹配到的事件。
    Read {
        lines: Vec<String>,
        event: Option<EventName>,
    },
    /// 没有中文 OCR 语言包，或 PowerShell 失败：换一台机器就是这种情况。
    Unavailable,
    /// 地图门控不成立，或图例第一行裁不出来，或输出读不懂。
    Broken(String),
}

fn parse_ocr(out: &str) -> Ocr {
    let mut lines = None;
    let mut event = None;
    for line in out.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("OCR：") {
            // Rust 的 `{:?}` 对普通字符串就是 JSON；读不懂时原样留着，让比对去报。
            lines = Some(
                serde_json::from_str::<Vec<String>>(rest)
                    .unwrap_or_else(|_| vec![rest.to_string()]),
            );
        } else if let Some(rest) = t.strip_prefix("→ 图例事件：") {
            let Some((cn, name)) = rest
                .split_once('（')
                .and_then(|(cn, n)| Some((cn, n.strip_suffix('）')?)))
            else {
                return Ocr::Broken(format!("无法解析事件行 {t:?}"));
            };
            event = Some(EventName {
                cn: cn.to_string(),
                name: name.to_string(),
            });
        } else if t.starts_with("→ 第一行不是事件行") {
            event = None;
        } else if t.contains("OCR 不可用") {
            return Ocr::Unavailable;
        } else if t.contains("地图门控不成立") || t.contains("图例第一行裁不出来") {
            return Ocr::Broken(t.to_string());
        }
    }
    match lines {
        Some(lines) => Ocr::Read { lines, event },
        None => Ocr::Broken(format!("输出里没有 OCR 行：{out}")),
    }
}

/// 基线里 `gate` 的每一条。1920 帧是一个对象，3440 帧是数组。
fn gates_of(v: &Value) -> Vec<Gate> {
    let one = |g: &Value| Gate {
        mode: g["layout"].as_str().unwrap_or("?").to_string(),
        scale: g["scale"].as_f64().unwrap_or_default(),
        area: g["area"].as_f64().unwrap_or_default(),
        dark: g["dark"].as_f64().unwrap_or_default(),
        rows: g["rows"].as_i64().unwrap_or_default() as i32,
        open: g["open"].as_bool().unwrap_or_default(),
    };
    match v {
        Value::Array(items) => items.iter().map(one).collect(),
        g => vec![one(g)],
    }
}

/// 文件名里的地图与层：`<raid|lobby>_<map>_L<层>_<变体>_<两位序号>.<png|jpg>`。
fn key_from_name(name: &str) -> Option<String> {
    let mut parts = name.split('_');
    let _prefix = parts.next()?;
    let map = parts.next()?;
    let layer = parts.next()?.strip_prefix('L')?;
    Some(format!("{map}_{layer}_whole"))
}

fn superseded(frame: &str, field: &str) -> Option<Value> {
    SUPERSEDED
        .iter()
        .find(|s| s.frame == frame && s.field == field)
        .map(|s| serde_json::from_str(s.value).expect("SUPERSEDED 的值必须是 JSON"))
}

fn superseded_why(frame: &str, field: &str) -> String {
    SUPERSEDED
        .iter()
        .find(|s| s.frame == frame && s.field == field)
        .map(|s| format!("（{}；index.json 已更新就删掉 tests 里的这一条）", s.why))
        .unwrap_or_default()
}

/// 一帧的检查结果：失败说明，以及打印用的实测行。
#[derive(Default)]
struct FrameReport {
    failures: Vec<String>,
    row: Option<String>,
}

impl FrameReport {
    fn check(&mut self, what: &str, ok: bool, detail: impl FnOnce() -> String) {
        if !ok {
            self.failures.push(format!("{what} —— {}", detail()));
        }
    }

    fn fail(&mut self, why: String) {
        self.failures.push(why);
    }
}

/// 同时跑几帧。每个帧各起一个进程，引擎内部已经用满 OpenCV 的线程池，所以这里只分到
/// 一半的逻辑核心、最多四个：再多的收益很小，而每个进程都要各自加载一遍数据包。
fn workers() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 4)
}

/// 对每一帧跑 `f`，结果按帧名（基线里的顺序）返回。
fn per_frame<T: Send>(names: &[String], f: impl Fn(&str) -> T + Sync) -> Vec<(String, T)> {
    let next = AtomicUsize::new(0);
    let out = Mutex::new(Vec::with_capacity(names.len()));
    std::thread::scope(|s| {
        for _ in 0..workers().min(names.len()) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(name) = names.get(i) else { break };
                    let got = f(name);
                    out.lock().expect("结果锁").push((i, name.clone(), got));
                }
            });
        }
    });
    let mut got = out.into_inner().expect("结果锁");
    got.sort_by_key(|(i, _, _)| *i);
    got.into_iter().map(|(_, name, got)| (name, got)).collect()
}

/// 汇总各帧结果并断言全过。不符项先按帧序打印出来，再让断言失败：失败信息与逐帧实测行
/// 走同一个输出流，读起来才是一个整体。
fn finish(title: &str, frames: Vec<(String, FrameReport)>) {
    let mut failures = Vec::new();
    for (name, report) in frames {
        if let Some(row) = &report.row {
            println!("{name}：{row}");
        }
        failures.extend(report.failures.into_iter().map(|f| format!("{name}：{f}")));
    }
    if !failures.is_empty() {
        println!("{title}：{} 处与基线不符", failures.len());
        for failure in &failures {
            println!("  {failure}");
        }
    }
    assert!(
        failures.is_empty(),
        "{title}：{} 处与基线不符",
        failures.len()
    );
}

#[test]
fn analyze_matches_the_baseline() {
    let Some(shots) = shots() else {
        skip(
            "布局、锁定、面板、点位",
            format!("没有截图目录（设 {SHOTS_ENV} 指向含 index.json 的目录）"),
        );
        return;
    };
    let Some(data) = data_dir() else {
        skip(
            "布局、锁定、面板、点位",
            format!("没有数据包（设 {DATA_ENV} 指向含 manifest.json 的目录）"),
        );
        return;
    };
    println!(
        "截图目录 {}，数据包 {}",
        shots.dir.display(),
        data.display()
    );
    if !data.join("cn").is_dir() {
        println!("数据包没有 cn/：这些帧的点位数会是 0，引擎的点位投影没有被检验到");
    }
    let names: Vec<String> = shots.baseline.frames.keys().cloned().collect();
    let started = Instant::now();
    let frames = per_frame(&names, |name| {
        let mut report = FrameReport::default();
        let base = &shots.baseline.frames[name];
        let path = shots.dir.join(name);
        if !path.is_file() {
            report.fail(format!("基线里有这一帧，但 {} 不存在", path.display()));
            return report;
        }
        let (ok, out, err) = run(&[
            "--analyze".into(),
            path.to_string_lossy().into_owned(),
            "--data".into(),
            data.to_string_lossy().into_owned(),
        ]);
        if !ok {
            report.fail(format!("--analyze 失败\n{out}\n{err}"));
            return report;
        }
        let got = parse_analyze(&out);

        // 尺寸：整屏截图不裁剪、不缩放。
        report.check(
            "尺寸",
            got.size == Some((base.size[0], base.size[1])),
            || format!("基线 {:?}，实测 {:?}", base.size, got.size),
        );

        // 布局与门控：候选的个数、模式、缩放、读数、开关都与基线相同；必须恰好一个打开且是
        // Center；3440 帧的 Edge 必须关闭。
        let want = gates_of(&base.gate);
        let same = got.gates.len() == want.len()
            && got.gates.iter().zip(&want).all(|(g, w)| {
                g.mode == w.mode
                    && (g.scale - w.scale).abs() <= w.scale * SCALE_TOLERANCE
                    && (g.area - w.area).abs() <= AREA_TOLERANCE
                    && (g.dark - w.dark).abs() <= DARK_TOLERANCE
                    && g.rows == w.rows
                    && g.open == w.open
            });
        report.check("布局与门控", same, || {
            format!("基线 {want:?}，实测 {:?}", got.gates)
        });
        let open: Vec<&Gate> = got.gates.iter().filter(|g| g.open).collect();
        report.check(
            "布局必须中心打开",
            open.len() == 1 && open[0].mode == "Center",
            || format!("实测 {:?}", got.gates),
        );
        report.check(
            "3440 帧 Edge 必须关闭",
            got.gates.len() < 2 || got.gates.iter().any(|g| g.mode == "Edge" && !g.open),
            || format!("实测 {:?}", got.gates),
        );

        // 锁定：键必须等于文件名里的地图与层，也等于基线；内点不低于采纳门，也不低于基线的一半。
        let Some((key, inliers, scale)) = got.lock.clone() else {
            report.fail(format!("没有锁定任何参考图\n{out}\n{err}"));
            return report;
        };
        let want_key = key_from_name(name);
        report.check(
            "锁定与文件名不一致",
            want_key.as_deref() == Some(key.as_str()),
            || format!("文件名要求 {want_key:?}，实测 {key}"),
        );
        report.check("锁定与基线不一致", key == base.lock.key, || {
            format!("基线 {}，实测 {key}", base.lock.key)
        });
        report.check(
            "内点低于采纳门",
            inliers >= arcradar_core::track::MIN_INLIERS,
            || {
                format!(
                    "实测 {inliers}，采纳门 {}",
                    arcradar_core::track::MIN_INLIERS
                )
            },
        );
        report.check(
            "内点低于基线的一半",
            f64::from(inliers) >= f64::from(base.lock.inliers) / 2.0,
            || format!("基线 {}，实测 {inliers}", base.lock.inliers),
        );
        report.check(
            "锁定缩放",
            (scale - base.lock.scale).abs() <= base.lock.scale * SCALE_TOLERANCE,
            || format!("基线 {:.6}，实测 {scale:.6}", base.lock.scale),
        );

        // 地图可见范围与任务面板：raid 帧必须没有任务面板。
        report.check(
            "地图可见范围",
            got.window == Some(base.window),
            || format!("基线 {:?}，实测 {:?}", base.window, got.window),
        );
        report.check(
            "任务面板",
            if base.task_panel {
                matches!(got.task, Some(Some(_)))
            } else {
                got.task == Some(None)
            },
            || format!("基线 {}，实测 {:?}", base.task_panel, got.task),
        );

        // 图例：上边缘与左边缘是几何量，行距是量度，行数是诊断量；下边缘跟着行数走。
        let Some((top, bottom, pitch, rows, left)) = got.legend else {
            report.fail(format!("没有检测到图例\n{out}"));
            return report;
        };
        report.check("图例上边缘", top == base.legend.top, || {
            format!("基线 {}，实测 {top}", base.legend.top)
        });
        report.check("图例左边缘", left == base.legend.left, || {
            format!("基线 {}，实测 {left}", base.legend.left)
        });
        report.check(
            "图例行距",
            (pitch - base.legend.pitch).abs() <= PITCH_TOLERANCE,
            || format!("基线 {:.3}，实测 {pitch:.3}", base.legend.pitch),
        );
        report.check(
            "图例行数",
            rows.abs_diff(base.legend.rows) <= ROWS_TOLERANCE,
            || format!("基线 {}，实测 {rows}", base.legend.rows),
        );
        report.check(
            "图例下边缘",
            (f64::from(bottom) - f64::from(base.legend.bottom)).abs() <= base.legend.pitch,
            || format!("基线 {}，实测 {bottom}", base.legend.bottom),
        );

        // 点位：数量与基线不可比（见模块文档），只查不变量。
        let (total, selected, inside) = got.markers.unwrap_or((None, 0, 0));
        report.check(
            "点位落在可见范围内多于选中",
            inside <= selected,
            || format!("选中 {selected}，落在可见范围内 {inside}"),
        );
        if let Some(total) = total {
            report.check(
                "点位选中多于数据包里的条数",
                selected <= total,
                || format!("数据包 {total} 条，选中 {selected}"),
            );
        }

        report.row = Some(format!(
            "{}x{} 锁定 {key} 内点 {inliers}（基线 {}） scale {scale:.4} 图例 rows {rows} \
             点位 {selected}/{inside}（基线 {}/{}） 引擎 {} ms",
            base.size[0],
            base.size[1],
            base.lock.inliers,
            base.markers.selected,
            base.markers.in_window,
            got.engine_ms
                .map_or_else(|| "?".to_string(), |ms| format!("{ms:.0}")),
        ));
        report
    });
    println!(
        "--analyze：{} 帧，{} 路并行，用时 {:.1} s",
        names.len(),
        workers().min(names.len()),
        started.elapsed().as_secs_f64()
    );
    finish("布局、锁定、面板、点位", frames);
}

#[test]
fn ocr_row_matches_the_baseline() {
    let Some(shots) = shots() else {
        skip(
            "图例事件行",
            format!("没有截图目录（设 {SHOTS_ENV} 指向含 index.json 的目录）"),
        );
        return;
    };
    let names: Vec<String> = shots.baseline.frames.keys().cloned().collect();
    let started = Instant::now();
    let frames = per_frame(&names, |name| {
        let mut report = FrameReport::default();
        let base = &shots.baseline.frames[name];
        let path = shots.dir.join(name);
        if !path.is_file() {
            report.fail(format!("基线里有这一帧，但 {} 不存在", path.display()));
            return report;
        }
        let (ok, out, err) = run(&["--ocr-row".into(), path.to_string_lossy().into_owned()]);
        if !ok {
            report.fail(format!("--ocr-row 失败\n{out}\n{err}"));
            return report;
        }
        match parse_ocr(&out) {
            Ocr::Unavailable => {
                report.row = Some("OCR 不可用（没有中文 OCR 语言包），跳过这一帧".to_string());
            }
            Ocr::Broken(why) => report.fail(why),
            Ocr::Read { lines, event } => {
                let want_lines: Vec<String> = superseded(name, "ocr")
                    .map(|v| serde_json::from_value(v).expect("ocr 覆盖值是字符串数组"))
                    .unwrap_or_else(|| base.ocr.clone());
                let want_event: Option<EventName> = superseded(name, "event")
                    .map(|v| serde_json::from_value(v).expect("event 覆盖值是事件名或 null"))
                    .unwrap_or_else(|| base.event.clone());
                report.check("OCR 行", lines == want_lines, || {
                    format!(
                        "基线 {want_lines:?}，实测 {lines:?}{}",
                        superseded_why(name, "ocr")
                    )
                });
                report.check("图例事件", event == want_event, || {
                    format!(
                        "基线 {want_event:?}，实测 {event:?}{}",
                        superseded_why(name, "event")
                    )
                });
                report.row = Some(format!("OCR {lines:?} → {event:?}"));
            }
        }
        report
    });
    let unavailable = frames
        .iter()
        .filter(|(_, r)| {
            r.row
                .as_deref()
                .is_some_and(|r| r.starts_with("OCR 不可用"))
        })
        .count();
    println!(
        "--ocr-row：{} 帧（{unavailable} 帧 OCR 不可用），{} 路并行，用时 {:.1} s",
        names.len(),
        workers().min(names.len()),
        started.elapsed().as_secs_f64()
    );
    finish("图例事件行", frames);
}
