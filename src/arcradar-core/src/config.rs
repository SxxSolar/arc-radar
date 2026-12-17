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
    /// 画出单元数的上限。
    #[serde(default = "max_markers")]
    pub max_markers: usize,
    /// 是否显示批量（数据挖掘）标记。
    #[serde(default = "yes")]
    pub show_datamined: bool,
    /// 是否拉取国服事件排期。
    #[serde(default = "yes")]
    pub use_cn_schedule: bool,
    /// 手工强制的事件名，与排期取并集。
    #[serde(default)]
    pub events: Vec<String>,
    /// `"category/subcategory"` → 开，覆盖种类默认值。
    #[serde(default)]
    pub kinds: BTreeMap<String, bool>,
    #[serde(default = "builtin_presets")]
    pub presets: BTreeMap<String, Preset>,
    #[serde(default)]
    pub hotkeys: Hotkeys,
    /// 纯数据模式：不截屏，不叠加层。
    #[serde(default)]
    pub pure_data: bool,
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
    pub show_datamined: Option<bool>,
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
    #[serde(default = "toggle_pure_data")]
    pub toggle_pure_data: String,
}

fn toggle_overlay() -> String {
    "F9".to_string()
}

fn toggle_panel() -> String {
    "F10".to_string()
}

fn cycle_preset() -> String {
    "F11".to_string()
}

fn toggle_pure_data() -> String {
    "Ctrl+Shift+F9".to_string()
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            toggle_overlay: toggle_overlay(),
            toggle_panel: toggle_panel(),
            cycle_preset: cycle_preset(),
            toggle_pure_data: toggle_pure_data(),
        }
    }
}

/// 工具栏为当前地图会话设置的种类开关：具名开关叠在配置的开关之上，地图关闭时丢弃。
/// 键就是 `Config::kinds` 的键，所以会话开关与配置的开关是同一种东西 —— 只是不会比
/// 这张地图活得更久。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionKinds(BTreeMap<String, bool>);

impl SessionKinds {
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

/// `精简` 预设保留的种类：三个撤离点（优先级 0）、上锁的房间与保险箱。
const MINIMAL_KINDS: [&str; 5] = [
    "locations/extraction",
    "locations/hatch",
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
    // 「只要撤离点、上锁的房间和保险箱」之后仍然留着。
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
            max_markers: max_markers(),
            show_datamined: yes(),
            use_cn_schedule: yes(),
            events: Vec::new(),
            kinds: BTreeMap::new(),
            presets: builtin_presets(),
            hotkeys: Hotkeys::default(),
            pure_data: false,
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
        if let Some(show_datamined) = preset.show_datamined {
            self.show_datamined = show_datamined;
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
        assert_eq!(c.max_markers, 700);
        assert!(c.show_datamined);
        assert!(c.use_cn_schedule);
        assert!(c.events.is_empty());
        assert!(c.kinds.is_empty());
        assert!(!c.pure_data);
        assert_eq!(c.log_level, "info");
        assert!(!c.first_run_done);
        assert_eq!(c.hotkeys.toggle_overlay, "F9");
        assert_eq!(c.hotkeys.toggle_panel, "F10");
        assert_eq!(c.hotkeys.cycle_preset, "F11");
        assert_eq!(c.hotkeys.toggle_pure_data, "Ctrl+Shift+F9");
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
        c.pure_data = true;
        c.first_run_done = true;
        c.presets.insert(
            "mine".into(),
            Preset {
                cell: Some(30.0),
                max_markers: Some(100),
                show_datamined: Some(false),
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
        assert!(on[usize::from(table.id_of("locations", "extraction").expect("exit"))]);
        assert_eq!(on.iter().filter(|v| **v).count(), 15 - 1 + 1);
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
        assert!(c.show_datamined);
    }

    #[test]
    fn the_minimal_preset_keeps_exits_locked_rooms_and_safes() {
        let table = KindTable::builtin();
        let mut c = Config::default();
        c.kinds.insert("nature/moss".into(), true);
        assert_eq!(c.apply("精简", &table), Ok(true));
        let on = c.enabled_kinds(&table);
        for (category, subcategory) in [
            ("locations", "extraction"),
            ("locations", "hatch"),
            ("locations", "mast_lift"),
            ("locations", "locked_room"),
            ("containers", "security_breach"),
        ] {
            let id = table.id_of(category, subcategory).expect("kind");
            assert!(on[usize::from(id)], "{category}/{subcategory}");
        }
        // 「只要」包括那些默认打开的种类。
        assert_eq!(on.iter().filter(|v| **v).count(), 5);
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
        assert_eq!(c.kinds_with(&table, s.switches()).0.iter().filter(|v| **v).count(), 14, "the config still defaults 15 and only one is off here");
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
        assert_eq!(c.enabled_kinds(&table).iter().filter(|v| **v).count(), 5);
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
}
