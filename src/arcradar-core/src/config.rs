//! 用户配置：`%APPDATA%\ArcRadar\config.json`。
//!
//! 每个键都是可选的，所以旧版本写出的不完整文件仍然能加载，未知的键也出于同样原因被忽略。
//! 不是合法 JSON 的文件是错误，
//! 调用方保留它原有的配置。
//!
//! 种类开关按名字（`"category/subcategory"`）存储，绝不按种类 id：
//! id 是种类表的行下标，数据包的种类列表一变它就变。
//! `enabled_kinds` 把名字对照一张表来解析。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::kinds::{Kind, KindTable};

fn one() -> usize {
    1
}

fn ref_size() -> [f64; 2] {
    [1280.0, 720.0]
}

fn cell() -> f64 {
    26.0
}

fn max_markers() -> usize {
    700
}

fn yes() -> bool {
    true
}

fn info() -> String {
    "info".to_string()
}

fn icon_scale() -> f64 {
    1.0
}

fn badge_alpha() -> f64 {
    1.0
}

fn default_hud_opacity() -> f64 {
    0.85
}

fn default_hud_remind_minutes() -> u32 {
    5
}

/// 事件悬浮窗不透明度的允许范围与默认值。
pub const HUD_OPACITY_MIN: f64 = 0.3;
pub const HUD_OPACITY_MAX: f64 = 1.0;
pub const HUD_DEFAULT_OPACITY: f64 = 0.85;
/// 关注事件提前提醒分钟数的允许范围与默认值。
pub const HUD_REMIND_MINUTES_MIN: u32 = 1;
pub const HUD_REMIND_MINUTES_MAX: u32 = 30;
pub const HUD_DEFAULT_REMIND_MINUTES: u32 = 5;
fn de_hud_opacity<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let v = f64::deserialize(d)?;
    if v.is_finite() {
        Ok(v.clamp(HUD_OPACITY_MIN, HUD_OPACITY_MAX))
    } else {
        Ok(HUD_DEFAULT_OPACITY)
    }
}

fn de_hud_remind_minutes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(u32::deserialize(d)?.clamp(HUD_REMIND_MINUTES_MIN, HUD_REMIND_MINUTES_MAX))
}

/// 活动排期与关注提醒配置。独立悬浮窗已移除，`position` / `opacity` 仅为兼容旧配置文件保留。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventHudConfig {
    /// 桌面绝对坐标 `(x, y)`；`None` 表示尚未拖动过，放在目标显示器右上角默认位置。
    #[serde(default)]
    pub position: Option<[i32; 2]>,
    /// 窗口不透明度，夹在 `[0.3, 1.0]`。
    #[serde(default = "default_hud_opacity", deserialize_with = "de_hud_opacity")]
    pub opacity: f64,
    /// 关注事件提前提醒分钟数，夹在 `1..=30`。
    #[serde(default = "default_hud_remind_minutes", deserialize_with = "de_hud_remind_minutes")]
    pub remind_minutes: u32,
    /// 关注事件的规范名列表（`Event.name`，例如 `"Lush Blooms"`、`"Harvester"`）。
    #[serde(default)]
    pub followed: Vec<String>,
}

impl Default for EventHudConfig {
    fn default() -> Self {
        Self {
            position: None,
            opacity: default_hud_opacity(),
            remind_minutes: default_hud_remind_minutes(),
            followed: Vec::new(),
        }
    }
}

/// 图标大小的允许范围。默认值 1.0 就是内置尺寸：配置缺这个键时画面与它出现之前逐像素相同。
pub const ICON_SCALE_MIN: f64 = 0.6;
pub const ICON_SCALE_MAX: f64 = 2.0;
/// 徽标不透明度的允许范围。默认值 1.0 就是内置的不透明度。
pub const BADGE_ALPHA_MIN: f64 = 0.2;
pub const BADGE_ALPHA_MAX: f64 = 1.0;
/// 显示设置面板上「大小」的档位，由小到大。默认的 1.0 是其中一档。
pub const ICON_SCALE_STEPS: [f64; 6] = [0.6, 0.8, 1.0, 1.25, 1.5, 2.0];
/// 显示设置面板上「不透明度」的档位，由淡到浓。默认的 1.0 是其中一档。
pub const BADGE_ALPHA_STEPS: [f64; 5] = [0.2, 0.4, 0.6, 0.8, 1.0];

fn de_icon_scale<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(f64::deserialize(d)?.clamp(ICON_SCALE_MIN, ICON_SCALE_MAX))
}

fn de_badge_alpha<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(f64::deserialize(d)?.clamp(BADGE_ALPHA_MIN, BADGE_ALPHA_MAX))
}

/// `steps`（升序）里 `current` 的下一档，按 `up` 的方向走；走到头回到另一端。
/// 手写的值不在档位上时，往上取更大的第一档、往下取更小的最后一档。
fn step(steps: &[f64], current: f64, up: bool) -> f64 {
    if up {
        steps
            .iter()
            .find(|s| **s > current + 1e-9)
            .copied()
            // 已经是最大的一档：回到最小的一档。
            .unwrap_or(steps[0])
    } else {
        steps
            .iter()
            .rev()
            .find(|s| **s < current - 1e-9)
            .copied()
            // 已经是最小的一档：回到最大的一档。
            .unwrap_or(steps[steps.len() - 1])
    }
}

/// `steps`（升序）里 `current` 移动 `delta` 档后的值：向上取严格大于 `current` 的档，
/// 向下取严格小于 `current` 的档，到头后停在最小或最大一档，不绕回另一端。
fn step_clamped(steps: &[f64], current: f64, delta: i32) -> f64 {
    let mut value = current;
    let n = delta.unsigned_abs();
    for _ in 0..n {
        let next = if delta > 0 {
            steps.iter().find(|s| **s > value + 1e-9).copied()
        } else {
            steps.iter().rev().find(|s| **s < value - 1e-9).copied()
        };
        match next {
            Some(v) => value = v,
            None => return if delta > 0 { steps[steps.len() - 1] } else { steps[0] },
        }
    }
    value.clamp(steps[0], steps[steps.len() - 1])
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// 显示器下标，1 = 主显示器。
    #[serde(default = "one")]
    pub monitor: usize,
    /// 界面所针对的参考帧，单位为界面像素。除非游戏的 HUD 变了，否则固定不变。
    #[serde(default = "ref_size")]
    pub ref_size: [f64; 2],
    /// 抽稀网格单元大小，单位为界面像素。
    #[serde(default = "cell")]
    pub cell: f64,
    /// 徽标尺寸的倍数：徽标、它的数量圆点、悬停命中半径与抽稀网格一起按它缩放。
    /// 缺键时为 1.0，即内置尺寸；读到的值夹在 [`ICON_SCALE_MIN`] 与 [`ICON_SCALE_MAX`] 之间。
    #[serde(default = "icon_scale", deserialize_with = "de_icon_scale")]
    pub icon_scale: f64,
    /// 徽标的不透明度。缺键时为 1.0，即内置的不透明度；读到的值夹在
    /// [`BADGE_ALPHA_MIN`] 与 [`BADGE_ALPHA_MAX`] 之间。
    #[serde(default = "badge_alpha", deserialize_with = "de_badge_alpha")]
    pub badge_alpha: f64,
    /// 画出单元数的上限。
    #[serde(default = "max_markers")]
    pub max_markers: usize,
    /// 是否拉取活动事件排期。
    #[serde(default = "yes")]
    pub use_cn_schedule: bool,
    /// 手工强制的事件名，与排期取并集。
    #[serde(default)]
    pub events: Vec<String>,
    /// `"category/subcategory"` → 开，覆盖种类默认值。
    #[serde(default)]
    pub kinds: BTreeMap<String, bool>,
    /// 最后一次手动调整的种类开关（工具栏与种类选择器），叠在 `kinds` 之上。
    ///
    /// 键与 `kinds` 相同；旧配置缺这个键时为空，即没有任何手动调整。
    #[serde(default)]
    pub session_kinds: BTreeMap<String, bool>,
    #[serde(default = "builtin_presets")]
    pub presets: BTreeMap<String, Preset>,
    #[serde(default)]
    pub hotkeys: Hotkeys,
    #[serde(default)]
    pub event_hud: EventHudConfig,
    #[serde(default = "info")]
    pub log_level: String,
    #[serde(default)]
    pub first_run_done: bool,
}

/// 一个具名预设：它设置的键，留空不动的键为 `None`。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// 该预设留下的种类开关；
    /// 整张开关表会被替换。空表表示「无覆盖」，所有种类回到默认值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<BTreeMap<String, bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_markers: Option<usize>,
    /// 打开范围内的每个种类，而不是逐个点名。
    ///
    /// 「全部打开」不能写成一张固定且始终正确的 `kinds` 表：种类列表属于数据包，
    /// 而数据包可能带着本构建不认识的种类。所以这个开关在应用预设时才对内置种类表解析 ——
    /// 那是 `apply_preset` 唯一有的表 ——
    /// 并且置位期间忽略显式的 `kinds` 字段。
    #[serde(default)]
    pub all_kinds: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hotkeys {
    #[serde(default = "toggle_overlay")]
    pub toggle_overlay: String,
    #[serde(default = "toggle_panel")]
    pub toggle_panel: String,
    #[serde(default = "cycle_preset")]
    pub cycle_preset: String,
    #[serde(default = "toggle_event_hud")]
    pub toggle_event_hud: String,
}

fn toggle_overlay() -> String {
    "F9".to_string()
}

fn toggle_event_hud() -> String {
    "F8".to_string()
}

fn toggle_panel() -> String {
    "F10".to_string()
}

fn cycle_preset() -> String {
    "F11".to_string()
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            toggle_overlay: toggle_overlay(),
            toggle_panel: toggle_panel(),
            cycle_preset: cycle_preset(),
            toggle_event_hud: toggle_event_hud(),
        }
    }
}

/// 工具栏与种类选择器手动设置的种类开关：具名开关叠在配置的开关之上。
/// 键就是 `Config::kinds` 的键，所以手动开关与配置的开关是同一种东西。应用把它们写进
/// [`Config::session_kinds`]，所以它们跨地图与重启保留，直到用户按预设轮换或
/// 「恢复预设」把它们清掉。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionKinds(BTreeMap<String, bool>);

impl SessionKinds {
    /// 由配置里存着的手动开关（[`Config::session_kinds`]）恢复。
    pub fn from_switches(switches: BTreeMap<String, bool>) -> Self {
        Self(switches)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// 开关本身，供 [`Config::kinds_with`] 使用。
    pub fn switches(&self) -> &BTreeMap<String, bool> {
        &self.0
    }

    /// 某一类别下范围内的每个种类开或关。
    pub fn set_category(&mut self, table: &KindTable, category: &str, on: bool) {
        for key in category_keys(table, category) {
            self.0.insert(key, on);
        }
    }

    /// 某一个种类开或关。
    pub fn set_kind(&mut self, table: &KindTable, id: u16, on: bool) {
        if let Some(kind) = table.get(id) {
            self.0.insert(kind_key(kind), on);
        }
    }

    /// 撤销某一个种类的手动开关（回到配置/预设对该种类的判定）。
    pub fn remove_kind(&mut self, table: &KindTable, id: u16) {
        if let Some(kind) = table.get(id) {
            self.0.remove(&kind_key(kind));
        }
    }

    /// 范围内的每个种类打开。
    pub fn set_all(&mut self, table: &KindTable) {
        for id in 0..table.len() {
            if let Some(kind) = table.get(id as u16)
                && KindTable::in_scope(&kind.category)
            {
                self.0.insert(kind_key(kind), true);
            }
        }
    }

    /// 范围内每个种类统一设为 `on`（供顶部「全选 / 全关」一键开关使用）。
    pub fn set_all_state(&mut self, table: &KindTable, on: bool) {
        for id in 0..table.len() {
            if let Some(kind) = table.get(id as u16)
                && KindTable::in_scope(&kind.category)
            {
                self.0.insert(kind_key(kind), on);
            }
        }
    }
}

/// 某一类别下范围内种类的开关键。
fn category_keys(table: &KindTable, category: &str) -> impl Iterator<Item = String> {
    (0..table.len()).filter_map(move |i| {
        let kind = table.get(i as u16)?;
        (kind.category == category && KindTable::in_scope(&kind.category)).then(|| kind_key(kind))
    })
}

/// 一个种类的 `"category/subcategory"`。
fn kind_key(kind: &Kind) -> String {
    format!("{}/{}", kind.category, kind.subcategory)
}

/// `table` 中范围内每个种类的开关键，按种类 id。
fn in_scope_keys(table: &KindTable) -> Vec<(u16, String)> {
    (0..table.len())
        .filter_map(|i| {
            let id = u16::try_from(i).ok()?;
            let kind = table.get(id)?;
            KindTable::in_scope(&kind.category).then(|| (id, kind_key(kind)))
        })
        .collect()
}

/// `精简` 预设保留的种类：升降机、上锁的房间与保险箱（撤离点与暗门有游戏原生醒目标记，不纳入精简）。
const MINIMAL_KINDS: [&str; 3] = [
    "locations/mast_lift",
    "locations/locked_room",
    "containers/security_breach",
];

/// 应用自带的预设。
///
/// `BTreeMap` 按码点给名字排序 —— 全部、精简、默认 —— 轮换就按这个顺序走，所以从默认
/// 配置出发，它按 默认 → 全部 → 精简 → 默认 循环。
fn builtin_presets() -> BTreeMap<String, Preset> {
    let mut presets = BTreeMap::new();
    presets.insert(
        "默认".to_string(),
        Preset {
            kinds: Some(BTreeMap::new()),
            ..Preset::default()
        },
    );
    presets.insert(
        "全部".to_string(),
        Preset {
            all_kinds: true,
            ..Preset::default()
        },
    );
    // 其余每个种类都被点名并关闭：默认打开的内置种类（武器箱、补给站等）不能在
    // 「只要升降机、上锁的房间和保险箱」之后仍然留着。
    let kinds = in_scope_keys(&KindTable::builtin())
        .into_iter()
        .map(|(_, key)| {
            let on = MINIMAL_KINDS.contains(&key.as_str());
            (key, on)
        })
        .collect();
    presets.insert(
        "精简".to_string(),
        Preset {
            kinds: Some(kinds),
            ..Preset::default()
        },
    );
    presets
}

impl Config {
    pub fn default() -> Self {
        Self {
            monitor: one(),
            ref_size: ref_size(),
            cell: cell(),
            icon_scale: icon_scale(),
            badge_alpha: badge_alpha(),
            max_markers: max_markers(),
            use_cn_schedule: yes(),
            events: Vec::new(),
            kinds: BTreeMap::new(),
            session_kinds: BTreeMap::new(),
            presets: builtin_presets(),
            hotkeys: Hotkeys::default(),
            event_hud: EventHudConfig::default(),
            log_level: info(),
            first_run_done: false,
        }
    }

    /// 加载配置；文件不存在时用默认值创建它。
    ///
    /// 父目录也会一并创建：`%APPDATA%\ArcRadar` 是我们的目录，
    /// 全新安装时并没有它。
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| format!("{} is not a valid config: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let config = Self::default();
                config.save(path)?;
                Ok(config)
            }
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    }

    /// 写入配置：先在目标旁写一个临时文件，再改名，这样崩溃或磁盘写满都不会留下
    /// 写了一半的配置文件。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("cannot serialise the config: {e}"))?;
        let tmp = tmp_path(path);
        let written = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            // 改名不能暴露出数据还留在缓冲区里的文件。
            file.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        written.map_err(|e| {
            // 改名失败会留下临时文件；它是我们的，所以删掉。
            let _ = std::fs::remove_file(&tmp);
            format!("cannot write {}: {e}", path.display())
        })
    }

    /// `table` 中每个种类是否打开：配置点名了该种类时用配置的开关，否则用种类默认值。
    /// 下标 = 种类 id；表不认识的名字被忽略。
    pub fn enabled_kinds(&self, table: &KindTable) -> Vec<bool> {
        Self::resolve(table, std::iter::once(&self.kinds)).0
    }

    /// 配置点名了哪些种类，按种类 id：即 `kinds` 设置的那些开关。没被点名的种类仍在
    /// 种类表的默认值上。
    pub fn explicit_kinds(&self, table: &KindTable) -> Vec<bool> {
        Self::resolve(table, std::iter::once(&self.kinds)).1
    }

    /// [`enabled_kinds`](Self::enabled_kinds) 与 [`explicit_kinds`](Self::explicit_kinds)，
    /// 再叠上一层具名开关：`(开, 已点名)`。
    pub fn kinds_with(&self, table: &KindTable, over: &BTreeMap<String, bool>) -> (Vec<bool>, Vec<bool>) {
        Self::resolve(table, [&self.kinds, over].into_iter())
    }

    /// 图标大小的下一档：往大走，最大一档之后回到最小一档。
    pub fn next_icon_scale(&self) -> f64 {
        step(&ICON_SCALE_STEPS, self.icon_scale, true)
    }

    /// 徽标不透明度的下一档：往淡走，最淡一档之后回到最浓一档。
    pub fn next_badge_alpha(&self) -> f64 {
        step(&BADGE_ALPHA_STEPS, self.badge_alpha, false)
    }

    /// 图标大小按 `delta` 档步进（正数往大、负数往小），夹在档位数组两端不循环。
    pub fn adjust_icon_scale(&self, delta: i32) -> f64 {
        step_clamped(&ICON_SCALE_STEPS, self.icon_scale, delta)
    }

    /// 徽标不透明度按 `delta` 档步进（正数更实、负数更透），夹在档位数组两端不循环。
    pub fn adjust_badge_alpha(&self, delta: i32) -> f64 {
        step_clamped(&BADGE_ALPHA_STEPS, self.badge_alpha, delta)
    }

    /// 记下手动调整的种类开关：应用在工具栏或种类选择器改动开关之后调用，随配置一起写出。
    pub fn remember_session_kinds(&mut self, session: &SessionKinds) {
        self.session_kinds = session.switches().clone();
    }

    /// 各层开关按顺序，后者优先：
    /// 哪些种类打开，哪些种类是按名字设置的。
    fn resolve<'a>(
        table: &KindTable,
        layers: impl Iterator<Item = &'a BTreeMap<String, bool>>,
    ) -> (Vec<bool>, Vec<bool>) {
        let mut on = table.defaults();
        let mut named = vec![false; table.len()];
        for kinds in layers {
            for (key, value) in kinds {
                if let Some((category, subcategory)) = key.split_once('/')
                    && let Some(id) = table.id_of(category, subcategory)
                {
                    on[usize::from(id)] = *value;
                    named[usize::from(id)] = true;
                }
            }
        }
        (on, named)
    }

    /// 轮换顺序中的预设名。
    pub fn preset_names(&self) -> Vec<String> {
        self.presets.keys().cloned().collect()
    }

    /// 配置当前所处的预设：第一个应用后会让配置保持原样的预设。手工编辑后若不匹配任何
    /// 预设则为 `None`。
    pub fn current_preset(&self) -> Option<String> {
        self.preset_names()
            .into_iter()
            .find(|name| self.is_preset_in_effect(name, &KindTable::builtin()))
    }

    /// 应用一个预设。没有这个预设且什么都没变时返回 `Ok(false)`。
    ///
    /// 预设只覆盖它设置的键；`None` 字段保留当前值。
    pub fn apply_preset(&mut self, name: &str) -> Result<bool, String> {
        self.apply(name, &KindTable::builtin())
    }

    /// 应用当前生效预设的下一个预设，并返回它的名字。
    ///
    /// 「生效」的是哪个预设是从配置反推出来的：
    /// 第一个应用后会让配置保持原样的预设。这要求每个预设都留下可辨认的状态，
    /// 所以内置的 `默认` 会清空种类开关，而不是什么都不设。
    /// 手工编辑后若不匹配任何预设，轮换从第一个重新开始。
    /// 完全没有预设时什么都不变，名字为空。
    pub fn cycle_preset(&mut self) -> String {
        self.cycle(&KindTable::builtin())
    }

    /// 针对指定种类表的 [`Config::apply_preset`]。
    fn apply(&mut self, name: &str, table: &KindTable) -> Result<bool, String> {
        let Some(preset) = self.presets.get(name).cloned() else {
            return Ok(false);
        };
        if preset.all_kinds {
            self.kinds = in_scope_keys(table)
                .into_iter()
                .map(|(_, key)| (key, true))
                .collect();
        } else if let Some(kinds) = preset.kinds {
            self.kinds = kinds;
        }
        if let Some(events) = preset.events {
            self.events = events;
        }
        if let Some(cell) = preset.cell {
            self.cell = cell;
        }
        if let Some(max_markers) = preset.max_markers {
            self.max_markers = max_markers;
        }
        Ok(true)
    }

    /// 针对指定种类表的 [`Config::cycle_preset`]。
    fn cycle(&mut self, table: &KindTable) -> String {
        let names = self.preset_names();
        if names.is_empty() {
            return String::new();
        }
        let current = names.iter().position(|name| self.is_preset_in_effect(name, table));
        let next = current.map_or(0, |i| (i + 1) % names.len());
        let name = names[next].clone();
        // 名字来自 `self.presets`，所以这里不可能报「未知」。
        let _ = self.apply(&name, table);
        name
    }

    /// 应用该预设后配置是否与现在完全相同。
    fn is_preset_in_effect(&self, name: &str, table: &KindTable) -> bool {
        let mut probe = self.clone();
        probe.apply(name, table) == Ok(true) && probe == *self
    }
}

/// 读到的配置文件文本是否需要重新确认一次风险说明。
///
/// 纯资料模式已经移除，老配置里的 `pure_data` 现在只是一个被忽略的未知键。但
/// `pure_data: true` 记录着用户当初明确选了不截屏，而这个版本没有不截屏的运行方式：
/// 这样的配置必须重新走一次风险说明，用户确认之后才开始截屏。
///
/// 纯函数：只看顶层有没有 `pure_data: true`。不是合法 JSON、或那个键不是布尔值时都算
/// 「不需要」—— 解析不了的文件本来就会让调用方退回默认配置，而默认配置从没看过说明。
pub fn needs_reconfirm(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| value.get("pure_data").and_then(serde_json::Value::as_bool))
        == Some(true)
}

/// `save` 在改名前写出的临时文件。
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arcradar-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn defaults_match_the_documented_values() {
        let c = Config::default();
        assert_eq!(c.monitor, 1);
        assert_eq!(c.ref_size, [1280.0, 720.0]);
        assert_eq!(c.cell, 26.0);
        // 缺这两个键时，画面与它们出现之前逐像素相同。
        assert_eq!(c.icon_scale, 1.0);
        assert_eq!(c.badge_alpha, 1.0);
        assert_eq!(c.max_markers, 700);
        assert!(c.use_cn_schedule);
        assert!(c.events.is_empty());
        assert!(c.kinds.is_empty());
        assert!(c.session_kinds.is_empty());
        assert_eq!(c.log_level, "info");
        assert!(!c.first_run_done);
        assert_eq!(c.hotkeys.toggle_overlay, "F9");
        assert_eq!(c.hotkeys.toggle_panel, "F10");
        assert_eq!(c.hotkeys.cycle_preset, "F11");
        assert_eq!(c.preset_names(), ["全部", "精简", "默认"]);
        assert_eq!(c.presets["默认"].kinds, Some(BTreeMap::new()));
        assert!(c.presets["全部"].all_kinds);
    }

    #[test]
    fn a_partial_file_loads_with_defaults_for_the_rest() {
        let dir = temp_dir("partial");
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"monitor": 2, "cell": 40.0, "hotkeys": {"toggle_panel": "F6"}}"#)
            .expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.monitor, 2);
        assert_eq!(c.cell, 40.0);
        assert_eq!(c.hotkeys.toggle_panel, "F6");
        assert_eq!(c.hotkeys.toggle_overlay, "F9");
        assert_eq!(c.max_markers, 700);
        assert_eq!(c.log_level, "info");
        assert_eq!(c.preset_names(), ["全部", "精简", "默认"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_the_display_keys_loads_the_built_in_look() {
        let dir = temp_dir("display-old");
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"monitor": 2, "cell": 40.0}"#).expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.icon_scale, 1.0);
        assert_eq!(c.badge_alpha, 1.0);
        assert_eq!(c.monitor, 2, "the rest of the file is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_display_keys_are_clamped_to_their_range() {
        let dir = temp_dir("display-clamp");
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"icon_scale": 9.0, "badge_alpha": 0.0}"#,
        )
        .expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.icon_scale, ICON_SCALE_MAX);
        assert_eq!(c.badge_alpha, BADGE_ALPHA_MIN);

        std::fs::write(&path, r#"{"icon_scale": -1.0, "badge_alpha": 7.0}"#).expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.icon_scale, ICON_SCALE_MIN);
        assert_eq!(c.badge_alpha, BADGE_ALPHA_MAX);

        // 范围之内的值原样保留。
        std::fs::write(&path, r#"{"icon_scale": 1.37, "badge_alpha": 0.55}"#).expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.icon_scale, 1.37);
        assert_eq!(c.badge_alpha, 0.55);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_display_settings_round_trip() {
        let dir = temp_dir("display-roundtrip");
        let path = dir.join("config.json");
        let mut c = Config::default();
        c.icon_scale = 1.5;
        c.badge_alpha = 0.4;
        c.save(&path).expect("save");
        assert_eq!(Config::load(&path).expect("load"), c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_hud_config_round_trip_and_clamps() {
        let dir = temp_dir("event-hud-roundtrip");
        let path = dir.join("config.json");
        let mut c = Config::default();
        c.event_hud.position = Some([-1200, 640]);
        c.event_hud.opacity = 0.7;
        c.event_hud.remind_minutes = 12;
        c.event_hud.followed = vec!["Lush Blooms".into(), "Harvester".into()];
        c.save(&path).expect("save");
        assert_eq!(Config::load(&path).expect("load"), c);

        // 超界值在反序列化时收敛到允许范围。
        std::fs::write(&path, r#"{"event_hud":{"position":[10,20],"opacity":0.05,"remind_minutes":0}}"#).unwrap();
        let low = Config::load(&path).unwrap();
        assert_eq!(low.event_hud.position, Some([10, 20]));
        assert_eq!(low.event_hud.opacity, HUD_OPACITY_MIN);
        assert_eq!(low.event_hud.remind_minutes, HUD_REMIND_MINUTES_MIN);

        std::fs::write(&path, r#"{"event_hud":{"opacity":3.0,"remind_minutes":99}}"#).unwrap();
        let high = Config::load(&path).unwrap();
        assert_eq!(high.event_hud.opacity, HUD_OPACITY_MAX);
        assert_eq!(high.event_hud.remind_minutes, HUD_REMIND_MINUTES_MAX);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_config_without_event_hud_gets_defaults() {
        let dir = temp_dir("event-hud-legacy");
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"monitor": 2, "hotkeys": {"toggle_panel": "F6"}}"#).unwrap();
        let c = Config::load(&path).unwrap();
        assert_eq!(c.hotkeys.toggle_event_hud, "F8");
        assert_eq!(c.event_hud, EventHudConfig::default());
        assert_eq!(c.event_hud.position, None);
        assert!((c.event_hud.opacity - 0.85).abs() < 1e-9);
        assert_eq!(c.event_hud.remind_minutes, 5);
        assert!(c.event_hud.followed.is_empty());

        // hotkeys 子对象部分存在时，serde(default) 也补齐 toggle_event_hud。
        std::fs::write(&path, r#"{"hotkeys":{"toggle_overlay":"F9"}}"#).unwrap();
        let partial = Config::load(&path).unwrap();
        assert_eq!(partial.hotkeys.toggle_event_hud, "F8");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_hotkeys_bind_activity_card_without_f7_and_without_conflicts() {
        let hk = Hotkeys::default();
        assert_eq!(hk.toggle_event_hud, "F8");
        let combos = [
            &hk.toggle_event_hud,
            &hk.toggle_overlay,
            &hk.toggle_panel,
            &hk.cycle_preset,
        ];
        let unique: std::collections::HashSet<&&String> = combos.iter().collect();
        assert_eq!(unique.len(), combos.len(), "默认热键不得互相冲突: {hk:?}");
        let json = serde_json::to_string(&hk).expect("serialize hotkeys");
        assert!(!json.contains("toggle_event_hud_lock"), "不再写出解绑的锁热键字段: {json}");
    }

    #[test]
    fn legacy_config_with_removed_hud_fields_and_lock_hotkey_still_loads() {
        let text = r#"{
            "event_hud": {
                "position": [640, 120],
                "opacity": 0.7,
                "remind_minutes": 8,
                "followed": ["Harvester", "Lush Blooms"]
            },
            "hotkeys": {
                "toggle_event_hud": "F8",
                "toggle_event_hud_lock": "F7",
                "toggle_panel": "F10"
            }
        }"#;
        let c: Config = serde_json::from_str(text).expect("旧版配置反序列化必须成功");
        assert_eq!(c.event_hud.remind_minutes, 8);
        assert_eq!(c.event_hud.followed, vec!["Harvester".to_string(), "Lush Blooms".to_string()]);
        assert_eq!(c.event_hud.position, Some([640, 120]));
        assert!((c.event_hud.opacity - 0.7).abs() < 1e-9);
        assert_eq!(c.hotkeys.toggle_event_hud, "F8");
        assert_eq!(c.hotkeys.toggle_panel, "F10");
        assert_eq!(c.hotkeys.toggle_overlay, "F9");
        assert_eq!(c.hotkeys.cycle_preset, "F11");
    }

    #[test]
    fn icon_scale_and_alpha_adjust_clamp_at_both_ends_without_wrapping() {
        let mut c = Config::default();
        c.icon_scale = 1.0;
        assert_eq!(c.adjust_icon_scale(-1), 0.8);
        c.icon_scale = 0.8;
        assert_eq!(c.adjust_icon_scale(-1), 0.6);
        c.icon_scale = 0.6;
        assert_eq!(c.adjust_icon_scale(-1), 0.6, "最小档再减仍是最小档");
        assert_eq!(c.adjust_icon_scale(-10), 0.6);
        assert_eq!(c.adjust_icon_scale(1), 0.8);
        c.icon_scale = 2.0;
        assert_eq!(c.adjust_icon_scale(1), 2.0, "最大档再加仍是最大档");
        assert_eq!(c.adjust_icon_scale(10), 2.0);
        c.icon_scale = 1.1;
        assert_eq!(c.adjust_icon_scale(1), 1.25, "非档位值向上取更大一档");
        c.icon_scale = 1.1;
        assert_eq!(c.adjust_icon_scale(-1), 1.0, "非档位值向下取更小一档");

        c.badge_alpha = 1.0;
        assert_eq!(c.adjust_badge_alpha(1), 1.0, "最实档再加不越过 100%");
        assert_eq!(c.adjust_badge_alpha(-1), 0.8);
        c.badge_alpha = 0.2;
        assert_eq!(c.adjust_badge_alpha(-1), 0.2, "最透档再减仍是 20%");
        assert_eq!(c.adjust_badge_alpha(1), 0.4);
        c.badge_alpha = 0.85;
        assert_eq!(c.adjust_badge_alpha(1), 1.0);
        assert_eq!(c.adjust_badge_alpha(-1), 0.8);
    }

    #[test]
    fn cycling_walks_every_step_and_wraps() {
        let mut c = Config::default();
        // 大小：从默认往大走，走完一圈回到默认。
        let mut scales = Vec::new();
        for _ in 0..ICON_SCALE_STEPS.len() {
            c.icon_scale = c.next_icon_scale();
            scales.push(c.icon_scale);
        }
        assert_eq!(scales, [1.25, 1.5, 2.0, 0.6, 0.8, 1.0]);
        // 不透明度：从默认往淡走，走完一圈回到默认。
        let mut alphas = Vec::new();
        for _ in 0..BADGE_ALPHA_STEPS.len() {
            c.badge_alpha = c.next_badge_alpha();
            alphas.push(c.badge_alpha);
        }
        assert_eq!(alphas, [0.8, 0.6, 0.4, 0.2, 1.0]);

        // 手写的值不在档位上：往大取更大的第一档，往淡取更小的最后一档。
        c.icon_scale = 1.1;
        assert_eq!(c.next_icon_scale(), 1.25);
        c.icon_scale = 0.7;
        assert_eq!(c.next_icon_scale(), 0.8);
        c.badge_alpha = 0.55;
        assert_eq!(c.next_badge_alpha(), 0.4);
        // 已经在最小一档上：再点一次回到最浓的一档。
        c.badge_alpha = BADGE_ALPHA_MIN;
        assert_eq!(c.next_badge_alpha(), 1.0);

        // 每一档都在允许范围之内，且默认那一档就在其中。
        for s in ICON_SCALE_STEPS {
            assert!((ICON_SCALE_MIN..=ICON_SCALE_MAX).contains(&s));
        }
        for s in BADGE_ALPHA_STEPS {
            assert!((BADGE_ALPHA_MIN..=BADGE_ALPHA_MAX).contains(&s));
        }
        assert!(ICON_SCALE_STEPS.contains(&1.0) && BADGE_ALPHA_STEPS.contains(&1.0));
    }

    #[test]
    fn presets_leave_the_display_settings_alone() {
        let mut c = Config::default();
        c.icon_scale = 1.5;
        c.badge_alpha = 0.4;
        for name in ["默认", "全部", "精简"] {
            assert_eq!(c.apply_preset(name), Ok(true));
            assert_eq!((c.icon_scale, c.badge_alpha), (1.5, 0.4), "{name}");
        }
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let dir = temp_dir("unknown");
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"monitor": 3, "map_view": [1, 2, 3, 4], "presets": {"x": {"cell": 9.0, "nope": 1}}, "future": {"a": [1]}}"#,
        )
        .expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.monitor, 3);
        assert_eq!(c.presets["x"].cell, Some(9.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_that_chose_no_capture_needs_reconfirming() {
        // 纯资料模式已移除：老用户当初明确选了不截屏，不能因为这个键被忽略就直接开始截屏。
        assert!(needs_reconfirm(r#"{"pure_data": true, "first_run_done": true}"#));
        // 其余情况都按「说明已经看过」处理。
        assert!(!needs_reconfirm(r#"{"pure_data": false, "first_run_done": true}"#));
        assert!(!needs_reconfirm(r#"{"first_run_done": true}"#));
        // 只认顶层的布尔值。
        assert!(!needs_reconfirm(r#"{"pure_data": "true"}"#));
        assert!(!needs_reconfirm(r#"{"pure_data": 1}"#));
        assert!(!needs_reconfirm(r#"{"presets": {"x": {"pure_data": true}}}"#));
        assert!(!needs_reconfirm("{ not json"));
    }

    #[test]
    fn an_old_pure_data_config_still_loads() {
        // 那个键现在是未知键：文件照常加载，判定单独给。
        let dir = temp_dir("legacy-pure-data");
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{"monitor": 2, "pure_data": true, "first_run_done": true,
                "hotkeys": {"toggle_overlay": "F9", "toggle_pure_data": "Ctrl+Shift+F9"}}"#,
        )
        .expect("write");
        let c = Config::load(&path).expect("load");
        assert_eq!(c.monitor, 2);
        assert!(c.first_run_done);
        assert_eq!(c.hotkeys.toggle_overlay, "F9");
        // 确认之后写回的文件不再带这两个键。
        c.save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read back");
        assert!(!text.contains("pure_data"));
        assert!(!needs_reconfirm(&text));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_parse_failure_is_an_error() {
        let dir = temp_dir("broken");
        let path = dir.join("config.json");
        std::fs::write(&path, "{ not json").expect("write");
        assert!(Config::load(&path).is_err());
        std::fs::write(&path, r#"{"monitor": "two"}"#).expect("write");
        assert!(Config::load(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_is_created_with_the_defaults() {
        let dir = temp_dir("missing");
        let path = dir.join("nested").join("config.json");
        assert!(!path.exists());
        let c = Config::load(&path).expect("load");
        assert_eq!(c, Config::default());
        assert!(path.exists());
        let again = Config::load(&path).expect("reload");
        assert_eq!(again, Config::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("config.json");
        let mut c = Config::default();
        c.monitor = 2;
        c.events = vec!["Cold Snap".into()];
        c.kinds.insert("containers/box".into(), true);
        c.kinds.insert("locations/zipline".into(), false);
        c.first_run_done = true;
        c.presets.insert(
            "mine".into(),
            Preset {
                cell: Some(30.0),
                max_markers: Some(100),
                events: Some(vec!["Night Raid".into()]),
                kinds: Some(BTreeMap::from([("nature/moss".to_string(), true)])),
                all_kinds: false,
            },
        );
        c.save(&path).expect("save");
        assert!(!tmp_path(&path).exists(), "the temporary file is renamed away");
        let back = Config::load(&path).expect("load");
        assert_eq!(back, c);
        // 覆盖已有文件同样可行。
        back.save(&path).expect("save again");
        assert_eq!(Config::load(&path).expect("load"), c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabled_kinds_layers_the_switches_over_the_defaults() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.kinds.insert("containers/box".into(), true);
        c.kinds.insert("containers/security_breach".into(), false);
        // 不指向任何种类的键，以及不是一对的键，都被忽略。
        c.kinds.insert("quests/whatever".into(), true);
        c.kinds.insert("nonsense".into(), true);
        let on = c.enabled_kinds(&table);
        assert_eq!(on.len(), table.len());
        assert!(on[usize::from(table.id_of("containers", "box").expect("box"))]);
        assert!(!on[usize::from(table.id_of("containers", "security_breach").expect("safe"))]);
        assert!(!on[usize::from(table.id_of("locations", "extraction").expect("exit"))]);
        assert_eq!(on.iter().filter(|v| **v).count(), 14 - 1 + 1);
    }

    #[test]
    fn the_default_preset_drops_the_switches_and_touches_nothing_else() {
        let mut c = Config::default();
        c.kinds.insert("containers/box".into(), true);
        c.kinds.insert("containers/security_breach".into(), false);
        c.cell = 31.0;
        c.events = vec!["Cold Snap".into()];
        assert_eq!(c.apply_preset("默认"), Ok(true));
        assert!(c.kinds.is_empty());
        assert_eq!(c.cell, 31.0);
        assert_eq!(c.events, ["Cold Snap"]);
        let table = KindTable::builtin();
        assert_eq!(c.enabled_kinds(&table), table.defaults());

        let before = c.clone();
        assert_eq!(c.apply_preset("nope"), Ok(false));
        assert_eq!(c, before);
    }

    #[test]
    fn the_all_preset_turns_on_every_in_scope_kind() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.cell = 31.0;
        assert_eq!(c.apply("全部", &table), Ok(true));
        let on = c.enabled_kinds(&table);
        assert_eq!(on.len(), table.len());
        assert!(on.iter().all(|v| *v), "every kind is on");
        assert_eq!(c.kinds.len(), table.len());
        // 预设只在它设置了其它键时才覆盖它们。
        assert_eq!(c.cell, 31.0);
    }

    #[test]
    fn the_minimal_preset_keeps_lifts_locked_rooms_and_safes_without_exits() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.kinds.insert("nature/moss".into(), true);
        assert_eq!(c.apply("精简", &table), Ok(true));
        let on = c.enabled_kinds(&table);
        for (category, subcategory) in [
            ("locations", "mast_lift"),
            ("locations", "locked_room"),
            ("containers", "security_breach"),
        ] {
            let id = table.id_of(category, subcategory).expect("kind");
            assert!(on[usize::from(id)], "{category}/{subcategory}");
        }
        // 撤离点与暗门在精简预设里也保持关闭。
        assert!(!on[usize::from(table.id_of("locations", "extraction").expect("extraction"))]);
        assert!(!on[usize::from(table.id_of("locations", "hatch").expect("hatch"))]);
        assert_eq!(on.iter().filter(|v| **v).count(), 3);
        assert!(!on[usize::from(table.id_of("containers", "weapon_case").expect("weapon case"))]);
    }

    #[test]
    fn a_preset_overwrites_only_the_keys_it_sets() {
        let mut c = Config::default();
        c.presets.insert(
            "sparse".into(),
            Preset {
                cell: Some(40.0),
                max_markers: Some(50),
                ..Preset::default()
            },
        );
        c.events = vec!["Cold Snap".into()];
        c.kinds.insert("containers/box".into(), true);
        assert_eq!(c.apply_preset("sparse"), Ok(true));
        assert_eq!(c.cell, 40.0);
        assert_eq!(c.max_markers, 50);
        assert_eq!(c.events, ["Cold Snap"]);
        assert_eq!(c.kinds.get("containers/box"), Some(&true));
    }

    #[test]
    fn session_switches_layer_over_the_configured_ones_and_do_not_change_them() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.kinds.insert("containers/security_breach".into(), false);
        let mut s = SessionKinds::default();
        assert!(s.is_empty());

        s.set_category(&table, "containers", true);
        let (on, named) = c.kinds_with(&table, s.switches());
        for id in 0..table.len() {
            let kind = table.get(id as u16).expect("kind");
            if kind.category == "containers" {
                assert!(on[id] && named[id], "{} is on for this session", kind.subcategory);
            } else {
                assert_eq!(on[id], table.defaults()[id], "{}", kind.subcategory);
                assert!(!named[id], "{}", kind.subcategory);
            }
        }
        assert_eq!(c.kinds["containers/security_breach"], false, "the configuration is untouched");

        // 「默认」把它们丢掉：又回到配置的开关。
        s.clear();
        assert_eq!(c.kinds_with(&table, s.switches()), (c.enabled_kinds(&table), c.explicit_kinds(&table)));

        // 「全部」打开范围内的每个种类。
        s.set_all(&table);
        let (on, _) = c.kinds_with(&table, s.switches());
        assert!(on.iter().all(|v| *v));
    }

    #[test]
    fn a_single_kind_switch_changes_only_that_kind() {
        let table = KindTable::builtin();
        let c = Config::default();
        let mut s = SessionKinds::default();
        let fuel = table.id_of("locations", "fuel-cell").expect("fuel-cell");
        let other = table.id_of("locations", "extraction").expect("extraction");
        let before = c.enabled_kinds(&table)[usize::from(other)];
        s.set_kind(&table, fuel, false);
        let (on, named) = c.kinds_with(&table, s.switches());
        assert!(!on[usize::from(fuel)], "the kind is off for this session");
        assert!(named[usize::from(fuel)], "and named, so the session switch shows");
        assert_eq!(on[usize::from(other)], before, "another kind is untouched");
        assert_eq!(c.kinds_with(&table, s.switches()).0.iter().filter(|v| **v).count(), 13, "the config defaults 14 and turning fuel-cell off leaves 13");
        s.set_kind(&table, fuel, true);
        let (on, _) = c.kinds_with(&table, s.switches());
        assert!(on[usize::from(fuel)]);
    }

    #[test]
    fn a_default_on_category_can_be_turned_completely_off_for_the_session() {
        // 用户的反馈（2026-12-16）：默认打开的类别没法从菜单里关掉。整类别开关补上了
        // 这一点：在 默认 下所有容器都打开 → set_category(false) 之后不留任何容器打开，
        // 且不动配置。
        let table = KindTable::builtin();
        let c = Config::default();
        let defaults = c.enabled_kinds(&table);
        assert!(defaults.iter().any(|v| *v), "the default has some kinds on");
        let mut s = SessionKinds::default();
        s.set_category(&table, "containers", false);
        let (on, _) = c.kinds_with(&table, s.switches());
        for id in 0..table.len() {
            let kind = table.get(id as u16).expect("kind");
            if kind.category == "containers" {
                assert!(!on[id], "{} is off for this session", kind.subcategory);
            } else {
                assert_eq!(on[id], defaults[id], "{} untouched", kind.subcategory);
            }
        }
        // 再打开回来。
        s.set_category(&table, "containers", true);
        let (on, _) = c.kinds_with(&table, s.switches());
        for id in 0..table.len() {
            let kind = table.get(id as u16).expect("kind");
            if kind.category == "containers" {
                assert!(on[id], "{} is on", kind.subcategory);
            }
        }
    }

    #[test]
    fn a_category_switch_covers_exactly_that_category() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        assert_eq!(c.apply_preset("全部"), Ok(true));
        let mut s = SessionKinds::default();
        s.set_category(&table, "nature", false);
        let (on, named) = c.kinds_with(&table, s.switches());
        for id in 0..table.len() {
            let kind = table.get(id as u16).expect("kind");
            assert_eq!(on[id], kind.category != "nature", "{}", kind.subcategory);
        }
        // 会话只点名自然类别的种类，别的都不点。`全部` 预设已经在配置里点名了每个种类，
        // 所以 `named` 对它们全为 true。
        let nature: Vec<String> = (0..table.len())
            .filter_map(|i| table.get(i as u16))
            .filter(|k| k.category == "nature")
            .map(kind_key)
            .collect();
        assert_eq!(s.switches().keys().cloned().collect::<Vec<_>>(), nature);
        assert!(named.iter().all(|v| *v));
    }

    #[test]
    fn the_preset_in_effect_is_named_and_a_hand_edit_has_none() {
        let mut c = Config::default();
        assert_eq!(c.current_preset().as_deref(), Some("默认"));
        assert_eq!(c.cycle_preset(), "全部");
        assert_eq!(c.current_preset().as_deref(), Some("全部"));
        c.kinds.insert("nature/moss".into(), false);
        assert_eq!(c.current_preset(), None);
    }

    #[test]
    fn cycling_walks_the_presets_in_order_and_wraps() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        assert_eq!(c.cycle(&table), "全部");
        assert!(c.enabled_kinds(&table).iter().all(|v| *v));
        assert_eq!(c.cycle(&table), "精简");
        assert_eq!(c.enabled_kinds(&table).iter().filter(|v| **v).count(), 3);
        assert_eq!(c.cycle(&table), "默认");
        assert_eq!(c.enabled_kinds(&table), table.defaults());
        assert_eq!(c.cycle(&table), "全部");
    }

    #[test]
    fn cycling_starts_over_after_a_manual_edit() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        assert_eq!(c.cycle(&table), "全部");
        c.kinds.insert("nature/moss".into(), false);
        assert_eq!(c.cycle(&table), "全部", "no preset matches the edited state, so the first one applies");
        c.presets.clear();
        assert_eq!(c.cycle(&table), "");
    }

    #[test]
    fn a_custom_preset_participates_in_the_cycle() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.presets.insert(
            "冷".into(),
            Preset {
                kinds: Some(BTreeMap::from([("events/snow_pile".to_string(), true)])),
                ..Preset::default()
            },
        );
        let names = c.preset_names();
        // 按码点顺序，而不是名字的插入顺序。
        assert_eq!(names, ["全部", "冷", "精简", "默认"]);
        let snow = usize::from(table.id_of("events", "snow_pile").expect("snow"));
        // 走一轮会按顺序应用每个预设并回到第一个。
        for expected in &names {
            assert_eq!(&c.cycle(&table), expected);
            if expected == "冷" {
                assert!(c.enabled_kinds(&table)[snow], "the custom preset switched the snow piles on");
            }
        }
        assert_eq!(c.cycle(&table), names[0]);
    }

    #[test]
    fn an_old_config_without_the_key_has_no_manual_switches() {
        let dir = temp_dir("session-old");
        let path = dir.join("config.json");
        std::fs::write(&path, r#"{"monitor": 2, "kinds": {"containers/box": true}}"#).expect("write");
        let c = Config::load(&path).expect("load");
        assert!(c.session_kinds.is_empty());
        // 没有手动开关时，生效的开关就是配置自己的开关。
        let table = KindTable::builtin();
        assert_eq!(
            c.kinds_with(&table, SessionKinds::default().switches()),
            (c.enabled_kinds(&table), c.explicit_kinds(&table))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_switches_survive_a_save_and_load() {
        let dir = temp_dir("session-roundtrip");
        let path = dir.join("config.json");
        let table = KindTable::builtin();
        let mut c = Config::default();
        let mut s = SessionKinds::default();
        s.set_category(&table, "containers", false);
        let fuel = table.id_of("locations", "fuel-cell").expect("fuel-cell");
        s.set_kind(&table, fuel, false);
        c.remember_session_kinds(&s);
        // 持久化的就是手动开关本身：整类容器关、燃料电池关。
        assert_eq!(c.session_kinds, *s.switches());
        assert_eq!(c.session_kinds["containers/weapon_case"], false);
        assert_eq!(c.session_kinds["locations/fuel-cell"], false);
        c.save(&path).expect("save");
        let back = Config::load(&path).expect("load");
        assert_eq!(back, c);
        // 恢复出来的手动开关叠在配置之上，与保存前逐个种类相同。
        let restored = SessionKinds::from_switches(back.session_kinds.clone());
        assert_eq!(back.kinds_with(&table, restored.switches()), c.kinds_with(&table, s.switches()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_the_manual_switches_leaves_the_configured_ones() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.kinds.insert("containers/box".into(), true);
        let mut s = SessionKinds::default();
        s.set_category(&table, "containers", false);
        c.remember_session_kinds(&s);
        assert_eq!(c.session_kinds["containers/box"], false);
        // 「恢复预设」与预设轮换都把手动开关清掉，配置自己的开关原样留下。
        s.clear();
        c.remember_session_kinds(&s);
        assert!(c.session_kinds.is_empty());
        assert_eq!(c.kinds["containers/box"], true);
        let restored = SessionKinds::from_switches(c.session_kinds.clone());
        assert_eq!(c.kinds_with(&table, restored.switches()), (c.enabled_kinds(&table), c.explicit_kinds(&table)));
    }
}
