//! 长时间检测不到地图界面时的引导：为什么看不到叠加层，以及怎么解决。
//!
//! 判定是一个纯状态机（[`Watch`]），只由空闲节拍推进：它看探测到了什么、截屏路径是否
//! 完好，不知道任何窗口或进程 —— 应用从不查找、枚举或截取别的进程的窗口，所以「用户
//! 正在玩游戏、想看叠加层」这件事只能靠屏幕上的证据来推断：
//!
//! * 抓屏路径出了问题：桌面复制不可用或反复取不到帧（独占全屏的典型表现），或
//! * 屏幕上持续出现类似图例标题的区域，却对不上等间距图标行（显示器、分辨率或 HUD 缩放
//!   与识别用的布局不一致）。
//!
//! 两条证据都没有时保持沉默：用户没开游戏、或只是在浏览菜单，都不该被打扰。引导每次
//! 安装只给一次，并且本次运行里一旦检测到过地图就再也不问。
//!
//! 另有一件与屏幕证据无关的事：进程以非提权方式运行（提权被拒绝、提权失败或
//! `ARCRADAR_NO_ELEVATE=1`）时热键可能送不到，而用户看不出原因。[`ElevationNotice`] 判定
//! 这次运行要不要给出一次气泡提示，[`ELEVATION_LINE`] 是写进说明里的那一条。

use std::path::Path;
use std::time::Duration;

use windows::Win32::UI::Shell::IsUserAnAdmin;

/// 连续这么久没有检测到地图、并且有证据表明叠加层本该出现时，给出一次引导。
pub const QUIET_BEFORE_HINT: Duration = Duration::from_secs(15);
/// 屏幕上类似图例标题的区域持续这么久，才算确实有东西可看。
/// 按时间累计而不是按探测次数：静止的桌面上探测每秒才跑一次，动画的桌面上每秒五次。
pub const PARTIAL_BEFORE_HINT: Duration = Duration::from_secs(5);
/// 两个空闲节拍之间最多算多久。节拍间隔本来就不到一秒；更长的间隔来自别的工作
/// （地图打开过、输出重建），那些时间不算作「安静地没有检测到地图」。
pub const MAX_TICK: Duration = Duration::from_secs(1);

/// 引导窗口的标题。
pub const TITLE: &str = "ArcRadar · 为什么看不到叠加层";

/// 气泡通知里的一句话。托盘的信息字段放不下完整说明，完整说明在引导窗口里。
pub const SUMMARY: &str =
    "一直没检测到游戏地图界面，叠加层不会出现。点托盘图标 →「为什么看不到叠加层」看原因和解决办法。";

/// 未提权提示的气泡文案。完整说明在「为什么看不到叠加层」里。
pub const ELEVATION_SUMMARY: &str =
    "本程序未以管理员身份运行：游戏以管理员身份运行时，热键（F9、F10、F11）可能不可用。点托盘图标 →「为什么看不到叠加层」看解决办法。";

/// 进程不是管理员时写进「为什么看不到叠加层」的那一条。
pub const ELEVATION_LINE: &str = "热键可能不可用：游戏以管理员身份运行时需以管理员身份启动本程序";

/// 未提权提示的记录文件，与 `state.json` 在同一个目录。
///
/// 单独一个文件，而不是 `state.json` 里的一个字段：应用在运行中用自己的内存副本整体改写
/// `state.json`，写在别处的字段会被它抹掉，提示就会每次启动都弹。
const ELEVATION_FILE: &str = "elevation-notice.json";

/// 一次空闲探测看到了什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    /// 门控成立：地图界面已打开。
    Hit,
    /// 图例标题带成立，但等间距图标行不够：屏幕上有类似图例的东西，布局却对不上。
    Partial,
    /// 读到的区域里没有图例。
    Miss,
}

/// 引导只看这些事实，全部由调用方从运行状态里取。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    /// 抓屏路径在这段安静的时间里出过问题：桌面复制不可用，或反复取不到帧。
    pub capture_trouble: bool,
    /// 目标显示器处于 HDR。它有自己的提示，这里只在说明里引用。
    pub hdr: bool,
    /// 本进程以管理员令牌运行。游戏以管理员身份运行时，非管理员进程收不到热键（UIPI）。
    pub elevated: bool,
    /// 读过图例事件行，而 OCR 什么都没读出来（没有中文 OCR 语言包）。
    pub ocr_unavailable: bool,
}

/// 引导判定找到的证据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// 抓屏路径出了问题，只剩 GDI 一条路。
    CaptureRestricted,
    /// 屏幕上出现过类似图例标题的区域，但图标行对不上。
    LayoutMismatch,
}

impl Reason {
    /// 写进日志的短说法。
    pub fn zh(self) -> &'static str {
        match self {
            Reason::CaptureRestricted => "抓屏受限",
            Reason::LayoutMismatch => "布局对不上",
        }
    }
}

/// 「长时间没有检测到地图」的跟踪器，只在空闲节拍上推进。
#[derive(Clone, Debug)]
pub struct Watch {
    /// 连续没有检测到地图的时长。
    quiet: Duration,
    /// 本次运行里检测到过地图。
    map_seen: bool,
    /// 这段安静的时间里，屏幕上有多久是「标题带成立、图标行不够」。
    partial: Duration,
    /// 引导已经给出过：本次运行，或以前的运行留下的记录。
    shown: bool,
}

impl Watch {
    /// `shown_before`：以前的运行是否已经给过引导。
    pub fn new(shown_before: bool) -> Self {
        Self {
            quiet: Duration::ZERO,
            map_seen: false,
            partial: Duration::ZERO,
            shown: shown_before,
        }
    }

    /// 地图界面检测到了：本次运行不再给引导。
    pub fn map_detected(&mut self) {
        self.map_seen = true;
        self.quiet = Duration::ZERO;
        self.partial = Duration::ZERO;
    }

    /// 一次空闲节拍：这次探测距上一次多久、看到了什么。
    ///
    /// 返回需要给出引导的那一刻，以及促成它的证据；其余时候都是 `None`。引导只给一次：
    /// 给出之后 `shown` 置位，之后的节拍一律沉默。
    pub fn observe(&mut self, dt: Duration, probe: Probe, facts: &Facts) -> Option<Vec<Reason>> {
        if probe == Probe::Hit {
            self.map_detected();
            return None;
        }
        let dt = dt.min(MAX_TICK);
        self.quiet = self.quiet.saturating_add(dt);
        if probe == Probe::Partial {
            self.partial = self.partial.saturating_add(dt);
        }
        if self.shown || self.map_seen || self.quiet < QUIET_BEFORE_HINT {
            return None;
        }
        let reasons = self.reasons(facts);
        if reasons.is_empty() {
            return None;
        }
        self.shown = true;
        Some(reasons)
    }

    /// 到目前为止看到的证据。托盘里再次查看说明时也用它，所以它不依赖是否已经给过引导。
    pub fn reasons(&self, facts: &Facts) -> Vec<Reason> {
        let mut reasons = Vec::new();
        if facts.capture_trouble {
            reasons.push(Reason::CaptureRestricted);
        }
        if self.partial >= PARTIAL_BEFORE_HINT {
            reasons.push(Reason::LayoutMismatch);
        }
        reasons
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    pub fn quiet(&self) -> Duration {
        self.quiet
    }

    pub fn partial(&self) -> Duration {
        self.partial
    }

    pub fn map_seen(&self) -> bool {
        self.map_seen
    }
}

/// 引导窗口的完整说明：`facts` 是当前事实，`reasons` 是本次运行观察到的证据。
///
/// 独占全屏与缺少中文 OCR 语言包列在固定原因里：前者从屏幕上不一定看得出（叠加层窗口
/// 盖不到独占全屏的画面上），后者只影响图例事件行，地图打开之前无从得知。其余各项只在
/// 确有对应事实时才写出来。
pub fn text(facts: &Facts, reasons: &[Reason]) -> String {
    let mut s = String::new();
    s.push_str(TITLE);
    s.push_str("\n\n叠加层只在检测到游戏地图界面时出现。看不到它时，常见原因：\n\n");
    s.push_str(
        "· 游戏以独占全屏运行：叠加层窗口盖不到独占全屏的画面上。\n  \
         解决：游戏画面设置里改成「无边框窗口」或「窗口化全屏」，再打开地图。\n\n",
    );
    if reasons.contains(&Reason::CaptureRestricted) {
        s.push_str(
            "· 抓屏受限：桌面复制不可用或反复取不到帧，现在只剩 GDI 一条路（独占全屏，或别的程序占用了桌面复制）。\n  \
             解决：同上；仍然不行时用 --force-gdi 启动，代价是每帧更慢。\n\n",
        );
    }
    if reasons.contains(&Reason::LayoutMismatch) {
        s.push_str(
            "· 布局对不上：屏幕上出现过类似图例标题的区域，但等间距图标行不够。\n  \
             解决：把地图开到本程序目标的那个显示器（--monitor n），并恢复游戏默认的分辨率与 HUD 缩放。\n\n",
        );
    }
    if !facts.elevated {
        s.push_str("· 未以管理员身份运行：");
        s.push_str(ELEVATION_LINE);
        s.push_str(
            "（否则 F9、F10、F11 送不到本程序）。\n  \
             解决：重新启动 ArcRadar，在 UAC 提示里点「是」。\n\n",
        );
    }
    if facts.hdr {
        s.push_str(
            "· 目标显示器处于 HDR：抓屏得到的是转换后的 8 位颜色，识别可能不准（已单独提示）。\n  \
             解决：在游戏或显示设置里关闭 HDR。\n\n",
        );
    }
    s.push_str("地图出现之后：\n\n");
    s.push_str(
        "· 缺少中文 OCR 语言包：图例事件行读不出来，这一局的事件名称与倒计时退回排期",
    );
    if facts.ocr_unavailable {
        s.push_str("（本次运行已观察到）");
    }
    s.push_str(
        "。\n  解决：设置 → 时间和语言 → 语言和区域 → 中文（简体）→ 语言选项 → 添加「文字扫描（OCR）」。\n\n",
    );
    s.push_str("这份说明随时可以从托盘图标 →「为什么看不到叠加层」再次打开。\n");
    s
}

/// 本进程是否以管理员令牌运行。
pub fn is_elevated() -> bool {
    // SAFETY: 没有参数；该 API 只读取当前进程的令牌。
    unsafe { IsUserAnAdmin().as_bool() }
}

/// 未提权提示：这次运行要不要给，以及「只给一次」的记录。
#[derive(Clone, Copy, Debug, Default)]
pub struct ElevationNotice {
    shown: bool,
}

impl ElevationNotice {
    /// `shown_before`：以前的运行是否已经给过提示。
    pub fn new(shown_before: bool) -> Self {
        Self { shown: shown_before }
    }

    /// 这次运行要不要给出提示。
    ///
    /// 三个条件同时成立才给：交互式运行（命令行工具不用热键）、本进程不是管理员、以前没
    /// 给过。提权被拒绝、提权失败与 `ARCRADAR_NO_ELEVATE=1` 都落在第二个条件里 —— 它们的
    /// 结果一样：进程继续以非管理员身份运行。给出之后 `shown` 置位，本次运行不再问。
    pub fn decide(&mut self, interactive: bool, elevated: bool) -> bool {
        if self.shown || !interactive || elevated {
            return false;
        }
        self.shown = true;
        true
    }
}

/// 以前的运行是否已经给过未提权提示。文件存在即算给过：写坏的记录不该让提示每次启动都弹。
pub fn elevation_notice_shown(dir: &Path) -> bool {
    dir.join(ELEVATION_FILE).is_file()
}

/// 记住未提权提示已经给过。返回是否写成了。
pub fn remember_elevation_notice(dir: &Path) -> bool {
    std::fs::write(dir.join(ELEVATION_FILE), "{\"shown\":true}\n").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            capture_trouble: false,
            hdr: false,
            elevated: true,
            ocr_unavailable: false,
        }
    }

    #[test]
    fn nothing_is_said_while_the_user_is_simply_not_playing() {
        let mut w = Watch::new(false);
        // 一分钟没有任何证据：没开游戏、只在浏览菜单，都是这个样子。
        for _ in 0..60 {
            assert_eq!(w.observe(Duration::from_secs(1), Probe::Miss, &facts()), None);
        }
        assert!(!w.shown());
        assert_eq!(w.quiet(), Duration::from_secs(60));
    }

    #[test]
    fn capture_trouble_alone_is_enough_after_the_quiet_period() {
        let mut w = Watch::new(false);
        let f = Facts {
            capture_trouble: true,
            ..facts()
        };
        // 证据本身不够：还没安静够久。
        for _ in 0..14 {
            assert_eq!(w.observe(Duration::from_secs(1), Probe::Miss, &f), None);
        }
        assert!(!w.shown());
        assert_eq!(
            w.observe(Duration::from_secs(1), Probe::Miss, &f),
            Some(vec![Reason::CaptureRestricted])
        );
        assert!(w.shown());
        // 只说一次。
        assert_eq!(w.observe(Duration::from_secs(600), Probe::Miss, &f), None);
    }

    #[test]
    fn a_legend_like_band_that_comes_and_goes_never_counts() {
        let mut w = Watch::new(false);
        // 偶尔一次可能只是某个深色窗口恰好落在那个位置。
        assert_eq!(w.observe(Duration::from_secs(1), Probe::Partial, &facts()), None);
        assert_eq!(w.observe(Duration::from_secs(1), Probe::Miss, &facts()), None);
        assert_eq!(w.partial(), Duration::from_secs(1));
        // 按时间累计，与探测频率无关：静止桌面上每秒一次，动画桌面上每秒五次。
        for _ in 0..4 {
            assert_eq!(w.observe(Duration::from_millis(200), Probe::Partial, &facts()), None);
        }
        assert!(w.partial() < PARTIAL_BEFORE_HINT);
        // 之后是普通的桌面：安静再久也不说。
        for _ in 0..20 {
            assert_eq!(w.observe(Duration::from_secs(1), Probe::Miss, &facts()), None);
        }
        assert!(!w.shown());
    }

    #[test]
    fn a_legend_like_band_that_persists_counts_once_the_wait_is_over() {
        let mut w = Watch::new(false);
        // 动画桌面上每秒探测五次，累计的是时间而不是次数。
        for _ in 0..74 {
            assert_eq!(w.observe(Duration::from_millis(200), Probe::Partial, &facts()), None);
        }
        assert_eq!(w.quiet(), Duration::from_millis(14_800));
        assert_eq!(
            w.observe(Duration::from_millis(200), Probe::Partial, &facts()),
            Some(vec![Reason::LayoutMismatch])
        );
    }

    #[test]
    fn both_kinds_of_evidence_are_reported_together() {
        let mut w = Watch::new(false);
        let f = Facts {
            capture_trouble: true,
            ..facts()
        };
        for _ in 0..14 {
            assert_eq!(w.observe(Duration::from_secs(1), Probe::Partial, &f), None);
        }
        assert_eq!(
            w.observe(Duration::from_secs(1), Probe::Partial, &f),
            Some(vec![Reason::CaptureRestricted, Reason::LayoutMismatch])
        );
    }

    #[test]
    fn a_map_that_was_ever_detected_ends_the_question() {
        let mut w = Watch::new(false);
        let f = Facts {
            capture_trouble: true,
            ..facts()
        };
        w.observe(Duration::from_secs(10), Probe::Partial, &f);
        assert_eq!(w.observe(Duration::from_secs(1), Probe::Hit, &f), None);
        assert!(w.map_seen());
        assert_eq!(w.partial(), Duration::ZERO);
        // 之后无论空多久都不再问：用户已经知道它能用。
        assert_eq!(w.observe(Duration::from_secs(600), Probe::Miss, &f), None);
        assert!(!w.shown());
    }

    #[test]
    fn a_long_gap_between_ticks_counts_as_one_tick() {
        // 地图打开过之后的头一个空闲节拍，间隔是那段工作的时间，
        // 不是安静地等着地图的时间。
        let mut w = Watch::new(false);
        let f = Facts {
            capture_trouble: true,
            ..facts()
        };
        assert_eq!(w.observe(Duration::from_secs(3600), Probe::Miss, &f), None);
        assert_eq!(w.quiet(), MAX_TICK);
        for _ in 0..13 {
            assert_eq!(w.observe(Duration::from_secs(1), Probe::Miss, &f), None);
        }
        assert_eq!(
            w.observe(Duration::from_secs(1), Probe::Miss, &f),
            Some(vec![Reason::CaptureRestricted])
        );
    }

    #[test]
    fn a_hint_shown_in_an_earlier_run_is_remembered() {
        let mut w = Watch::new(true);
        let f = Facts {
            capture_trouble: true,
            ..facts()
        };
        assert_eq!(w.observe(Duration::from_secs(600), Probe::Miss, &f), None);
        assert!(w.shown());
    }

    #[test]
    fn reasons_report_what_has_been_observed_so_far() {
        // 托盘里再次查看说明时用的就是它：给过引导之后它照样报告当前证据。
        let mut w = Watch::new(true);
        let f = Facts {
            capture_trouble: true,
            ..facts()
        };
        w.observe(Duration::from_secs(1), Probe::Partial, &f);
        assert_eq!(w.reasons(&f), vec![Reason::CaptureRestricted]);
        for _ in 0..5 {
            w.observe(Duration::from_secs(1), Probe::Partial, &f);
        }
        assert_eq!(w.reasons(&f), vec![Reason::CaptureRestricted, Reason::LayoutMismatch]);
        // 这段安静里见过的「像图例」仍然算数，与抓屏路径现在是否完好无关。
        assert_eq!(w.reasons(&facts()), vec![Reason::LayoutMismatch]);
    }

    #[test]
    fn the_text_names_only_the_causes_that_apply() {
        let all = text(&facts(), &[Reason::CaptureRestricted, Reason::LayoutMismatch]);
        assert!(all.contains("独占全屏"));
        assert!(all.contains("--force-gdi"));
        assert!(all.contains("--monitor"));
        assert!(all.contains("OCR"));
        // 已提权、不是 HDR：这两条不写。
        assert!(!all.contains("管理员"));
        assert!(!all.contains("HDR"));

        let plain = text(&facts(), &[]);
        assert!(plain.contains("独占全屏"));
        assert!(!plain.contains("--force-gdi"));
        assert!(!plain.contains("--monitor"));
        assert!(!plain.contains("已观察到"));

        let degraded = Facts {
            elevated: false,
            hdr: true,
            ocr_unavailable: true,
            ..facts()
        };
        let t = text(&degraded, &[]);
        assert!(t.contains("管理员"));
        assert!(t.contains("UAC"));
        assert!(t.contains("HDR"));
        assert!(t.contains("已观察到"));
    }

    #[test]
    fn the_bubble_summary_fits_the_tray_info_field() {
        // `NOTIFYICONDATAW::szInfo` 是 256 个 UTF-16 码元。
        assert!(SUMMARY.encode_utf16().count() < 256);
        assert!(ELEVATION_SUMMARY.encode_utf16().count() < 256);
        assert!(TITLE.encode_utf16().count() < 64);
    }

    #[test]
    fn the_guidance_names_the_hotkey_line_only_when_not_elevated() {
        assert!(!text(&facts(), &[]).contains(ELEVATION_LINE));
        let degraded = Facts {
            elevated: false,
            ..facts()
        };
        let t = text(&degraded, &[]);
        assert!(t.contains(ELEVATION_LINE));
        // 说明里仍然给出解决办法。
        assert!(t.contains("UAC"));
    }

    #[test]
    fn an_unelevated_interactive_run_is_told_once_and_never_again() {
        let mut n = ElevationNotice::new(false);
        // 提权被拒绝、提权失败、ARCRADAR_NO_ELEVATE=1：进程都以非管理员身份继续运行。
        assert!(n.decide(true, false));
        // 只说一次：同一次运行里不再问。
        assert!(!n.decide(true, false));
        assert!(!n.decide(true, false));
    }

    #[test]
    fn an_elevated_or_non_interactive_run_is_never_told() {
        let mut elevated = ElevationNotice::new(false);
        assert!(!elevated.decide(true, true));
        // 命令行工具不用热键。
        let mut tool = ElevationNotice::new(false);
        assert!(!tool.decide(false, false));
    }

    #[test]
    fn a_notice_shown_in_an_earlier_run_is_remembered_on_disk() {
        let dir = std::env::temp_dir().join(format!("arcradar-elevation-notice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!elevation_notice_shown(&dir));
        let mut first = ElevationNotice::new(elevation_notice_shown(&dir));
        assert!(first.decide(true, false));
        assert!(remember_elevation_notice(&dir));
        assert!(elevation_notice_shown(&dir));
        // 下一次运行读到记录，沉默。
        let mut second = ElevationNotice::new(elevation_notice_shown(&dir));
        assert!(!second.decide(true, false));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
