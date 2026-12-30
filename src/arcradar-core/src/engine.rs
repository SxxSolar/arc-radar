//! 引擎状态机：空闲与已锁定。
//!
//! 锁定是事件驱动的 —— 地图刚打开、跟踪丢失、图层切换 —— 而不是周期性的：一次确认要花
//! 约 100 ms，5 Hz 会吃掉整整一个核。
//!
//! 叠加层会报告它刚画出的矩形，好让引擎把它们排除在拟合之外：叠加层会出现在自己的截屏
//! 里，而它从不从屏幕上隐藏 —— 那样也会让它从反作弊自己的截屏里消失。

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use opencv::core::Mat;
use opencv::imgproc::{INTER_AREA, resize};
use opencv::prelude::*;

use crate::gate::{self, Gate};
use crate::geo::Geo;
use crate::layout::{self, Layout, Rect};
use crate::lock::{self, Match, Reference, Similarity};
use crate::panels::{self, Detector, IconRun, Panels};
use crate::track::{self, Anchor, Track};

/// 探测：长边、特征数、最少内点数。
pub const PROBE_SIZE: i32 = 640;
pub const PROBE_FEATURES: i32 = 1500;
pub const PROBE_INLIERS: i32 = 12;
/// 确认：长边、特征数、最少内点数。
pub const CONFIRM_SIZE: i32 = 1280;
pub const CONFIRM_FEATURES: i32 = 4000;
pub const CONFIRM_INLIERS: i32 = 24;
/// 地图的另一图层要被拿来与已锁定图层比较，其自身拟合所需的最少内点数。
///
/// 不是 [`CONFIRM_INLIERS`]：最广缩放下正确的图层拟合反而更弱。蓝门地下地图在确认尺寸下
/// 测得 17 个内点，而地表那层是 31 个（2026-12-15），所以对手必须按探测的较低门槛放行；
/// 决定两个图层谁对的是外观比较，而不是内点数。
pub const RIVAL_INLIERS: i32 = PROBE_INLIERS;
/// 移动中的地图两次与另一图层比较之间最多间隔多久，秒。
///
/// 一次比较要付出另一图层的一次锚定光流拟合（跟踪路径上，[`track::probe`]）或一次确认分辨率
///的 SIFT 拟合（锁定路径上，那里的特征已经检测好）。静止的地图不比较（它的帧也不定位）；
/// 被拖动的地图每秒付一次比较。切换图层（地图的 E 键）会让地图持续移动几秒，而已锁定图层
/// 不再匹配正是要在这段时间里被发现。
pub const RIVAL_PERIOD_S: f64 = 1.0;
/// 内存中保留的参考图数量。四张就是一张地图两个图层在两种规格下的全部。
pub const POOL_CAPACITY: usize = 4;
/// 叠加层每帧最多可报告的标记包围盒数量。
pub const MAX_SPRITES: usize = 700;
/// 落空的参考图在地图视图变化后要等多久才再次探测，秒。
///
/// 拖过地图边缘会把记住的参考图带出视野；地图拖回来时它又回来了。只要边缘还在屏幕上，
/// 每个变化的帧都重试它，就等于每帧跑一次探测；而四分之一秒足够短，地图回来后半秒内
/// 标记就能重新出现。
pub const REPROBE_GAP_S: f64 = 0.25;
/// 探测命中但锁定未被采纳之后的等待时间：那一次除了探测还多花了一次完整的确认。
pub const REPROBE_GAP_ADOPT_S: f64 = 0.5;
/// 地图视图要停止变化多久，才开始对所有参考图的新一轮扫描，秒。在此之前只重试记住的
/// 那张参考图。
pub const SETTLE_S: f64 = 0.3;

/// 叠加层刚画出的矩形，显示器像素。
#[derive(Clone, Debug, Default)]
pub struct SelfCapture {
    /// 面板与提示框：引擎用它们周围的内容把它们填掉，因为硬边会被当成真实角点跟踪，
    /// 同时把落在里面的点从拟合中去掉。
    pub filled: Vec<Rect>,
    /// 标记包围盒：落在里面的点从拟合中去掉。不填充 —— 700 个矩形要花约 1 ms，
    /// 而标记画在截屏上时实测残差并不变化。
    pub sprites: Vec<Rect>,
}

impl SelfCapture {
    pub fn is_empty(&self) -> bool {
        self.filled.is_empty() && self.sprites.is_empty()
    }
}

/// 引擎对一帧所知道的情况。
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// 地图是打开的（门控成立，或一帧之前成立）。
    pub open: bool,
    /// 地图门控在这一帧上成立。
    ///
    /// `open` 为真而 `gate_hit` 为假，就是地图被判为关闭之前的那一次落空：只在屏幕变化时
    /// 才读帧的调用方，必须把下一帧也读进来，否则第二次落空永远不会到来。
    pub gate_hit: bool,
    /// 已锁定的参考图，按 key 给出。
    ///
    /// 只在当前确实处于锁定状态（存在可用的变换与几何）时为 `Some`；跟丢或图层切换导致
    /// 失去锁定的一帧起立即为 `None`，调用方不得再用旧变换绘制点位。
    pub key: Option<String>,
    /// 与 `key` 对应的锁定参考图图层索引；未锁定时为 `None`。
    ///
    /// 图层索引始终从锁定的参考图 `key` 解析，保证调用方按这一图层筛选点位时绝不会把
    /// 另一层的点位配到当前参考图的变换上。
    pub layer: Option<u32>,
    /// 锁定或上一次跟踪步骤的结果。
    pub match_: Option<Match>,
    /// 在这一帧上量出的面板范围与地图窗口。
    pub panels: Option<Panels>,
    /// 跟踪步骤的结果，如果跑了的话。
    pub track: Option<Track>,
    /// 引擎什么都没做时，说明原因。
    pub note: Option<String>,
    /// 这一帧三个阶段的实际耗时，毫秒：门控、面板检测、锁定或跟踪步骤。只记录，不做断言。
    pub stages: [f64; 3],
    /// 在完成锁定的一帧上：探测、等待参考图、确认、采纳步骤，毫秒。
    pub lock_stages: Option<[f64; 4]>,
    /// 在完成跟踪的一帧上：构建工作图，以及把叠加层自己的面板填进工作图的一份副本，毫秒。
    pub track_prep: [f64; 2],
}

/// 引擎可能锁定的一张参考图。
pub struct Candidate {
    pub key: String,
    pub map: String,
    pub layer: u32,
    pub reference: Reference,
    /// 含有图像的参考图像素范围；落在它之外的角点不跟踪。
    pub pic: Rect,
    /// 参考图实际非黑内容的外接框（剔除四周纯黑边与孤立星点）；外观采样与覆盖率按它计算。
    pub content: Rect,
    /// 计算特征所用的图像。文件格式由数据层负责。
    pub gray: Mat,
    /// 世界坐标 ↔ 参考图坐标的几何关系。
    pub geo: Geo,
    /// 资源包预计算的跟踪角点（`.corner`）。为空表示「运行检测器」：测试或没有该文件的
    /// 旧资源包就是这种情况。
    pub corners: Vec<(f32, f32)>,
}

/// 引擎不加载参考图就需要知道的关于它的信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefInfo {
    pub map: String,
    pub layer: u32,
}

/// 参考图的来源。数据层在资源包之上实现它。
pub trait RefSource: Send + Sync {
    /// 该来源能提供的全部 key。
    fn keys(&self) -> Vec<String>;
    /// 某个 key 的地图、图层与缩略图直方图；key 未知时返回 `None`。
    fn info(&self, key: &str) -> Option<RefInfo>;
    /// 加载一张参考图。
    fn load(&self, key: &str) -> Result<Candidate, String>;
    /// 一张参考图的特征，不含其图像。
    ///
    /// 锁定用它们来探测：一次探测落空绝不该付出解码图像和提取跟踪角点的代价。默认实现
    /// 走 `load`，正确但慢；把特征单独存放的来源可以覆盖它。
    fn features(&self, key: &str) -> Result<Reference, String> {
        Ok(self.load(key)?.reference)
    }
}

/// 一组固定的候选，供测试以及对夹具目录运行 `--analyze` 使用。
pub struct InMemory {
    pub candidates: Vec<Candidate>,
}

impl RefSource for InMemory {
    fn keys(&self) -> Vec<String> {
        self.candidates.iter().map(|c| c.key.clone()).collect()
    }

    fn info(&self, key: &str) -> Option<RefInfo> {
        self.candidates
            .iter()
            .find(|c| c.key == key)
            .map(|c| RefInfo {
                map: c.map.clone(),
                layer: c.layer,
            })
    }

    fn load(&self, key: &str) -> Result<Candidate, String> {
        let c = self
            .candidates
            .iter()
            .find(|c| c.key == key)
            .ok_or_else(|| format!("unknown reference {key}"))?;
        Ok(Candidate {
            key: c.key.clone(),
            map: c.map.clone(),
            layer: c.layer,
            reference: Reference {
                keypoints: c.reference.keypoints.clone(),
                descriptors: c.reference.descriptors.clone(),
            },
            pic: c.pic,
            content: c.content,
            gray: c.gray.clone(),
            geo: c.geo,
            corners: c.corners.clone(),
        })
    }
}

/// 一张已加载的参考图，连同它的跟踪角点。
pub struct Loaded {
    pub candidate: Candidate,
    pub anchor: Option<Anchor>,
}

/// 池中的一张参考图。不管有多少调用方要它，都只加载一次：锁定的同步加载与同一个 key 的
/// 后台预热共用一次加载，后到的调用方等前一个，而不是把图像再解码一遍。
struct Slot {
    key: String,
    cell: OnceLock<Result<Arc<Loaded>, String>>,
}

impl Slot {
    fn new(key: &str) -> Arc<Self> {
        Arc::new(Self {
            key: key.to_string(),
            cell: OnceLock::new(),
        })
    }

    /// 参考图，首次使用时加载。
    fn get(&self, source: &dyn RefSource) -> Result<Arc<Loaded>, String> {
        let result = self.cell.get_or_init(|| {
            let candidate = source.load(&self.key)?;
            let anchor = if candidate.corners.is_empty() {
                Anchor::new(&candidate.gray, candidate.pic).ok()
            } else {
                Some(Anchor::from_corners(
                    &candidate.gray,
                    candidate.pic,
                    &candidate.corners,
                ))
            };
            Ok(Arc::new(Loaded { candidate, anchor }))
        });
        match result {
            Ok(loaded) => Ok(loaded.clone()),
            Err(e) => Err(e.clone()),
        }
    }
}

/// 已加载的参考图，最近使用的排在最后。
#[derive(Default)]
struct Pool {
    entries: Vec<Arc<Slot>>,
}

impl Pool {
    /// 某个 key 的槽位；池里没有它时创建并标为最近使用。槽位加载之前会先释放池的锁。
    fn slot(&mut self, key: &str) -> Arc<Slot> {
        if let Some(i) = self.entries.iter().position(|e| e.key == key) {
            let e = self.entries.remove(i);
            self.entries.push(e.clone());
            return e;
        }
        let slot = Slot::new(key);
        self.entries.push(slot.clone());
        // 超出容量：丢掉最旧、已加载完成且没有别人持有的那张参考图。还在加载或仍在使用
        // 的会留下，所以池会短暂变大，而不是从调用方手底下抽走一张图。
        while self.entries.len() > POOL_CAPACITY {
            let Some(i) = self
                .entries
                .iter()
                .position(|e| e.cell.get().is_some() && Arc::strong_count(e) == 1)
            else {
                break;
            };
            self.entries.remove(i);
        }
        slot
    }

    /// 忘掉加载失败的槽位，好让下一个调用方重新尝试。
    fn remove(&mut self, slot: &Arc<Slot>) {
        self.entries.retain(|e| !Arc::ptr_eq(e, slot));
    }
}

/// 槽位中的参考图，首次使用时加载。失败的加载不缓存：槽位会离开池，所以下一个调用方
/// 会再试一次。
fn load_slot(
    source: &dyn RefSource,
    pool: &Mutex<Pool>,
    slot: &Arc<Slot>,
) -> Result<Arc<Loaded>, String> {
    let result = slot.get(source);
    if result.is_err() {
        if let Ok(mut p) = pool.lock() {
            p.remove(slot);
        }
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Locked,
}

/// 地图打开而尚未锁定任何东西时，引擎在做什么。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Search {
    /// 探测还没试过的参考图，每帧一张。
    Sweeping,
    /// 所有参考图都落空，且地图视图自上次探测以来没有变化。短期跳过重复探测，
    /// 超过 [`STILL_VIEW_RESCAN_PERIOD_S`] 仍未锁定时清空已试列表重扫一次。
    Waiting,
    /// 所有参考图都落空，随后地图视图变了。只重试记住的那张参考图，而且只在视图变化时
    /// 重试；视图停止变化满 [`SETTLE_S`] 后开始新一轮扫描。
    Settling { since: f64 },
}

/// 引擎。
pub struct Engine {
    source: Arc<dyn RefSource>,
    pool: Arc<Mutex<Pool>>,
    detector: Detector,
    state: State,
    gate: Gate,
    /// 上一帧的尺寸，用来在尺寸变化时重建布局。
    size: Option<(i32, i32)>,
    layout: Option<Layout>,
    /// 当前持有有效锁定的参考图 key：只在 `state == State::Locked` 且 `transform` 非空时非空。
    /// 跟丢或重置时立即清空，与仅用于探测排序的 `last_key` 分开。
    locked_key: Option<String>,
    /// 上次匹配的参考图，下次最先尝试（搜索顺序记忆，不代表当前已锁定）。
    last_key: Option<String>,
    /// 小尺度稀疏参考图的预缩小特征缓存（`rs`、对应参考图特征），避免每帧重复缩放与 SIFT。
    compact_refs: std::collections::HashMap<String, Vec<(f64, lock::Reference)>>,
    /// 锁定被采纳的那张参考图的世界几何。随锁定一起保存，而不是回头从池里读：池只保留
    /// [`POOL_CAPACITY`] 张参考图，而加载资源包每个 key 的预热线程（分析入口）可能在锁定
    /// 仍然成立时把已锁定的那张挤掉 —— 在离线航天港那一帧上跑 `--analyze`，三次里有两次
    /// 丢了几何（2026-12-15）。只在锁定期间有效。
    locked_geo: Option<Geo>,
    /// 自地图打开或跟踪丢失以来没有匹配的 key。
    tried: Vec<String>,
    /// 两次探测之间搜索在做什么。
    search: Search,
    /// 上一次探测的已加掩膜探测图：与它相同的地图视图已经探测过。
    last_probe: Option<Mat>,
    /// 上一次探测运行的时间，按调用方的时钟。
    last_probe_at: f64,
    /// 落空的参考图在视图变化后要等多久才再次探测。
    reprobe_gap: f64,
    /// 当前变换，参考图像素到屏幕像素。
    transform: Option<Similarity>,
    /// 静止检查所比较的工作图：当前变换所依据的那一帧，或它之后的那一帧。不是上一帧：
    /// 每帧爬行不到静止阈值的地图，必须在距离累计起来时被抓住。
    last_work: Option<Mat>,
    /// 已锁定参考图上通过上一次跟踪校验的角点。
    track_memory: track::Memory,
    /// 上一帧是否定位了地图或完成了锁定：叠加层已用那个变换重绘了标记，所以下一帧必须
    /// 与那次重绘区分开。
    after_located: bool,
    /// 本次锁定已完成的跟踪定位步数（锁定采纳步记为第 1 步）：前 [`INITIAL_REFINE_LOCK_STEPS`]
    /// 步内对静止帧再做局部光流精化，让初锁变换尽快收敛到像素级贴合，而不必等后续帧慢慢逼近。
    lock_steps: u8,
    /// 上一次与地图另一图层比较的时间，按调用方的时钟。
    last_rival_at: f64,
    /// 跟踪路径上另一图层上一次拟合出的变换（参考图像素 → 地图视图相对屏幕像素）。下一次
    /// 比较从它出发，而不是从已锁定图层的变换重新开始。
    rival_transform: Option<Similarity>,
}

impl Engine {
    pub fn new(source: Arc<dyn RefSource>) -> Self {
        Self {
            source,
            pool: Arc::new(Mutex::new(Pool::default())),
            detector: Detector::new(),
            state: State::Idle,
            gate: Gate::new(),
            size: None,
            layout: None,
            locked_key: None,
            last_key: None,
            compact_refs: std::collections::HashMap::new(),
            locked_geo: None,
            tried: Vec::new(),
            search: Search::Sweeping,
            last_probe: None,
            last_probe_at: f64::NEG_INFINITY,
            reprobe_gap: REPROBE_GAP_S,
            transform: None,
            last_work: None,
            track_memory: track::Memory::new(),
            after_located: false,
            lock_steps: 0,
            last_rival_at: f64::NEG_INFINITY,
            rival_transform: None,
        }
    }

    /// 基于一组固定候选的引擎。
    pub fn with_candidates(candidates: Vec<Candidate>) -> Self {
        Self::new(Arc::new(InMemory { candidates }))
    }

    /// 是否已锁定某张参考图，即地图已打开并被认出。
    pub fn is_locked(&self) -> bool {
        self.state == State::Locked
    }

    /// 桌面没有变化时引擎是否仍需要帧。
    ///
    /// 只有在一轮完成的扫描正在等待地图视图变化时才为假：屏幕上这个视图上所有参考图都已
    /// 落空，再探测一次还会落空。
    pub fn wants_frame(&self) -> bool {
        self.state == State::Locked || self.search != Search::Waiting
    }

    /// 最先尝试的参考图，从上一次运行恢复。未知 key 会在探测顺序里被丢掉。
    pub fn set_last_key(&mut self, key: Option<String>) {
        self.last_key = key;
    }

    /// 同样的测量确实命中了。其余一概不知：没有读任何帧。
    pub fn gate_hit(&mut self) {
        self.gate.update(true);
    }

    pub fn layout(&self) -> Option<Layout> {
        self.layout
    }

    /// 已锁定参考图的 key。
    ///
    /// 只在引擎确实持有有效锁定（`state == Locked` 且 `transform` 与 `locked_geo` 都在）时
    /// 返回 `Some`。跟丢、图层失配或回到未锁定探测态时立即返回 `None`，调用方不能再用
    /// 上一张参考图的 key 或变换去投影点位。
    pub fn key(&self) -> Option<&str> {
        if self.state == State::Locked && self.transform.is_some() && self.locked_geo.is_some() {
            self.locked_key.as_deref()
        } else {
            None
        }
    }

    /// 当前锁定参考图的图层索引；未锁定时为 `None`。
    ///
    /// 点位筛选必须传入这个图层索引（它与 `key()` 属于同一张锁定参考图），绝不能用
    /// 外部猜测或旧面板的图层索引去配 `transform()`。
    pub fn layer(&self) -> Option<u32> {
        self.key()
            .and_then(|k| self.source.info(k))
            .map(|i| i.layer)
    }

    /// 已锁定参考图的世界几何，用于投影标记。
    pub fn geo(&self) -> Option<Geo> {
        if self.state == State::Locked && self.transform.is_some() {
            self.locked_geo
        } else {
            None
        }
    }

    /// 当前变换，参考图像素到屏幕像素。未锁定或锁定失效时为 `None`。
    pub fn transform(&self) -> Option<Similarity> {
        if self.state == State::Locked {
            self.transform
        } else {
            None
        }
    }

    /// 清空当前持有的锁定字段，不改动未锁定搜索的轮次进度（`tried` / `search`）。
    fn drop_lock_fields(&mut self) {
        self.state = State::Idle;
        self.locked_key = None;
        self.locked_geo = None;
        self.transform = None;
        self.last_work = None;
        self.track_memory.clear();
        self.after_located = false;
        self.lock_steps = 0;
        self.forget_rival();
    }

    /// 立即放弃当前锁定：清空锁定字段并重新开始一轮参考图搜索。
    /// `last_key` 保留为探测顺序的优先提示，但不再对调用方暴露为已锁定。
    fn clear_lock(&mut self) {
        self.drop_lock_fields();
        self.reset_search();
    }

    /// 在后台线程上加载参考图及其跟踪角点，这样第一次锁定其中某张时不必付出解码图像和
    /// 提取角点的代价。失败是静默的：引擎会按需同步加载。
    ///
    /// 返回句柄，是为了让需要参考图就绪的调用方 —— 基准测试 —— 可以等它；不需要的调用方
    /// 直接丢弃它，线程随之脱离。
    ///
    /// 如果锁定在这个线程加载某个 key 时请求它，会等待那次加载并共享其结果。
    pub fn prewarm(&self, keys: &[String]) -> std::thread::JoinHandle<()> {
        let source = self.source.clone();
        let pool = self.pool.clone();
        let keys = keys.to_vec();
        std::thread::spawn(move || {
            for key in keys {
                let Ok(slot) = pool.lock().map(|mut p| p.slot(&key)) else {
                    return;
                };
                if slot.cell.get().is_none() {
                    let _ = load_slot(source.as_ref(), &pool, &slot);
                }
            }
        })
    }

    /// 已加载的参考图，池里没有时加载它。
    fn acquire(&self, key: &str) -> Result<Arc<Loaded>, String> {
        let slot = self
            .pool
            .lock()
            .map_err(|_| "the reference pool lock is poisoned".to_string())?
            .slot(key);
        load_slot(self.source.as_ref(), &self.pool, &slot)
    }

    /// 处理一帧截屏。
    ///
    /// `now` 是任意单调时钟上的秒数。`own` 带着叠加层刚画出的矩形。
    pub fn step(&mut self, frame: &Mat, now: f64, own: &SelfCapture) -> opencv::Result<Frame> {
        let (w, h) = (frame.cols(), frame.rows());
        if self.size != Some((w, h)) {
            // 分辨率或显示器变了：重建布局并回到空闲。
            self.reset_all();
            self.size = Some((w, h));
        }
        let t0 = Instant::now();
        let mut stages = [0.0f64; 3];

        // 布局就是地图门控命中的那个候选。图标列对每个候选只扫描一次，并与面板检测共用。
        let mut hit: Option<(Layout, Vec<IconRun>)> = None;
        let mut missed = String::new();
        for lay in layout::candidates(w, h) {
            let runs = panels::icon_runs(frame, (0, 0), &lay, h)?;
            let ev = gate::evidence_with_rows(frame, (0, 0), &lay, &runs)?;
            if ev.open() {
                hit = Some((lay, runs));
                break;
            }
            // 地图打开时落空很少见，而它量到的东西正是把它与真正关闭区分开的依据：
            // 标题栏的亮区面积与暗色占比，以及行数。
            if !missed.is_empty() {
                missed.push_str("; ");
            }
            missed.push_str(&format!(
                "{:?} title {:.0} dark {:.2} rows {}",
                lay.mode, ev.title_area, ev.title_dark, ev.rows
            ));
        }
        let Some((lay, runs)) = hit else {
            let mut out = self.closed(&format!("map gate closed: {missed}"))?;
            out.stages[0] = ms(t0);
            return Ok(out);
        };
        self.layout = Some(lay);
        self.gate.update(true);
        stages[0] = ms(t0);

        // 检测器按自己的节奏重新测量地图窗口（第一帧，然后每 `panels::WINDOW_PERIOD_S`），
        // 所以拖动时不必付整帧扫描的代价。
        let t1 = Instant::now();
        let panels = self.detector.detect_with_rows(
            frame,
            (0, 0),
            &lay,
            &runs,
            now,
            panels::Own {
                filled: &own.filled,
                sprites: &own.sprites,
            },
        )?;
        stages[1] = ms(t1);
        let mut masks = panels.masks(lay.scale);
        masks.extend(own.sprites.iter().take(MAX_SPRITES).copied());
        let map_view = lay.map_view();

        let mut out = Frame {
            open: true,
            gate_hit: true,
            panels: Some(panels),
            ..Frame::default()
        };

        let t2 = Instant::now();
        match self.state {
            State::Idle => {
                self.drop_lock_fields();
                self.try_lock(
                    frame,
                    &lay,
                    &map_view,
                    &panels.window,
                    &masks,
                    now,
                    own,
                    &mut out,
                )?;
            }
            State::Locked => {
                self.track(frame, &map_view, &masks, own, now, &mut out)?;
            }
        }
        // 输出自洽铁律：任何可绘制的状态（`key` 非空或 `transform` 非空）都必须来自同一个
        // 有效锁定，且图层索引只从锁定参考图 `key` 解析。绝不允许 `key == None` 还留着
        // 可投影的旧 `transform` / `match_`，也不允许锁定 key 的图层与 `layer` 不一致。
        if self.state != State::Locked {
            self.drop_lock_fields();
        }
        if self.state == State::Locked {
            let lk = self
                .locked_key
                .clone()
                .filter(|_| self.locked_geo.is_some() && self.transform.is_some());
            match lk {
                Some(k) => {
                    let layer = self.source.info(&k).map(|i| i.layer);
                    self.last_key = Some(k.clone());
                    out.key = Some(k);
                    out.layer = layer;
                    if out.match_.is_none() {
                        if let Some(t) = self.transform {
                            out.match_ = Some(Match {
                                transform: t,
                                inliers: 0,
                            });
                        }
                    }
                }
                None => {
                    self.clear_lock();
                    out.key = None;
                    out.layer = None;
                    out.match_ = None;
                    out.track = None;
                }
            }
        } else {
            out.key = None;
            out.layer = None;
            out.match_ = None;
        }
        stages[2] = ms(t2);

        out.stages = stages;
        Ok(out)
    }

    fn closed(&mut self, note: &str) -> opencv::Result<Frame> {
        let open = self.gate.update(false);
        let out = Frame {
            open,
            gate_hit: false,
            note: Some(note.to_string()),
            ..Frame::default()
        };
        if !open {
            self.clear_lock();
        }
        Ok(out)
    }

    fn reset_all(&mut self) {
        self.clear_lock();
        self.gate.reset();
        self.layout = None;
        self.compact_refs.clear();
    }

    /// 忘掉另一图层上一次拟合出的变换：已锁定图层换了或丢了之后，它不再对应任何东西，下一次
    /// 比较必须从已锁定图层当前的变换重新开始。
    fn forget_rival(&mut self) {
        self.rival_transform = None;
    }

    /// 忘掉搜索已经探测过什么：下次地图打开或跟踪丢失时重新开始一轮扫描。
    fn reset_search(&mut self) {
        self.tried.clear();
        self.search = Search::Sweeping;
        self.last_probe = None;
        self.reprobe_gap = REPROBE_GAP_S;
    }

    /// 一张参考图在刚探测过的视图上没有匹配。在地图视图变化且重探测间隔过去之前，
    /// 不会再探测它。
    fn missed(&mut self, key: &str, hit: bool) {
        if !self.tried.iter().any(|k| k == key) {
            self.tried.push(key.to_string());
        }
        // 探测命中但未能采纳的一次要付一次完整的确认，所以等得更久。
        self.reprobe_gap = if hit {
            REPROBE_GAP_ADOPT_S
        } else {
            REPROBE_GAP_S
        };
    }

    /// 每个节拍按排序顺序探测一次，然后确认并过采纳关。
    fn try_lock(
        &mut self,
        frame: &Mat,
        lay: &Layout,
        map_view: &Rect,
        window: &Rect,
        masks: &[Rect],
        now: f64,
        own: &SelfCapture,
        out: &mut Frame,
    ) -> opencv::Result<()> {
        let order = self.order();
        let Some(first) = order.first().cloned() else {
            out.note = Some("no reference matched".into());
            return Ok(());
        };
        // 探测图同时也能分辨一个地图视图自上次探测以来是否变过：对同一个视图再探测一次
        // 只会再次落空。
        let (probe, probe_scale) = working(frame, map_view, PROBE_SIZE)?;
        let mut probe_masked = probe;
        let probe_masks = to_work(masks, map_view, probe_scale);
        panels::zero(&mut probe_masked, &probe_masks)?;
        let changed = self
            .last_probe
            .as_ref()
            .is_some_and(|last| !track::unchanged(&probe_masked, last));
        let due = now - self.last_probe_at >= self.reprobe_gap;
        let key = match self.search {
            Search::Sweeping => {
                if changed && due && self.tried.contains(&first) {
                    // 记住的那张参考图在一个此后已经变过的视图上落空了。它最可能再次匹配 ——
                    // 地图被拖走又拖了回来 —— 所以在完全没试过的参考图之前先重试它。
                    first
                } else if let Some(k) = order.iter().find(|k| !self.tried.contains(k)) {
                    k.clone()
                } else {
                    self.search = if changed {
                        Search::Settling { since: now }
                    } else {
                        Search::Waiting
                    };
                    out.note = Some("no reference matched".into());
                    return Ok(());
                }
            }
            Search::Waiting => {
                if !changed {
                    // 静止视图也不能永久不再扫：偶发采样/光照/缩放收敛末帧曾让整轮误拒时，周期性清空重扫。
                    if now - self.last_probe_at >= STILL_VIEW_RESCAN_PERIOD_S {
                        self.tried.clear();
                        self.search = Search::Sweeping;
                        first
                    } else {
                        out.note = Some("no reference matched, map view unchanged".into());
                        return Ok(());
                    }
                } else {
                    self.search = Search::Settling { since: now };
                    if !due {
                        out.note = Some("map view changed, re-probe pending".into());
                        return Ok(());
                    }
                    first
                }
            }
            Search::Settling { since } => {
                if changed {
                    self.search = Search::Settling { since: now };
                    if !due {
                        out.note = Some("map view changed, re-probe pending".into());
                        return Ok(());
                    }
                    first
                } else if now - since >= SETTLE_S {
                    // 视图变了又停下，而记住的那张参考图不匹配它：显示的可能是另一图层或
                    // 另一张地图。重新开始。
                    self.tried.clear();
                    self.search = Search::Sweeping;
                    first
                } else {
                    out.note = Some("map view settled, sweep pending".into());
                    return Ok(());
                }
            }
        };
        self.last_probe = Some(probe_masked.clone());
        self.last_probe_at = now;

        // 探测：低分辨率、少量特征，只用参考图的特征。在还在寻找正确地图时，落空是常态，
        // 所以探测命中之前不加载任何别的东西。
        let _all_cores = PoolGuard::all_cores();
        let reference = match self.source.features(&key) {
            Ok(r) => r,
            Err(e) => {
                self.missed(&key, false);
                out.note = Some(e);
                return Ok(());
            }
        };
        let t_probe = Instant::now();
        let mut hit = lock::match_frame(
            &probe_masked,
            probe_scale,
            &reference,
            PROBE_INLIERS,
            PROBE_FEATURES,
        )?;
        // 在 640 px 下落空还不算落空。最广缩放下缩小后剩下的关键点太少，不足以匹配 ——
        // 蓝门地下视图在 640 px 下只有 68 个（2026-12-15）—— 而同一帧在确认尺寸下仍能拟合
        // 出正确的图层（17 个内点）。因此 `whole` 参考图在放弃该 key 之前会在确认尺寸下
        // 重试一次，那里的命中即当作确认（同一幅图、同一批特征、同一个阈值）。`detail`
        // 参考图保持便宜的探测：它们从不需要这次重试，所以一轮扫描对每个 `whole` 参考图
        // 付一次确认尺寸的探测，而不是二十次。
        //
        // 那幅确认尺寸图像的 SIFT 特征会被保留：下面的确认与另一图层的拟合都要匹配同一幅
        // 图，而为它们各自再检测一次特征，在 1280 px 下每次要花 80–150 ms（2026-12-15）。
        let mut deep = false;
        let mut confirm_features: Option<lock::FrameFeatures> = None;
        if hit.is_none()
            && matches!(
                key.rsplit_once('_').map(|(_, spec)| spec),
                Some("whole") | Some("full")
            )
        {
            let (w, s) = working(frame, map_view, CONFIRM_SIZE)?;
            let mut m = w.clone();
            let wm = to_work(masks, map_view, s);
            panels::zero(&mut m, &wm)?;
            let ff = lock::FrameFeatures::detect(&m, CONFIRM_FEATURES)?;
            hit = ff.match_reference(s, &reference, PROBE_INLIERS)?;
            deep = hit.is_some();
            confirm_features = Some(ff);
        }
        let mut lock_stages = [ms(t_probe), 0.0, 0.0, 0.0];
        // 特征稀疏、非黑内容只占整图一小块的 `whole` 参考图（如蓝门地下缩到最小后矿洞只占
        // 约 190×220 屏幕像素、尺度约 0.27）：原图特征尺度远大于屏幕缩略图上的特征，普通
        // SIFT 在 640 / 1280 px 下只有零星假内点。对这类参考图再用两组预缩小特征在更大的
        // 探测工作图上匹配，只有两组尺度的相似变换互相印证（尺度差 ≤ 4%，平移差 ≤ 25 px）
        // 才当作一次探测命中，随后仍必须过光流跟踪、尺度与对手图层校验。
        let mut compact_hit: Option<Match> = None;
        if hit.is_none()
            && matches!(
                key.rsplit_once('_').map(|(_, spec)| spec),
                Some("whole") | Some("full")
            )
            && reference.keypoints.len() < SPARSE_REF_MAX_KEYPOINTS
        {
            compact_hit = self.compact_probe(frame, map_view, masks, &key)?;
        }
        if hit.is_none() && compact_hit.is_none() {
            self.missed(&key, false);
            out.note = Some(format!("probe miss: {key}"));
            return Ok(());
        }

        // 从这里开始需要图像及其跟踪角点。
        let t_load = Instant::now();
        let loaded = match self.acquire(&key) {
            Ok(l) => l,
            Err(e) => {
                self.missed(&key, true);
                out.note = Some(e);
                return Ok(());
            }
        };
        let candidate = &loaded.candidate;
        lock_stages[1] = ms(t_load);

        // 在全分辨率下确认，然后过采纳关：这个变换必须撑过一次锚定光流步骤，也就是跟踪
        // 每一帧所用的同一个检验。
        let t_confirm = Instant::now();
        let (work, scale) = working(frame, map_view, CONFIRM_SIZE)?;
        let mut masked = work.clone();
        let work_masks = to_work(masks, map_view, scale);
        panels::zero(&mut masked, &work_masks)?;
        // 上面的深度重试已经检测出了正是这批特征（同一幅图、同一个缩放）；确认和另一图层的
        // 拟合都需要它们。小尺度稀疏参考图探测已在更高分辨率工作图上确认过变换，此处复用
        // 已检测的确认特征用于对手图层校验。
        let confirm_features = match confirm_features {
            Some(ff) => ff,
            None => lock::FrameFeatures::detect(&masked, CONFIRM_FEATURES)?,
        };
        let m = if let Some(ch) = compact_hit {
            ch
        } else {
            match hit {
                Some(h) if deep => h,
                _ => match confirm_features.match_reference(
                    scale,
                    &candidate.reference,
                    CONFIRM_INLIERS,
                )? {
                    Some(m) => m,
                    None => {
                        self.missed(&key, true);
                        out.note = Some(format!("probe hit not confirmed: {key}"));
                        return Ok(());
                    }
                },
            }
        };
        lock_stages[2] = ms(t_confirm);
        let screen = Similarity {
            scale: m.transform.scale,
            tx: m.transform.tx + map_view.x0 as f64,
            ty: m.transform.ty + map_view.y0 as f64,
        };
        let rel = Similarity {
            scale: screen.scale,
            tx: screen.tx - map_view.x0 as f64,
            ty: screen.ty - map_view.y0 as f64,
        };
        let Some(anchor) = loaded.anchor.as_ref() else {
            self.missed(&key, true);
            out.note = Some(format!("no tracking corners for {key}"));
            return Ok(());
        };
        let t_adopt = Instant::now();
        let mut memory = track::Memory::new();
        let adopted = track::step(anchor, &work, scale, &work_masks, rel, None, &mut memory)?;
        lock_stages[3] = ms(t_adopt);
        out.lock_stages = Some(lock_stages);
        let Some(t) = adopted
            .filter(|t| t.inliers >= track::MIN_INLIERS && t.residual <= track::MAX_RESIDUAL)
        else {
            self.missed(&key, true);
            out.note = Some(format!("lock not adopted: {key}"));
            return Ok(());
        };
        // 这一帧显示的是哪个图层？探测和确认拟合的都是建筑轮廓的特征，而一张地图的每个
        // 图层都共用这个轮廓，采纳步骤的光流也一样：在记录下来的图层切换中，显示另一图层的
        // 帧有 700 帧里的 43 帧被锁定在这张参考图上。绝对的外观度量也分不开 —— 另一图层
        // 同样能通过（蓝门地下最广视图，锁定在地表参考图上：不匹配度 0.34、相关系数 0.39，
        // 而上限是 0.54 和 0.325；2026-12-15）。所以同一张地图的另一图层也按它自己的条件
        // 拟合一次，哪一方的参考图纹理块相关性更好，显示的就是哪个图层。
        let mut own_masks = work_masks.clone();
        own_masks.extend(to_work(&own.filled, map_view, scale));
        own_masks.extend(to_work(&own.sprites, map_view, scale));
        let seen = track::appearance_with_bounds(anchor, &work, t.transform, scale, &own_masks, candidate.content)?;
        if compact_hit.is_some() {
            // 小尺度稀疏参考图的缩略图采纳门：光流内点与残差已在上面通过；尺度下限放宽到
            // 0.12，再拒绝尺度荒谬或对手图层在同一帧上有强 SIFT 拟合（≥ 50 内点且光流与
            // 外观都明显更好）的情况，防止把地表或另一张地图误锁到稀疏参考图上。
            let scale_ok =
                t.transform.scale >= COMPACT_MIN_SCALE && t.transform.scale <= MAX_LOCK_SCALE;
            let rival_strong =
                self.rival_stronger_on_compact(&key, &work, &confirm_features, scale, &own_masks)?;
            self.last_rival_at = now;
            if !scale_ok || rival_strong {
                self.missed(&key, true);
                out.note = Some(format!(
                    "lock not adopted, compact sparse candidate rejected: {key} (sift inliers {}, scale {:.4}, rival stronger {rival_strong})",
                    m.inliers, t.transform.scale,
                ));
                return Ok(());
            }
        } else {
            let rival = if seen.is_some() {
                // 确认刚刚在这幅图上检测出了这一帧的特征；另一图层直接用它们来拟合，
                // 而不是把图像检测第三遍。
                self.rival_appearance(
                    &key,
                    &masked,
                    &work,
                    scale,
                    &own_masks,
                    Some(&confirm_features),
                )?
            } else {
                None
            };
            self.last_rival_at = now;
            // 弱候选与异常尺度拦截：少量 SIFT 内点落在相似局部建筑上时，`track::step` 会把共享轮廓
            // 和地图上的图标当成匹配点拟合出上百个光流内点，但其尺度与参考图非黑内容外框都与真实
            // 视图对不上（蓝门地表视图把 `blue-gate_0_whole` 压到 0.547 只有 35 个 SIFT 内点，外观
            // mismatch 1.97；另一层真实拟合有 100+ 内点）。弱内点候选若外观绝对度量不成立或投出的
            // 非黑内容覆盖不到窗口 60% 面积，拒绝采纳并继续搜索下一图层/参考图。
            // 覆盖率按参考图实际非黑内容外框（而非含四周黑边与大偏移的 `pic`）计算，并统计内点在窗口内的集中度。
            let content_screen = {
                let s = t.transform.scale;
                let (tx, ty) = (
                    t.transform.tx + map_view.x0 as f64,
                    t.transform.ty + map_view.y0 as f64,
                );
                Rect::new(
                    (candidate.content.x0 as f64 * s + tx).floor() as i32,
                    (candidate.content.y0 as f64 * s + ty).floor() as i32,
                    (candidate.content.x1 as f64 * s + tx).ceil() as i32,
                    (candidate.content.y1 as f64 * s + ty).ceil() as i32,
                )
            };
            let win_area = (window.width().max(0) as f64) * (window.height().max(0) as f64);
            let inter = content_screen.intersect(window);
            let coverage = if win_area > 0.0 {
                (inter.width().max(0) as f64 * inter.height().max(0) as f64) / win_area
            } else {
                0.0
            };
            let scale_min = MIN_LOCK_SCALE;
            let scale_ok = t.transform.scale >= scale_min && t.transform.scale <= MAX_LOCK_SCALE;
            // 「真弱候选」判据（覆盖率绝不单独一票否决）：
            // - 内点 ≥ 50：SIFT 几何证据充分，直接放行（不再因 pic 外圈黑边拉大分母导致 coverage 低而误拒）；
            // - 内点 < 50 但外观通过（mismatch ≤ MAX_MISMATCH 且 correlation ≥ MIN_CORRELATION）：放行；
            // - 内点 < 50 且 `seen` 为 `None`（投出的内容小于外观网格下限而测不了外观，注意不是外观不符）：
            //   只要锚定光流一致内点 ≥ 120 且 `layer_wins` 不判对手更强即放行（覆盖 0.14–0.22 倍极小矿洞缩略图）；
            // - 内点 < 50 且外观明确不符（如地表视图压到地下参考图上凑出 35 个内点、mismatch 0.81 > 0.54）：拒绝，继续探下一图层。
            let small_scale_track_only = seen.is_none() && t.inliers >= WEAK_LOCK_TRACK_CONSENSUS_INLIERS;
            let appearance_passes = seen.as_ref().is_some_and(|a| a.agrees());
            let match_weak = m.inliers < WEAK_LOCK_MIN_SIFT_INLIERS && !(appearance_passes || small_scale_track_only);
            self.last_rival_at = now;
            if !scale_ok || match_weak {
                self.missed(&key, true);
                out.note = Some(format!(
                    "lock not adopted, implausible scale or weak candidate: {key} (sift inliers {}, track inliers {}, scale {:.4}, content coverage {:.2}, appearance mismatch {:.3} correlation {:.3})",
                    m.inliers,
                    t.inliers,
                    t.transform.scale,
                    coverage,
                    seen.as_ref().map_or(f64::NAN, |a| a.mismatch),
                    seen.as_ref().map_or(f64::NAN, |a| a.correlation),
                ));
                return Ok(());
            }
            if !layer_wins(seen, rival.as_ref().map(|(_, a)| a)) {
                self.missed(&key, true);
                let a = seen.unwrap_or_default();
                let (rk, rb, rn) = rival.as_ref().map_or(("-", 0.0, 0), |(k, a)| {
                    (k.as_str(), a.reference_correlation, a.reference_blocks)
                });
                out.note = Some(format!(
                    "lock not adopted, the other layer matches better: {key} (own corr_r {:.3}/{} blocks, {rk} {:.3}/{rn} blocks; mismatch {:.3}, correlation {:.3})",
                    a.reference_correlation, a.reference_blocks, rb, a.mismatch, a.correlation,
                ));
                return Ok(());
            }
        }
        let screen = Similarity {
            scale: t.transform.scale,
            tx: t.transform.tx + map_view.x0 as f64,
            ty: t.transform.ty + map_view.y0 as f64,
        };
        self.state = State::Locked;
        self.locked_key = Some(key.clone());
        self.last_key = Some(key.clone());
        self.locked_geo = Some(candidate.geo);
        self.reset_search();
        self.transform = Some(screen);
        // 下一帧的静止检查要与跟踪器会比较的那幅图相比：叠加层自己的矩形（面板与徽标）已
        // 填掉，而不是原始帧 —— 用原始帧会让每次锁定之后的那一帧因为它自己的绘制而显得
        // 「动过」，把刚完成的锁定直接送回图层校验（2026-12-15）。
        let mut work_filled = work.clone();
        let filled = to_work(&own.filled, map_view, scale);
        panels::inpaint(&mut work_filled, &filled)?;
        let sprites = to_work(&own.sprites, map_view, scale);
        panels::inpaint(&mut work_filled, &sprites)?;
        // 初锁即做一次以采纳变换为起点的局部光流精化（强制光流，不走静止跳过），
        // 让第 0 帧锁定就落在精化后的贴合位置；精化失败时沿用已验证的采纳变换，
        // 不改变采纳门（稀疏参考图最小缩略图的采纳内点与外观条件完全不变）。
        let mut refined = t.transform;
        if let Some(extra) = track::refine(anchor, &work_filled, scale, &work_masks, t.transform)? {
            if extra.inliers >= track::MIN_INLIERS && extra.residual <= track::MAX_RESIDUAL {
                refined = extra.transform;
            }
        }
        let screen = Similarity {
            scale: refined.scale,
            tx: refined.tx + map_view.x0 as f64,
            ty: refined.ty + map_view.y0 as f64,
        };
        self.transform = Some(screen);
        self.last_work = Some(work_filled);
        // 采纳步骤校验了它跟踪的角点：拖动就从这些角点开始。
        self.track_memory = memory;
        self.after_located = true;
        self.lock_steps = 1;
        out.layer = Some(candidate.layer);
        out.key = Some(key);
        out.match_ = Some(Match {
            transform: screen,
            inliers: m.inliers,
        });
        let _ = lay;
        Ok(())
    }

    /// 探测顺序：上次锁定的参考图，然后是同一张地图的其它图层与规格，最后是其它所有地图。
    /// 每个节拍探测一张参考图。
    fn order(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some(l) = &self.last_key {
            out.push(l.clone());
        }
        let last_map = self
            .last_key
            .as_deref()
            .and_then(|k| self.source.info(k))
            .map(|i| i.map);
        // 同一组内 `whole` 参考图排在前面：每层楼探测一次就足以认出一张地图，所以未知的
        // 地图要花十次探测而不是二十次。
        let rank = |k: &str| match k.rsplit_once('_').map(|(_, spec)| spec) {
            Some("whole") | Some("full") => 0,
            _ => 1,
        };
        let mut same: Vec<(u8, u32, String)> = Vec::new();
        let mut rest: Vec<(u8, String)> = Vec::new();
        for k in self.source.keys() {
            if out.contains(&k) {
                continue;
            }
            match self.source.info(&k) {
                Some(i) if last_map.as_deref() == Some(i.map.as_str()) => {
                    same.push((rank(&k), i.layer, k))
                }
                _ => rest.push((rank(&k), k)),
            }
        }
        same.sort();
        rest.sort();
        out.extend(same.into_iter().map(|(_, _, k)| k));
        out.extend(rest.into_iter().map(|(_, k)| k));
        out
    }

    /// 小尺度稀疏参考图的预缩小特征（`rs` 为参考图预缩放比例，特征坐标对应缩放后图像）。
    fn compact_references(
        &mut self,
        key: &str,
        gray: &Mat,
    ) -> Result<&[(f64, lock::Reference)], String> {
        if !self.compact_refs.contains_key(key) {
            let mut list = Vec::new();
            for rs in COMPACT_REF_RATIOS {
                let w = (gray.cols() as f64 * rs).round() as i32;
                let h = (gray.rows() as f64 * rs).round() as i32;
                if w < 32 || h < 32 {
                    continue;
                }
                let mut scaled = Mat::default();
                resize(
                    gray,
                    &mut scaled,
                    opencv::core::Size::new(w, h),
                    0.0,
                    0.0,
                    INTER_AREA,
                )
                .map_err(|e| format!("compact resize {key}: {e}"))?;
                let r = lock::Reference::detect(&scaled, COMPACT_REF_FEATURES)
                    .map_err(|e| format!("compact features {key}: {e}"))?;
                list.push((rs, r));
            }
            self.compact_refs.insert(key.to_string(), list);
        }
        Ok(self.compact_refs.get(key).map(Vec::as_slice).unwrap_or(&[]))
    }

    /// 对非黑内容只占整图一小块的稀疏参考图做两组预缩小尺度的交叉印证探测。
    ///
    /// 返回的变换已换算回确认工作尺寸（相对地图视图左上角），可直接作为确认拟合结果交给
    /// 跟踪采纳步骤。两组尺度的内点均须 ≥ [`COMPACT_MIN_INLIERS`]，且尺度差 ≤ 4%、平移差
    /// ≤ 25 屏幕像素；任一组不满足即视为落空，避免单组零星假内点触发误锁。
    fn compact_probe(
        &mut self,
        frame: &Mat,
        map_view: &Rect,
        masks: &[Rect],
        key: &str,
    ) -> opencv::Result<Option<Match>> {
        let (work, ws) = working(frame, map_view, COMPACT_PROBE_SIZE)?;
        let mut masked = work.clone();
        let wm = to_work(masks, map_view, ws);
        panels::zero(&mut masked, &wm)?;
        let ff = lock::FrameFeatures::detect(&masked, COMPACT_FRAME_FEATURES)?;
        // 参考图灰度只用于提取两组预缩小特征，加载图像后缓存，后续帧不再重复解码/检测。
        let gray = {
            let loaded = match self.acquire(key) {
                Ok(l) => l,
                Err(_) => return Ok(None),
            };
            loaded.candidate.gray.clone()
        };
        let Ok(refs) = self.compact_references(key, &gray) else {
            return Ok(None);
        };
        if refs.len() < 2 {
            return Ok(None);
        }
        let mut hits: Vec<(f64, Match)> = Vec::new();
        for (rs, rf) in refs {
            let found = ff.match_reference(ws, rf, COMPACT_MIN_INLIERS)?;
            if let Some(m) = found {
                // 缩放后参考图像素 rs*x 对应原参考图像素 x：s_full = m.scale * rs，平移不变。
                let full_scale = m.transform.scale * rs;
                if !(COMPACT_MIN_SCALE..=MAX_LOCK_SCALE).contains(&full_scale) {
                    continue;
                }
                hits.push((
                    *rs,
                    Match {
                        transform: Similarity {
                            scale: full_scale,
                            tx: m.transform.tx,
                            ty: m.transform.ty,
                        },
                        inliers: m.inliers,
                    },
                ));
            }
        }
        if hits.len() < 2 {
            return Ok(None);
        }
        let (a, b) = (&hits[0].1, &hits[1].1);
        let scale_rel = (a.transform.scale - b.transform.scale).abs()
            / a.transform.scale.max(b.transform.scale);
        let shift = (a.transform.tx - b.transform.tx)
            .abs()
            .max((a.transform.ty - b.transform.ty).abs());
        if scale_rel > COMPACT_MAX_SCALE_DIFF || shift > COMPACT_MAX_SHIFT_PX {
            return Ok(None);
        }
        let best = if a.inliers >= b.inliers { *a } else { *b };
        // `m.transform.tx` 已经按 `work_scale` 换算为地图视图相对屏幕像素，平移量无需缩放。
        let _ = ws;
        Ok(Some(Match {
            transform: Similarity {
                scale: best.transform.scale,
                tx: best.transform.tx,
                ty: best.transform.ty,
            },
            inliers: best.inliers,
        }))
    }

    /// 小尺度稀疏候选的对手校验：对手图层必须在确认工作图上同时具备 ≥ 50 个 SIFT 内点、
    /// 锚定光流跟随成功、且外观绝对度量成立、参考纹理相关性显著优于候选自身，才拒绝该候选。
    fn rival_stronger_on_compact(
        &self,
        key: &str,
        work: &Mat,
        features: &lock::FrameFeatures,
        scale: f64,
        masks: &[Rect],
    ) -> opencv::Result<bool> {
        let Some(rival) = self.rival_key(key) else {
            return Ok(false);
        };
        let Ok(loaded) = self.acquire(&rival) else {
            return Ok(false);
        };
        let Some(anchor) = loaded.anchor.as_ref() else {
            return Ok(false);
        };
        let Some(m) = features.match_reference(
            scale,
            &loaded.candidate.reference,
            WEAK_LOCK_MIN_SIFT_INLIERS,
        )?
        else {
            return Ok(false);
        };
        let mut memory = track::Memory::new();
        let Some(t) = track::step(anchor, work, scale, masks, m.transform, None, &mut memory)?
        else {
            return Ok(false);
        };
        let app = track::appearance_with_bounds(anchor, work, t.transform, scale, masks, loaded.candidate.content)?;
        // 对手不仅要有强拟合，自身绝对外观也要通过（普通地表图层对同轮廓的另一层视图
        // mismatch 常达 0.3–0.6，单凭光流内点会误判）。
        Ok(app.is_some_and(|a| a.agrees()))
    }

    /// 与 `key` 同一张地图、同一规格的另一图层，如果来源里有的话。
    pub fn rival_key(&self, key: &str) -> Option<String> {
        let info = self.source.info(key)?;
        let spec = key.rsplit_once('_')?.1;
        let suffix = format!("_{spec}");
        self.source.keys().into_iter().find(|k| {
            k != key
                && k.ends_with(&suffix)
                && self
                    .source
                    .info(k)
                    .is_some_and(|i| i.map == info.map && i.layer != info.layer)
        })
    }

    /// 地图的另一图层，在确认分辨率下按它自己的条件拟合，并给出这一帧与它相比如何。
    ///
    /// 地图没有另一图层、它的拟合落空、或它的外观无法评判时返回 `None`：剩下的就是已锁定
    /// 图层自己的度量。`work_masked` 是面板已置零的工作图（确认拟合所针对的同一幅图）；
    /// `work` 是读取外观所用的未改动的那幅，`masks` 是它在工作像素下的遮挡物。
    ///
    /// 只在锁定路径上用：那里已经有这一帧检测好的确认特征（图层比较不必再检测一次）。跟踪
    /// 路径用 [`rival_by_flow`](Self::rival_by_flow) —— 一次确认分辨率的 SIFT 要 150–220 ms，
    /// 拖动时这一步会让下一帧的位移从 5 px 变成 50–70 px。
    ///
    /// `features` 为 `None` 时自己检测这一帧的特征。
    fn rival_appearance(
        &self,
        key: &str,
        work_masked: &Mat,
        work: &Mat,
        scale: f64,
        masks: &[Rect],
        features: Option<&lock::FrameFeatures>,
    ) -> opencv::Result<Option<(String, track::Appearance)>> {
        let Some(rival) = self.rival_key(key) else {
            return Ok(None);
        };
        let loaded = match self.acquire(&rival) {
            Ok(l) => l,
            Err(_) => return Ok(None),
        };
        let Some(anchor) = loaded.anchor.as_ref() else {
            return Ok(None);
        };
        let m = match features {
            Some(ff) => ff.match_reference(scale, &loaded.candidate.reference, RIVAL_INLIERS)?,
            None => lock::match_frame(
                work_masked,
                scale,
                &loaded.candidate.reference,
                RIVAL_INLIERS,
                CONFIRM_FEATURES,
            )?,
        };
        let Some(m) = m else {
            return Ok(None);
        };
        let Some(a) = track::appearance(anchor, work, m.transform, scale, masks)? else {
            return Ok(None);
        };
        Ok(Some((rival, a)))
    }

    /// 跟踪路径上的另一图层：用锚定光流拟合，而不是确认分辨率的 SIFT。
    ///
    /// 确认分辨率的 SIFT（4000 个特征 + 比率测试 + RANSAC）在 1280 px 的工作图上要花 150 到
    /// 220 ms（离线序列实测：跟踪本身 5 ms，图层比较一步 151–225 ms）。地图在这一步期间继续
    /// 移动，于是**下一帧**的位移从 5 px 变成 50–70 px，光流够不着，引擎跟丢、撤下点位、再
    /// 花几百毫秒重新锁定 —— 这就是最广档拖动时点位时隐时现的机制（2026-12-15 记录的「12 s
    /// 内 9–11 次失锁」）。
    ///
    /// 另一图层与已锁定图层画在同一个轮廓上，所以它自己的角点用已锁定图层当前的变换去投影
    /// 就在视野之内：从那个变换出发做一次锚定光流（[`track::probe`]：跟踪已锁定图层所用的
    /// [`track::step`] 的单次尝试版本），成功就用拟合出的变换算外观。失败返回 `None` ——
    /// 「没测到」按 [`layer_wins`] 的约定保持已锁定图层，而不是判另一图层胜。
    ///
    /// 实测（蓝门地下最广档，1280 px 工作图）：确认分辨率的 SIFT 让图层校验那一步花 151–225 ms；
    /// `track::step` 在另一图层站不住时跑完四次尝试要 93 ms；`track::probe` 31–33 ms；已锁定图层
    /// 自己的跟踪 15 ms。
    fn rival_by_flow(
        &mut self,
        key: &str,
        work: &Mat,
        scale: f64,
        masks: &[Rect],
        own_transform: Similarity,
    ) -> opencv::Result<Option<(String, track::Appearance)>> {
        let Some(rival) = self.rival_key(key) else {
            return Ok(None);
        };
        let loaded = match self.acquire(&rival) {
            Ok(l) => l,
            Err(_) => return Ok(None),
        };
        let Some(anchor) = loaded.anchor.as_ref() else {
            return Ok(None);
        };
        // 另一图层的起始变换：已锁定图层当前的变换（同一张地图、同一规格，两层的世界比例
        // 在蓝门上相差 5.5 %，所以这里只把它当起点，光流自己会拟合出它的变换）。
        let start = self.rival_transform.unwrap_or(own_transform);
        // `probe` 不做静止检查（这一帧已经被已锁定图层的跟踪判为「不是静止」了），也不重试：
        // 另一图层站不住时 `step` 的四次尝试要 93 ms，而地图在那期间继续移动。
        let stepped = track::probe(anchor, work, scale, masks, start)?;
        let Some(t) = stepped.filter(|t| {
            !t.still && t.inliers >= RIVAL_INLIERS && t.residual <= track::MAX_RESIDUAL
        }) else {
            return Ok(None);
        };
        let Some(a) = track::appearance(anchor, work, t.transform, scale, masks)? else {
            return Ok(None);
        };
        self.rival_transform = Some(t.transform);
        Ok(Some((rival, a)))
    }

    /// 跟踪在两次锁定之间维持变换。
    fn track(
        &mut self,
        frame: &Mat,
        map_view: &Rect,
        masks: &[Rect],
        own: &SelfCapture,
        now: f64,
        out: &mut Frame,
    ) -> opencv::Result<()> {
        let (Some(key), Some(prev)) = (
            self.locked_key.clone().or_else(|| self.last_key.clone()),
            self.transform,
        ) else {
            self.clear_lock();
            out.note = Some("tracking lost, relocking (missing transform)".into());
            return Ok(());
        };
        // 锁定 key 解析出的图层必须与引擎保存的参考图层信息一致：不一致直接判失配清锁。
        if self.source.info(&key).is_none() {
            self.clear_lock();
            out.note = Some(format!(
                "tracking lost, relocking (unknown reference {key})"
            ));
            return Ok(());
        }
        let loaded = match self.acquire(&key) {
            Ok(l) => l,
            Err(e) => {
                self.clear_lock();
                out.note = Some(e);
                return Ok(());
            }
        };
        let Some(anchor) = loaded.anchor.as_ref() else {
            self.clear_lock();
            out.note = Some(format!("no tracking corners for {key}"));
            return Ok(());
        };
        let t_working = Instant::now();
        let (work, scale) = working(frame, map_view, CONFIRM_SIZE)?;
        let work_masks = to_work(masks, map_view, scale);
        let prep_working = ms(t_working);
        // 叠加层自己的面板是填掉而不是置零：硬边会被当成真实角点跟踪。
        let t_fill = Instant::now();
        // 静止检查拿这一帧与上一帧比较，两者都是引擎跟踪时的样子：叠加层自己的面板已填掉。
        // 拿填过的帧与没填过的帧比较，会把面板每帧都看成一次变化，于是一张不动的地图只要
        // 上面有面板就永远不算静止。
        let mut work_filled = work.clone();
        let filled = to_work(&own.filled, map_view, scale);
        panels::inpaint(&mut work_filled, &filled)?;
        // 叠加层的徽标同样不是地图内容：悬停的徽标会变淡（alpha 1 → 0.3），如果静止检查比较
        // 这些像素，光是悬停就让这一帧「不静止」—— 图层校验随后在一帧根本没动过的画面上
        // 运行，最广缩放下它会把正确的图层挤掉（用户报告：悬停某些标记时一直闪，
        // 2026-12-15）。填掉之后，徽标区域就说明不了任何运动。
        let sprites = to_work(&own.sprites, map_view, scale);
        panels::inpaint(&mut work_filled, &sprites)?;
        let prep_fill = ms(t_fill);

        // `track::step` 在工作图上工作，它的掩膜也在工作像素下，所以 `prev` 必须在同一个
        // 区域相对空间里。锁定时加上了地图视图的原点，把变换放到屏幕像素下；
        // 这里把那个偏移再减掉。
        let prev_rel = Similarity {
            scale: prev.scale,
            tx: prev.tx - map_view.x0 as f64,
            ty: prev.ty - map_view.y0 as f64,
        };
        let stepped = track::step(
            anchor,
            &work_filled,
            scale,
            &work_masks,
            prev_rel,
            self.last_work.as_ref(),
            &mut self.track_memory,
        )?;
        // 已定位帧之后的那一帧：叠加层已用那一帧产生的变换重绘了它的标记，所以这一帧与它
        // 的差异就是叠加层自己的绘制。如果差异仅此而已，它就成为下一帧比较所用的参考图；
        // 如果地图在动，就照常定位。
        let after_located = self.after_located;
        self.after_located = false;
        let redraw_only = after_located
            && stepped
                .as_ref()
                .is_some_and(|t| t.change.ratio() < track::REDRAW_RATIO);
        let mut tracked = stepped.as_ref().is_some_and(|t| !t.still) && !redraw_only;
        self.after_located = tracked;
        let mut stepped = if redraw_only {
            Some(track::Track::reference(
                prev_rel,
                scale,
                prep_working + prep_fill,
            ))
        } else {
            stepped
        };
        // 初锁后的第 1、2 帧（lock_steps < INITIAL_REFINE_LOCK_STEPS）：若常规跟踪因静止或
        // 叠加层重绘而沿用了旧变换，且与已定位帧之间的画面变化低于重绘噪声量级（没有拖动/切层），
        // 再跑一次光流精化，把初锁残余偏差收干净。真实移动帧仍由常规光流跟踪并做图层校验。
        if self.lock_steps < INITIAL_REFINE_LOCK_STEPS {
            self.lock_steps = self.lock_steps.saturating_add(1);
            if stepped.as_ref().is_some_and(|t| t.change.ratio() < track::REDRAW_RATIO) {
                if let Some(extra) = track::refine(anchor, &work_filled, scale, &work_masks, prev_rel)? {
                    if extra.inliers >= track::MIN_INLIERS && extra.residual <= track::MAX_RESIDUAL {
                        self.after_located = true;
                        tracked = true;
                        stepped = Some(extra);
                    }
                }
            }
        }
        // 这一帧显示的是已锁定的图层吗？光流把建筑轮廓的角点从某一图层的参考图拟合到另一
        // 图层的视图上，和拟合到它自己的一样好，所以单凭拟合分不清图层切换与平移。每个
        // 已定位的帧也要与地图的另一图层比较 —— 按它自己的条件拟合 —— 显示另一图层更好的
        // 帧就算跟丢：标记撤下，搜索重新锁定到当前显示的那个图层。叠加层自己画的东西
        // 在这里同样被掩掉，否则 170 个徽标会让正确的图层看起来不对。
        let mut appearance = None;
        let mut rival: Option<(String, track::Appearance)> = None;
        let mut shows_reference = true;
        // 自上一个变换以来跳得很远的帧，其掩膜已经过期（叠加层的徽标还画在原处，地图已经
        // 移走）—— 在合成的每帧 2 px 平移上，它的外观度量是 0.15-0.25，而静止时是 0.5 以上，
        // 校验因此一次又一次把正确的图层挤掉（2026-12-15）。图层校验针对的是正在被查看的
        // 地图；它快速移动时，已锁定的图层保持不变。
        if let Some(t) = stepped
            .as_ref()
            .filter(|t| !t.still && t.shift <= LAYER_CHECK_MAX_SHIFT)
        {
            let mut masks = work_masks.clone();
            masks.extend(to_work(&own.filled, map_view, scale));
            masks.extend(to_work(&own.sprites, map_view, scale));
            let seen = track::appearance(anchor, &work, t.transform, scale, &masks)?;
            appearance = seen;
            // 当绝对度量表明已锁定的图层没有显示时去问另一图层（最广缩放下正确的图层反而
            // 通不过它们），以及在视图正被定位时每秒问一次（图层切换能通过它们：蓝门地下
            // 最广视图、锁定在地表参考图上时实测不匹配度 0.34、相关系数 0.39）。静止的地图
            // 不被定位，所以也不比较。
            let due =
                seen.is_some_and(|a| !a.agrees()) || now - self.last_rival_at >= RIVAL_PERIOD_S;
            if seen.is_some() && due {
                // 跟踪路径上用锚定光流拟合另一图层（`track::probe` 31–33 ms），而不是确认分辨率的
                // SIFT（151–225 ms）或 `track::step` 的四次尝试（93 ms）：地图在那一步期间继续
                // 移动，下一帧的位移就从 5 px 变成 50–70 px，光流随即跟丢。
                //
                // 为什么要按 `!agrees()` 而不只是按周期来问：最广缩放下已锁定图层的绝对度量本来就
                // 通不过（不匹配度 0.34、相关系数 0.39），所以图层校验跑到的每一帧都到期，周期那
                // 一秒对它不起作用 —— 拖动时每次比较都付一次 `probe`，换来的是「显示的确实是已锁定
                // 图层」的持续确认。位移超过 `LAYER_CHECK_MAX_SHIFT` 的帧根本不比较（掩膜已过期）。
                rival = self.rival_by_flow(&key, &work_filled, scale, &masks, t.transform)?;
                self.last_rival_at = now;
            }
            shows_reference = layer_wins(seen, rival.as_ref().map(|(_, a)| a));
        }
        let stepped = stepped
            .map(|mut t| {
                t.appearance = appearance.unwrap_or_default();
                t
            })
            .filter(|_| shows_reference);
        match stepped {
            Some(t) => {
                let screen = Similarity {
                    scale: t.transform.scale,
                    tx: t.transform.tx + map_view.x0 as f64,
                    ty: t.transform.ty + map_view.y0 as f64,
                };
                self.transform = Some(screen);
                // `track::step` 在地图视图相对像素下工作；离开引擎的变换与锁定的一样，
                // 是屏幕像素。
                out.track = Some(track::Track {
                    transform: screen,
                    ..t
                });
                out.track_prep = [prep_working, prep_fill];
                out.key = Some(key);
                out.layer = Some(loaded.candidate.layer);
                out.match_ = Some(Match {
                    transform: screen,
                    inliers: t.inliers,
                });
            }
            None => {
                // 跟丢：立刻清锁并隐藏标记，重新锁定。那张参考图仍排在探测顺序的第一位。
                self.clear_lock();
                out.note = Some(match (appearance, &rival) {
                    (Some(a), Some((rk, ra)))
                        if a.reference_correlation + LAYER_MARGIN < ra.reference_correlation =>
                    {
                        format!(
                            "frame does not show the locked reference, relocking (own corr_r {:.3}/{} blocks + {:.2} < {rk} {:.3}/{} blocks; own mismatch {:.3}, correlation {:.3}; {rk} mismatch {:.3}, correlation {:.3})",
                            a.reference_correlation,
                            a.reference_blocks,
                            LAYER_MARGIN,
                            ra.reference_correlation,
                            ra.reference_blocks,
                            a.mismatch,
                            a.correlation,
                            ra.mismatch,
                            ra.correlation
                        )
                    }
                    (Some(a), _) if !a.agrees() => format!(
                        "frame does not show the locked reference, relocking (mismatch {:.3}, correlation {:.3})",
                        a.mismatch, a.correlation
                    ),
                    _ => "tracking lost, relocking".into(),
                });
            }
        }
        // 变换所依据的那一帧，以及它之后的那一帧，会成为静止检查的参考图。静止帧保持它
        // 不变，所以下一帧是与最后那个参考图比较的，缓慢的漂移在累计起来时会被发现。
        if (tracked || redraw_only) && shows_reference {
            self.last_work = Some(work_filled);
        }
        Ok(())
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// 初锁采纳步记为第 1 步；`lock_steps` 小于此上界时对静止帧继续光流精化（覆盖锁定后第 1、2 帧）。
pub const INITIAL_REFINE_LOCK_STEPS: u8 = 3;

/// 地图视图中心在一步内可以移动多远而仍运行图层校验，屏幕像素。超过它，叠加层自己的
/// 掩膜就过期了，外观度量说明的更多是运动而不是图层。
pub const LAYER_CHECK_MAX_SHIFT: f64 = 20.0;

/// 确认内点低于该值且外观校验不通过时才视为「匹配弱」候选；内点强或外观好的候选不被覆盖率单独否决。
pub const WEAK_LOCK_MIN_SIFT_INLIERS: i32 = 50;
/// 锚定光流在候选自身角点上的一致内点数下限：达到该数且已通过残差门时，即使候选投影太小测不了外观，
/// 也不按弱内点否决（仍须通过对手图层强度复核）。
pub const WEAK_LOCK_TRACK_CONSENSUS_INLIERS: i32 = 120;
/// 普通路径最小锁定尺度（原参考图像素 → 屏幕像素）：与紧凑稀疏路径 `COMPACT_MIN_SCALE` 对齐到 0.12，
/// 低于原先写死的 0.25 的地下稍缩缩放不再一刀切拒绝；防误锁由外观一致性（mismatch/correlation）与图层比较保证。
pub const MIN_LOCK_SCALE: f64 = COMPACT_MIN_SCALE;
/// 静止未锁定视图在 [`Search::Waiting`] 下每隔多少秒清空一次已试列表重新扫描（秒），
/// 防止某一轮全部参考图恰好被弱门误拒后永远停在 `no reference matched, map view unchanged`。
pub const STILL_VIEW_RESCAN_PERIOD_S: f64 = 2.0;

/// `whole` 参考图特征数低于该值时视为非黑内容稀疏的参考图，允许在缩略图上走预缩小交叉印证探测。
pub const SPARSE_REF_MAX_KEYPOINTS: usize = 3500;
/// 稀疏参考图预缩小探测的参考图缩放比例与探测工作图长边。
pub const COMPACT_REF_RATIOS: [f64; 2] = [0.5, 0.3];
pub const COMPACT_REF_FEATURES: i32 = 6000;
pub const COMPACT_PROBE_SIZE: i32 = 2200;
pub const COMPACT_FRAME_FEATURES: i32 = 6000;
/// 每组预缩小特征的最少 RANSAC 内点数，以及两组拟合允许的最大分歧。
pub const COMPACT_MIN_INLIERS: i32 = 10;
pub const COMPACT_MAX_SCALE_DIFF: f64 = 0.04;
pub const COMPACT_MAX_SHIFT_PX: f64 = 25.0;
/// 缩略图锁定允许的最小与最大屏幕尺度（原参考图像素 → 屏幕像素）。
pub const COMPACT_MIN_SCALE: f64 = 0.12;
pub const MAX_LOCK_SCALE: f64 = 2.5;

/// 另一图层的参考图纹理相关性要好多少，才放弃已锁定的图层。落在噪声带内的比较
/// （在移动的帧上实测 0.153 对 0.240）不算图层切换的证据。
pub const LAYER_MARGIN: f64 = 0.20;

/// 这一帧显示的是已锁定的图层，而不是地图的另一图层。
///
/// 比较的是各自参考图有纹理的块上的相关系数（见
/// [`track::Appearance::reference_correlation`]）：相关性更高的那个图层就是正在显示的，
/// 差值需达到 [`LAYER_MARGIN`]。没有对手的度量时，已锁定的图层保持不变。
///
/// 某一方的参考图纹理块少于 [`track::REFERENCE_MIN_BLOCKS`] 时就没有度量：它的相关系数
/// 是 0，但那是缺失数据，而不是对另一图层有利的判决。悬停标记会把提示框加进叠加层
/// 自己的矩形，从而掩掉那些块；把这个 0 当成结果，会让每次悬停都把正确的图层挤掉又
/// 立刻重新锁定 —— 在蓝门地下地图上形成 0.2 秒的闪烁循环（用户报告，2026-12-15）。
/// 任何一方块数太少时，已锁定的图层保持不变。
fn layer_wins(own: Option<track::Appearance>, rival: Option<&track::Appearance>) -> bool {
    match (own, rival) {
        (Some(a), Some(b)) => {
            if a.reference_blocks < track::REFERENCE_MIN_BLOCKS
                || b.reference_blocks < track::REFERENCE_MIN_BLOCKS
            {
                true
            } else {
                a.reference_correlation + LAYER_MARGIN >= b.reference_correlation
            }
        }
        _ => true,
    }
}

/// 锁定运行期间 OpenCV 的线程池。负值让 OpenCV 用上全部核心（`0` 会把它的多线程彻底关掉）。
///
/// 锁定两个阶段的 SIFT 会随线程池扩展，而跟踪帧几乎不会（2026-12-11 在 3440x1440 的
/// dam 夹具上实测：参考图已加载时，一次锁定单线程 682 ms，六线程 204 ms，二十线程 145 ms）。
/// 应用在稳态下把线程池保持得较小，所以锁定会在一次锁定期间把它放开 —— 每次打开地图
/// 约 150 ms。这段突发对游戏自身帧率的影响没有测量：应用并不查看游戏进程。
pub const LOCK_THREADS: i32 = -1;

/// 无论锁定如何结束，都把 OpenCV 线程池恢复成调用方原有的大小。
struct PoolGuard(Option<i32>);

impl PoolGuard {
    fn all_cores() -> Self {
        let previous = opencv::core::get_num_threads().ok();
        if previous.is_some() {
            let _ = opencv::core::set_num_threads(LOCK_THREADS);
        }
        Self(previous)
    }
}

impl Drop for PoolGuard {
    fn drop(&mut self) {
        if let Some(n) = self.0 {
            let _ = opencv::core::set_num_threads(n);
        }
    }
}

/// 计算参考图实际非黑内容的外接框：先对亮度 ≥ 18 的像素做形态学开运算去掉孤立星点/散点，
/// 再取亮像素包围盒；若内容过少或几乎全图有内容则退回整幅图。
pub fn nonblack_content_rect(gray: &Mat) -> Rect {
    use opencv::core::{Scalar, count_non_zero};
    let full = Rect::new(0, 0, gray.cols(), gray.rows());
    if gray.empty() || gray.cols() < 16 || gray.rows() < 16 {
        return full;
    }
    let mut mask = Mat::default();
    if opencv::core::in_range(gray, &Scalar::all(18.0), &Scalar::all(255.0), &mut mask).is_err() {
        return full;
    }
    // 用 7x7 结构元做开运算去除零散亮点，保留成片的地图内容。
    if let Ok(kernel) = opencv::imgproc::get_structuring_element_def(
        opencv::imgproc::MORPH_RECT,
        opencv::core::Size::new(7, 7),
    ) {
        let mut opened = Mat::default();
        if opencv::imgproc::morphology_ex_def(&mask, &mut opened, opencv::imgproc::MORPH_OPEN, &kernel).is_ok() {
            mask = opened;
        }
    }
    if count_non_zero(&mask).unwrap_or(0) < 64 {
        return full;
    }
    let mut pts = opencv::core::Vector::<opencv::core::Point>::new();
    if opencv::core::find_non_zero(&mask, &mut pts).is_err() || pts.is_empty() {
        return full;
    }
    let mut xs: Vec<i32> = Vec::with_capacity(pts.len());
    let mut ys: Vec<i32> = Vec::with_capacity(pts.len());
    for p in pts.iter() {
        xs.push(p.x);
        ys.push(p.y);
    }
    xs.sort_unstable();
    ys.sort_unstable();
    let n = xs.len();
    // 0.5% 分位修剪掉边缘零星噪点。
    let trim = (n / 200).min(n.saturating_sub(1) / 4);
    let x0 = xs[trim].clamp(0, gray.cols());
    let x1 = (xs[n - 1 - trim] + 1).clamp(x0 + 1, gray.cols());
    let y0 = ys[trim].clamp(0, gray.rows());
    let y1 = (ys[n - 1 - trim] + 1).clamp(y0 + 1, gray.rows());
    let r = Rect::new(x0, y0, x1, y1);
    if r.width() < 24 || r.height() < 24 {
        full
    } else {
        r
    }
}

/// 缩放到长边为 `size` 像素的地图视图，灰度，以及换算回屏幕像素的缩放。
///
/// `frame` 是 BGR 或截屏的 BGRA；地图视图在读取处转成灰度。先把裁剪出的区域转灰度再对
/// 单通道重采样，像素量只有重采样彩色图的三分之一。两种顺序不是逐位相同的，所以回归
/// 测试钉住了锁定的内点数与变换；用这个顺序它们是通过的。
pub fn working(frame: &Mat, map_view: &Rect, size: i32) -> opencv::Result<(Mat, f64)> {
    let crop = crate::frame::gray(
        frame,
        opencv::core::Rect::new(
            map_view.x0,
            map_view.y0,
            map_view.width(),
            map_view.height(),
        ),
    )?;
    let (w, h) = (crop.cols() as f64, crop.rows() as f64);
    let scale = size as f64 / w.max(h);
    let mut gray = Mat::default();
    resize(
        &crop,
        &mut gray,
        opencv::core::Size::new((w * scale).round() as i32, (h * scale).round() as i32),
        0.0,
        0.0,
        INTER_AREA,
    )?;
    Ok((gray, scale))
}

/// 屏幕像素矩形 → 地图视图的工作图像素。
fn to_work(rects: &[Rect], map_view: &Rect, scale: f64) -> Vec<Rect> {
    rects
        .iter()
        .map(|m| {
            let c = m.clipped(map_view);
            Rect::new(
                ((c.x0 - map_view.x0) as f64 * scale) as i32,
                ((c.y0 - map_view.y0) as f64 * scale) as i32,
                ((c.x1 - map_view.x0) as f64 * scale) as i32,
                ((c.y1 - map_view.y0) as f64 * scale) as i32,
            )
        })
        .collect()
}

/// 某个帧尺寸下的布局候选，暴露给需要地图视图的调用方。
pub fn layouts(width: i32, height: i32) -> Vec<Layout> {
    layout::candidates(width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::MapRect;
    use crate::layout::Mode;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn candidate(key: &str, map: &str, layer: u32, gray: Mat) -> Candidate {
        let reference = Reference::detect(&gray, 200).expect("features");
        Candidate {
            key: key.into(),
            map: map.into(),
            layer,
            reference,
            pic: Rect::new(0, 0, gray.cols(), gray.rows()),
            content: nonblack_content_rect(&gray),
            gray,
            geo: Geo {
                map: MapRect {
                    world: [0.0, 0.0, 100.0, 100.0],
                    tile: [0.0, 0.0, 100.0, 100.0],
                },
                z: 0,
                ox: 0.0,
                oy: 0.0,
                scale: 1.0,
            },
            corners: Vec::new(),
        }
    }

    /// 一张有纹理的灰度图：没有纹理就没有特征，也没有角点。
    fn textured(w: i32, h: i32, seed: i32) -> Mat {
        let mut m = Mat::new_rows_cols_with_default(
            h,
            w,
            opencv::core::CV_8U,
            opencv::core::Scalar::all(0.0),
        )
        .unwrap();
        for y in 0..h {
            for x in 0..w {
                let v = ((x * 37 + y * 17 + seed * 11) % 251)
                    ^ ((x / 7 * 13 + y / 5 * 29 + seed) % 199);
                *m.at_2d_mut::<u8>(y, x).unwrap() = v as u8;
            }
        }
        m
    }

    #[test]
    fn a_new_engine_is_idle() {
        let e = Engine::with_candidates(Vec::new());
        assert!(!e.is_locked());
        assert!(e.layout().is_none());
        assert!(e.transform().is_none());
        assert!(e.geo().is_none());
    }

    #[test]
    fn a_blank_frame_does_not_open_the_map() {
        let mut e = Engine::with_candidates(Vec::new());
        let frame = Mat::new_rows_cols_with_default(
            2160,
            3840,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(0.0),
        )
        .unwrap();
        let out = e.step(&frame, 0.0, &SelfCapture::default()).unwrap();
        assert!(!out.open);
        assert!(
            out.note
                .as_deref()
                .is_some_and(|n| n.starts_with("map gate closed")),
            "{:?}",
            out.note
        );
        assert!(!e.is_locked());
    }

    #[test]
    fn a_resolution_change_resets_the_engine() {
        let mut e = Engine::with_candidates(Vec::new());
        let a = Mat::new_rows_cols_with_default(
            2160,
            3840,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(0.0),
        )
        .unwrap();
        let b = Mat::new_rows_cols_with_default(
            1440,
            3440,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(0.0),
        )
        .unwrap();
        e.step(&a, 0.0, &SelfCapture::default()).unwrap();
        assert_eq!(e.size, Some((3840, 2160)));
        e.step(&b, 0.1, &SelfCapture::default()).unwrap();
        assert_eq!(e.size, Some((3440, 1440)));
        assert!(!e.is_locked());
    }

    #[test]
    fn the_layouts_helper_lists_candidates() {
        assert_eq!(layouts(3840, 2160).len(), 1);
        assert_eq!(layouts(3440, 1440).len(), 2);
        assert_eq!(layouts(3840, 2160)[0].mode, Mode::Center);
    }

    #[test]
    fn self_capture_reports_whether_it_has_anything() {
        let empty = SelfCapture::default();
        assert!(empty.is_empty());
        let own = SelfCapture {
            filled: vec![Rect::new(10, 10, 20, 20)],
            sprites: Vec::new(),
        };
        assert!(!own.is_empty());
    }

    #[test]
    fn self_capture_rectangles_are_filled_not_zeroed() {
        // 置零产生的硬边会被当成真实角点跟踪；填充让这一区域保持可信。
        let mut frame = Mat::new_rows_cols_with_default(
            40,
            40,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(128.0),
        )
        .unwrap();
        let own = SelfCapture {
            filled: vec![Rect::new(15, 15, 25, 25)],
            sprites: Vec::new(),
        };
        panels::inpaint(&mut frame, &own.filled).unwrap();
        let p = frame.at_2d::<opencv::core::Vec3b>(20, 20).unwrap();
        assert!(
            p[0] > 100,
            "the overlay's own drawing must be filled from its surroundings, got {p:?}"
        );
    }

    #[test]
    fn an_engine_without_candidates_never_locks() {
        let mut e = Engine::with_candidates(Vec::new());
        let frame = Mat::new_rows_cols_with_default(
            2160,
            3840,
            opencv::core::CV_8UC3,
            opencv::core::Scalar::all(0.0),
        )
        .unwrap();
        let out = e.step(&frame, 0.0, &SelfCapture::default()).unwrap();
        assert!(out.key.is_none());
        assert!(out.match_.is_none());
    }

    #[test]
    fn the_pool_keeps_the_most_recent_references() {
        let mut pool = Pool::default();
        for i in 0..POOL_CAPACITY + 2 {
            let key = format!("ref{i}");
            let slot = pool.slot(&key);
            slot.cell
                .set(Ok(Arc::new(Loaded {
                    candidate: candidate(&key, "dam", 0, textured(64, 64, i as i32)),
                    anchor: None,
                })))
                .ok()
                .expect("a new slot is empty");
        }
        assert_eq!(pool.entries.len(), POOL_CAPACITY);
        assert!(
            !pool.entries.iter().any(|e| e.key == "ref0"),
            "the oldest entry is evicted"
        );
        assert!(
            pool.entries
                .iter()
                .any(|e| e.key == format!("ref{}", POOL_CAPACITY + 1))
        );
    }

    /// 一个会统计加载次数、并且故意放慢速度的来源。
    struct Counting {
        inner: InMemory,
        loads: Arc<AtomicUsize>,
        delay: Duration,
    }

    impl RefSource for Counting {
        fn keys(&self) -> Vec<String> {
            self.inner.keys()
        }

        fn info(&self, key: &str) -> Option<RefInfo> {
            self.inner.info(key)
        }

        fn load(&self, key: &str) -> Result<Candidate, String> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.delay);
            self.inner.load(key)
        }
    }

    fn counting_engine(loads: &Arc<AtomicUsize>, delay: Duration) -> Engine {
        Engine::new(Arc::new(Counting {
            inner: InMemory {
                candidates: vec![candidate("dam_0_whole", "dam", 0, textured(64, 64, 1))],
            },
            loads: loads.clone(),
            delay,
        }))
    }

    #[test]
    fn a_reference_is_loaded_once_however_many_callers_ask() {
        // 预热线程与锁定的同步加载同时命中同一个 key。图像只解码一次，两个调用方都拿到它。
        let loads = Arc::new(AtomicUsize::new(0));
        let engine = counting_engine(&loads, Duration::from_millis(50));
        let warm = engine.prewarm(&["dam_0_whole".to_string()]);
        let mine = engine.acquire("dam_0_whole").expect("the reference loads");
        warm.join().expect("the prewarm thread finishes");
        let again = engine
            .acquire("dam_0_whole")
            .expect("the reference is loaded");
        assert!(
            Arc::ptr_eq(&mine, &again),
            "both callers hold the same reference"
        );
        assert_eq!(
            loads.load(Ordering::SeqCst),
            1,
            "the image must be decoded once"
        );
    }

    #[test]
    fn a_failed_load_is_not_cached() {
        let loads = Arc::new(AtomicUsize::new(0));
        let engine = counting_engine(&loads, Duration::ZERO);
        assert!(engine.acquire("no-such-reference").is_err());
        assert!(engine.acquire("no-such-reference").is_err());
        assert_eq!(
            loads.load(Ordering::SeqCst),
            2,
            "a failed load must be retried"
        );
    }

    #[test]
    fn the_probe_order_is_last_then_same_map_then_the_rest() {
        let e = Engine::with_candidates(vec![
            candidate("dam_0_detail", "dam", 0, textured(64, 64, 1)),
            candidate("dam_0_whole", "dam", 0, textured(64, 64, 2)),
            candidate("dam_1_detail", "dam", 1, textured(64, 64, 3)),
            candidate("blue-gate_0_detail", "blue-gate", 0, textured(64, 64, 4)),
        ]);
        // 还没有锁定：每张地图的 `whole` 参考图排在任何 `detail` 之前，组内排序 ——
        // 每层楼探测一次就足以认出一张地图。
        assert_eq!(
            e.order(),
            vec![
                "dam_0_whole",
                "blue-gate_0_detail",
                "dam_0_detail",
                "dam_1_detail"
            ]
        );
        // 锁定在 dam_0_whole 之后：该 key 最先，然后是 dam 的其它图层与规格，最后是其它地图。
        let mut e = e;
        e.last_key = Some("dam_0_whole".into());
        assert_eq!(
            e.order(),
            vec![
                "dam_0_whole",
                "dam_0_detail",
                "dam_1_detail",
                "blue-gate_0_detail"
            ]
        );
    }

    #[test]
    fn the_rival_is_the_other_layer_of_the_same_map_at_the_same_spec() {
        let e = Engine::with_candidates(vec![
            candidate("dam_0_whole", "dam", 0, textured(64, 64, 1)),
            candidate("dam_1_whole", "dam", 1, textured(64, 64, 2)),
            candidate("dam_0_detail", "dam", 0, textured(64, 64, 3)),
            candidate("dam_1_detail", "dam", 1, textured(64, 64, 4)),
            candidate("blue-gate_1_whole", "blue-gate", 1, textured(64, 64, 5)),
        ]);
        assert_eq!(e.rival_key("dam_0_whole").as_deref(), Some("dam_1_whole"));
        assert_eq!(e.rival_key("dam_1_whole").as_deref(), Some("dam_0_whole"));
        assert_eq!(e.rival_key("dam_0_detail").as_deref(), Some("dam_1_detail"));
        // 只有单个图层的地图没有对手；来源不认识的 key 同样没有。
        assert_eq!(e.rival_key("blue-gate_1_whole"), None);
        assert_eq!(e.rival_key("no-such-key"), None);
    }

    #[test]
    fn the_layer_with_the_higher_reference_correlation_wins() {
        let lower = track::Appearance {
            reference_correlation: 0.25,
            reference_blocks: 100,
            ..Default::default()
        };
        let higher = track::Appearance {
            reference_correlation: 0.48,
            reference_blocks: 100,
            ..Default::default()
        };
        assert!(layer_wins(Some(higher), Some(&lower)));
        assert!(!layer_wins(Some(lower), Some(&higher)));
        // 没有对手的度量时，已锁定的图层保持不变。
        assert!(layer_wins(Some(lower), None));
        assert!(layer_wins(None, Some(&higher)));
    }

    /// 一张地图两个图层的参考图（各 800×800），供引擎级的图层核对测试使用。
    ///
    /// 另一图层与已锁定图层画在同一个轮廓上（世界的同一块矩形），细节纹理不同 —— 图层核对
    /// 要分开的正是这个：光流在两者上都能拟合成功，只有外观度量分得开。
    fn layered_engine() -> Engine {
        let mut other = textured(800, 800, 2);
        // 同一批角点位置、不同亮度：轮廓一样，纹理不一样。
        for y in 0..800 {
            for x in 0..800 {
                let p = other.at_2d_mut::<u8>(y, x).unwrap();
                *p = 255 - *p;
            }
        }
        Engine::with_candidates(vec![
            candidate("dam_0_whole", "dam", 0, textured(800, 800, 1)),
            candidate("dam_1_whole", "dam", 1, other),
        ])
    }

    /// 参考图在 `transform` 下的一帧（工作图尺度 1.0），外加一张同尺寸的空白图。
    fn frame_of(reference: &Mat, transform: Similarity, size: opencv::core::Size) -> Mat {
        let m = opencv::core::Mat::from_slice_2d(&[
            [transform.scale, 0.0, transform.tx],
            [0.0, transform.scale, transform.ty],
        ])
        .expect("matrix");
        let mut frame = Mat::default();
        opencv::imgproc::warp_affine(
            reference,
            &mut frame,
            &m,
            size,
            opencv::imgproc::INTER_LINEAR,
            opencv::core::BORDER_CONSTANT,
            opencv::core::Scalar::all(0.0),
        )
        .expect("warp");
        frame
    }

    #[test]
    fn the_track_path_fits_the_other_layer_with_flow_not_sift() {
        // 跟踪路径上，另一图层用一次锚定光流拟合（`rival_by_flow` → `track::probe`），而不是
        // 确认分辨率的 SIFT：那次 SIFT 要 150–220 ms，地图在那期间继续移动，下一帧的位移从
        // 5 px 变成 50–70 px，光流随即跟丢（2026-12-15 记录的「12 s 内 9–11 次失锁」）。
        //
        // 这里钉住两件事：这一帧确实测到了另一图层，并且它是由光流拟合出来的
        // （`rival_transform` 只会被 `rival_by_flow` 写）。
        let mut e = layered_engine();
        let own = e.acquire("dam_0_whole").expect("the reference loads");
        let transform = Similarity {
            scale: 0.6,
            tx: 40.0,
            ty: 30.0,
        };
        let frame = frame_of(
            &own.candidate.gray,
            transform,
            opencv::core::Size::new(700, 660),
        );
        assert!(e.rival_transform.is_none(), "nothing has been measured yet");
        let measured = e
            .rival_by_flow("dam_0_whole", &frame, 1.0, &[], transform)
            .unwrap()
            .expect("the other layer is measured on a frame of this map");
        assert_eq!(measured.0, "dam_1_whole");
        assert!(
            e.rival_transform.is_some(),
            "the flow fit is remembered for the next check"
        );
        // 另一图层画在同一个轮廓上，所以它拟合出的变换落在这一帧的变换附近。
        let fitted = e.rival_transform.unwrap();
        assert!((fitted.scale - transform.scale).abs() < 0.05, "{fitted:?}");
        assert!(
            (fitted.tx - transform.tx).abs() < 25.0 && (fitted.ty - transform.ty).abs() < 25.0,
            "{fitted:?}"
        );
        // 而另一图层自己的外观在这一帧上不如已锁定图层：判图层的是外观，不是拟合成功。
        let seen = track::appearance(own.anchor.as_ref().unwrap(), &frame, transform, 1.0, &[])
            .unwrap()
            .expect("the locked layer is judged");
        assert!(
            measured.1.reference_correlation < seen.reference_correlation,
            "another layer must not correlate better than the one on screen: rival {:?}, own {seen:?}",
            measured.1
        );
        assert!(
            layer_wins(Some(seen), Some(&measured.1)),
            "the layer on screen keeps the lock"
        );
    }

    #[test]
    fn a_layer_check_that_cannot_fit_the_other_layer_keeps_the_locked_layer() {
        // 另一图层在这一帧上拟合不出来：这一帧是一张与它无关的图。`rival_by_flow` 返回 `None`，
        // 而 `layer_wins` 把「没测到」当成保持已锁定图层的理由 —— 而不是判另一图层胜。
        let mut e = layered_engine();
        let other = e.acquire("dam_1_whole").expect("the other layer loads");
        let frame = frame_of(
            &other.candidate.gray,
            Similarity {
                scale: 1.0,
                tx: -200_000.0,
                ty: -200_000.0,
            },
            opencv::core::Size::new(700, 660),
        );
        let measured = e
            .rival_by_flow(
                "dam_0_whole",
                &frame,
                1.0,
                &[],
                Similarity {
                    scale: 1.0,
                    tx: 0.0,
                    ty: 0.0,
                },
            )
            .unwrap();
        assert!(
            measured.is_none(),
            "a frame the other layer does not stand on is not measured"
        );
        assert!(
            e.rival_transform.is_none(),
            "a failed fit is not remembered"
        );
        let own = track::Appearance {
            reference_correlation: 0.4,
            reference_blocks: 300,
            ..Default::default()
        };
        assert!(layer_wins(Some(own), measured.as_ref().map(|(_, a)| a)));
    }

    #[test]
    fn a_map_without_a_second_layer_is_never_measured() {
        let mut e = Engine::with_candidates(vec![candidate(
            "blue-gate_1_whole",
            "blue-gate",
            1,
            textured(400, 400, 1),
        )]);
        let frame = frame_of(
            &textured(400, 400, 1),
            Similarity {
                scale: 1.0,
                tx: 0.0,
                ty: 0.0,
            },
            opencv::core::Size::new(400, 400),
        );
        assert!(
            e.rival_by_flow(
                "blue-gate_1_whole",
                &frame,
                1.0,
                &[],
                Similarity {
                    scale: 1.0,
                    tx: 0.0,
                    ty: 0.0
                }
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn forgetting_the_rival_drops_its_fit() {
        // 锁定丢了或换了之后，另一图层上一次拟合出的变换不再对应任何东西：下一次比较必须从
        // 已锁定图层当前的变换重新开始，而不是从上一张地图留下的那个开始。
        let mut e = layered_engine();
        let own = e.acquire("dam_0_whole").expect("the reference loads");
        let transform = Similarity {
            scale: 0.6,
            tx: 40.0,
            ty: 30.0,
        };
        let frame = frame_of(
            &own.candidate.gray,
            transform,
            opencv::core::Size::new(700, 660),
        );
        e.rival_by_flow("dam_0_whole", &frame, 1.0, &[], transform)
            .unwrap();
        assert!(e.rival_transform.is_some());
        e.forget_rival();
        assert!(e.rival_transform.is_none(), "the fit is gone");
    }

    #[test]
    fn a_layer_check_with_too_few_masked_blocks_keeps_the_locked_layer() {
        // 我方参考图纹理块太少：相关系数是缺失数据（0），而不是对另一图层有利的判决。
        let own_few = track::Appearance {
            reference_correlation: 0.0,
            reference_blocks: 12,
            ..Default::default()
        };
        let rival = track::Appearance {
            reference_correlation: 0.4,
            reference_blocks: 300,
            ..Default::default()
        };
        assert!(layer_wins(Some(own_few), Some(&rival)));
        // 反过来也一样：没有度量的对手不能获胜。
        let own = track::Appearance {
            reference_correlation: 0.5,
            reference_blocks: 300,
            ..Default::default()
        };
        let rival_few = track::Appearance {
            reference_correlation: 0.0,
            reference_blocks: 10,
            ..Default::default()
        };
        assert!(layer_wins(Some(own), Some(&rival_few)));
        // 两方都有度量时，仍然是高的那方获胜。
        let rival_hi = track::Appearance {
            reference_correlation: 0.9,
            reference_blocks: 300,
            ..Default::default()
        };
        assert!(!layer_wins(Some(own), Some(&rival_hi)));
        // 在余量之内，已锁定的图层保持不变：移动的帧上 0.153 对 0.240 并不是图层切换。
        let own_noisy = track::Appearance {
            reference_correlation: 0.153,
            reference_blocks: 41,
            ..Default::default()
        };
        let rival_noisy = track::Appearance {
            reference_correlation: 0.240,
            reference_blocks: 1310,
            ..Default::default()
        };
        assert!(layer_wins(Some(own_noisy), Some(&rival_noisy)));
    }
}
