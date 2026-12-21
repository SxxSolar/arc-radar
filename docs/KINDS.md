# 点位种类表

v1 范围（containers / locations / nature / events 四个类别）的全部种类：中文名、绘制优先级、默认开关、颜色。任务点位（101 个子类别）和 ARC 出没点（23 个）不在 v1 范围，不在此表。

- **种类**由 `(category, subcategory)` 一对标识；`antenna` 同时出现在 `events` 和 `locations` 里，是两个种类。
- **优先级**：数字小者胜出，同一屏幕格只留一个。沿用原型的 0–10（0 = 撤离点，10 = 普通容器 / 植物 / 活动物件）。
- **依据**说明名字从哪来：`已有` = 原型 `names.py` 里已有；`官方物品表` = 国服 `getWikiItemList` 里的物品名；`暂译` = 按英文 `subcategory` 或 `instanceName` 译的，没有官方出处，要和国服客户端核对。
- 共 83 个种类。`names.py` 目前仍是原表 48 条，实现阶段按本表改：46 条沿用；`lemon`、`olives` 两个键在数据里不存在，计划改成 `lemons`、`olive`；计划新增 35 个，其中 31 个暂译、4 个有官方或已有译名可依。

## containers（容器）

| subcategory | 中文名 | 优先级 | 默认 | 颜色 | 依据 |
|---|---|---|---|---|---|
| `security_breach` | 保险柜 | 2 | 开 | #ff7ad9 | 已有 |
| `weapon_case` | 武器箱 | 3 | 开 | #ffd23f | 已有 |
| `combat_supplies` | 战斗补给 | 4 | 开 | #c0a0ff | 已有 |
| `utility_crate` | 手雷筒 | 4 | 开 | #ff9f43 | 已有 |
| `med_crate` | 医疗箱 | 4 | 开 | #4dd2ff | 已有 |
| `ammo_crate` | 弹药箱 | 5 | 开 | #ffa94d | 已有 |
| `raider_cache` | 奇袭者箱 | 6 | 开 | #f1f3f5 | 已有 |
| `frozen_raider_cache` | 冰封的奇袭者箱 | 6 | 开 | #bfe9ff | 已有 |
| `hurricane_cache` | 飓风物资箱 | 6 | 关 | #9ad0ff | 已有 |
| `breachable_container` | 可破坏容器 | 8 | 关 | #b197fc | 已有 |
| `android` | 仿生机器人 | 8 | 关 | #b8c0ff | 暂译 |
| `arc_courier` | ARC 信使 | 8 | 关 | #7fd1c7 | 暂译 |
| `arc_probe` | ARC 探测器 | 8 | 关 | #7fb2ff | 暂译 |
| `arc_husk` | ARC 残骸 | 8 | 关 | #9fb3c8 | 暂译 |
| `baron_husk` | “男爵”残骸 | 8 | 关 | #d0a3c8 | 暂译 |
| `deforester_husk` | “伐木者”残骸 | 8 | 关 | #a8c9a3 | 暂译 |
| `rocketeer_husk` | “火箭手”残骸 | 8 | 关 | #ffb07a | 暂译（单位名取自官方物品表） |
| `wasp_husk` | “黄蜂”残骸 | 8 | 关 | #e8d44d | 暂译（官方物品表里「黄蜂」「马蜂」各有一组，哪个对应 Wasp 未确认） |
| `locker` | 储物柜 | 9 | 关 | #ced4da | 已有 |
| `computer` | 电脑 | 9 | 关 | #74c0fc | 已有 |
| `car` | 车辆后备箱 | 9 | 关 | #adb5bd | 已有 |
| `suitcase` | 手提箱 | 9 | 关 | #dee2e6 | 已有 |
| `bag` | 背包 | 9 | 关 | #dee2e6 | 已有 |
| `basket` | 果篮 | 9 | 关 | #ffd8a8 | 已有 |
| `kitchen_cabinet` | 厨房橱柜 | 9 | 关 | #e9ecef | 已有 |
| `drawers_cabinets` | 抽屉柜 | 9 | 关 | #adb5bd | 已有 |
| `box` | 箱子 | 9 | 关 | #c9b38f | 暂译 |
| `electrical_container` | 电气柜 | 9 | 关 | #f2d16b | 暂译 |
| `industrial_container` | 工业集装箱 | 9 | 关 | #b0b7bf | 暂译 |
| `base_container` | 容器 | 10 | 关 | #868e96 | 已有 |

## locations（地点）

| subcategory | 中文名 | 优先级 | 默认 | 颜色 | 依据 |
|---|---|---|---|---|---|
| `extraction` | 撤离点 | 0 | 开 | #35e06a | 已有 |
| `hatch` | 奇袭者暗门 | 0 | 开 | #35e06a | 已有 |
| `mast_lift` | 升降机 | 0 | 开 | #4cc9f0 | 已有（2026-12-15 用户反馈「与撤离点太像」→ 改成蓝色圆徽章，不再用白底绿环的出口样式） |
| `locked_room` | 上锁的房间 | 1 | 开 | #ff4d4d | 已有 |
| `supply_station` | 补给呼叫站 | 7 | 开 | #7cffb2 | 已有 |
| `field_depot` | 前线仓库 | 7 | 开 | #ffbc13 | 已有 |
| `field_crate` | 前线仓库箱子 | 8 | 关 | #d9a441 | 已有 |
| `fuel-cell` | 能量电池 | 8 | 开 | #ffe066 | 已有（古代要塞地窖解密电池，11 个刷新点里每局 3 个有货；2026-12-15 用户反馈「必须点全部才显示」→ 改为默认开） |
| `breach_room` | 破拆房间 | 8 | 关 | #ff8787 | 已有 |
| `button` | 按钮 | 8 | 关 | #ffa8a8 | 已有 |
| `emergency_shelter` | 应急避难所 | 8 | 关 | #63e6be | 暂译 |
| `mountaineers_detector` | 登山者探测器 | 8 | 关 | #ffe8cc | 暂译 |
| `zipline` | 滑索 | 9 | 关 | #66d9e8 | 已有 |
| `player_spawn` | 出生点 | 9 | 关 | #495057 | 已有 |
| `metro_entrance` | 地铁入口 | 9 | 关 | #99e9f2 | 暂译 |
| `metro_station` | 地铁站 | 9 | 关 | #7cc4f5 | 暂译 |
| `gondola_landing` | 缆车落点 | 9 | 关 | #91a7ff | 暂译 |
| `raider_camp` | 奇袭者营地 | 9 | 关 | #9aa5b1 | 暂译 |
| `antenna` | 天线 | 9 | 关 | #ffc078 | 暂译 |

## nature（自然物）

| subcategory | 中文名 | 优先级 | 默认 | 颜色 | 依据 |
|---|---|---|---|---|---|
| `great-mullein` | 大毛蕊花 | 10 | 关 | #ffe066 | 已有 |
| `agave` | 龙舌兰 | 10 | 关 | #8ce99a | 已有 |
| `apricot` | 杏子 | 10 | 关 | #ffc078 | 已有 |
| `candleberries` | 烛莓 | 10 | 关 | #ff8787 | 已有 |
| `fertilizer` | 肥料 | 10 | 关 | #a68a64 | 已有 |
| `moss` | 苔藓 | 10 | 关 | #94d82d | 已有 |
| `mushroom` | 蘑菇 | 10 | 关 | #e599f7 | 已有 |
| `prickly-pear` | 仙人果 | 10 | 关 | #69db7c | 已有 |
| `roots` | 根茎 | 10 | 关 | #c9a26b | 已有 |
| `lemons` | 柠檬 | 10 | 关 | #fff3bf | 官方物品表（原键名 `lemon`） |
| `olive` | 橄榄 | 10 | 关 | #a9e34b | 官方物品表（原键名 `olives`） |

## events（活动物件）

| subcategory | 中文名 | 优先级 | 默认 | 颜色 | 依据 |
|---|---|---|---|---|---|
| `locked_gate_key` | 上锁大门钥匙 | 6 | 关 | #ff5c8a | 已有（事件表「上锁的大门」） |
| `bunker` | 地堡 | 8 | 关 | #d9c27a | 已有（事件表「隐藏地堡」） |
| `assessor` | 评估者 | 10 | 关 | #ffa94d | 已有 |
| `dig_spot` | 挖掘点 | 10 | 关 | #fcc419 | 已有 |
| `frigate_cargo` | 护卫舰货物 | 10 | 关 | #74c0fc | 已有 |
| `security_camera` | 监控摄像头 | 10 | 关 | #fa5252 | 已有 |
| `ship_model` | 船模 | 10 | 关 | #4dabf7 | 已有 |
| `snow_pile` | 雪堆 | 10 | 关 | #e7f5ff | 已有 |
| `harvester` | 收割者 | 10 | 关 | #ff9f59 | 已有（事件表「收割者」） |
| `mine` | 地雷 | 10 | 关 | #f06595 | 官方物品表（爆炸地雷 / 毒气地雷 / 电击地雷） |
| `antenna` | 天线 | 10 | 关 | #ffb86b | 暂译 |
| `bird` | 鸟巢 | 10 | 关 | #9be7c4 | 暂译 |
| `calibrated_transmitter` | 校准发射器 | 10 | 关 | #6ee7b7 | 暂译 |
| `car_alarm` | 车辆警报 | 10 | 关 | #ff6b6b | 暂译 |
| `carrier_hatch` | 航母舱门 | 10 | 关 | #8cc8ff | 暂译 |
| `drop_in_loot` | 空投战利品 | 10 | 关 | #ffd43b | 暂译 |
| `emperor_payload` | “皇帝”载荷 | 10 | 关 | #d98cf0 | 暂译 |
| `flash_freeze` | 急冻 | 10 | 关 | #a5d8ff | 暂译 |
| `piano` | 钢琴 | 10 | 关 | #d0bfff | 暂译 |
| `puzzle_button` | 谜题按钮 | 10 | 关 | #ffc9c9 | 暂译 |
| `snow_dig_spot` | 雪中挖掘点 | 10 | 关 | #d0ebff | 暂译 |
| `snowblind_dig_spot` | 雪盲挖掘点 | 10 | 关 | #c5f6fa | 暂译 |
| `snowblind_snow_pile` | 雪盲雪堆 | 10 | 关 | #e3fafc | 暂译 |

## 备注

- `mine`（地雷）594 行全在蓝门，其中 72 行带事件条件（位 0，或位 13 = 蓝门的「上锁的大门」）。
- `snowblind_dig_spot`（818 行）和 `snowblind_snow_pile`（54 行）全在彭多拉山口，用位 18。位 18 的候选是 Snowblind 或 Ceasefire（彭多拉山口在公开事件列表里的四个事件中，ARC Frigate = 位 16、Redirection = 位 17 已映射），未确认；掩码位未映射，保留显示并记日志；这两类默认关。
  - 2026-12-20 复核：公开排期接口里 Snowblind 与 Ceasefire 都在彭多拉山口，但事件位映射取不到（4 个候选表名都是 HTTP 500），所以仍无法确定位 18 是哪一个。
  - 国服排期（`getMapEventList`，2026-12-20 21:22 实测 `voteCounting: false`、6 个 ongoing + 82 个 upcoming）**覆盖 6 张图，独缺 FrozenTrail（彭多拉山口）**。所以即使映射了位 18，国服排期也永远判不出该事件，这两类只会按「已知但未在进行」被隐藏 —— 而它们默认关，玩家要手动打开才会看到。当前不映射（始终显示、记一次日志）不会让玩家少看到任何东西。
  - 结论：位 18 维持不映射。要改需要公开的事件位映射，或在彭多拉山口的实际对局里核对这两类只在哪个事件出现。
- `antenna` 在两个类别里都叫「天线」：`events` 下 8 行全在太空港（掩码是位 0，或位 9 = 隐藏地堡），`locations` 下 1 行在蓝门。种类以 `(category, subcategory)` 区分。
- ARC 残骸类容器（`android`、`arc_courier`、`arc_husk`、`arc_probe`、`baron_husk`、`deforester_husk`、`rocketeer_husk`、`wasp_husk`）合计 3,992 行，77% 是批量点位，默认关。
- 官方物品表里的 ARC 单位叫法：`rocketeer` 有「“火箭手”引擎」「火箭手模型」；`wasp` 有「“黄蜂”引擎」「“马蜂”引擎」两组，条目里没有字段说明哪个是 Wasp；`arc_courier`、`arc_probe`、`android`、`baron_husk`、`deforester_husk` 在物品表里找不到对应单位名。
- 默认开的 15 个种类全部是已有译名。2026-12-15：`locations/fuel-cell` 由默认关改为默认开（用户实测反馈：常规解密材料必须点「全部」才显示）。
