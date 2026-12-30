# ArcRadar — 弧光猎人资源点位叠加层

只靠**截屏**和**离线地图数据**工作的资源点位叠加层：打开游戏内地图时，自动识别地图与楼层、对齐底图、把资源点位实时画在游戏地图上。

**不读游戏内存、不注入、不 hook、不模拟键盘鼠标、不打开游戏进程。**

| 地图全图 | 局部特写与事件面板 |
|---|---|
| ![地图全图](assets/screenshot-map.jpg) | ![局部特写与事件面板](assets/screenshot-layer.jpg) |

## 功能

- **自动识别地图**：打开游戏地图后自动判定是否在地图界面、当前是哪张图、哪个楼层、哪种界面布局（居中 / 贴边），不需要任何手动配置。
- **支持地图**：当前国服已开放的六张地图——大坝战场、太空港、掩埋废城、蓝门、星辰山、裂潮镇。
- **点位叠加**：资源点位按种类画在游戏地图上，同一格按优先级合并，鼠标悬停显示种类、名称、战利品区域与事件条件。点位来源为随数据包分发的离线点位文件（`data\cn\*.cn`）。
- **拖动 / 缩放跟随**：地图移动时逐帧跟踪，不重新做特征匹配。
- **种类筛选**：工具栏按类别（容器、地点、自然物、事件）开关，另有「全部 / 精简 / 默认」三套预设；点开一个类别可以逐个种类开关，每项带图标与它在当前楼层上的点数；每个种类后面用琥珀色写明它的事件点位是哪个事件带来的、各多少点，不分类别。展开「事件」类别时，种类列表下面还有一份本图事件一览：每个带来点位的事件一行，写明它带来哪些种类、各多少点，以及进行中、排期中还是未排期；点一行只打开该事件带来的种类。
- **事件悬浮窗**：`F8` 呼出的「本局事件与排期」悬浮窗，支持置顶锁定 / 解锁拖动、不透明度调节与事件关注提醒。
- **显示设置**：工具栏上的「大小」「不透明」逐档调图标大小与徽标不透明度，随配置保存。
- **识别状态**：地图打开而还没认出是哪张图时，工具栏显示「正在识别地图…」；找完所有参考图仍未匹配，或等得太久，显示「识别失败，可导出诊断」。
- **事件排期**：支持联网获取当前与即将开始的活动排期；断网时照常启动，只显示常驻点位。
- **诊断导出**：一键导出最近一帧截图、匹配报告、配置副本与日志尾部。

## 快速开始

1. 从 [Releases](../../releases) 下载最新版本并解压，保持 `arcradar-app.exe` 与 `data\` 在同一目录；或只取单文件版 `ArcRadar-single-<版本号>.exe`（数据包已附加在 exe 尾部，首次运行自动解到 `%LOCALAPPDATA%\ArcRadar\data-<摘要>`）。
2. 游戏以**无边框**或**窗口化全屏**运行；独占全屏下叠加层不可见。
3. 双击 `arcradar-app.exe`。首次运行会弹出一次性风险说明，点「确定」后开始工作。
4. 游戏里打开地图，点位自动出现。

> 程序没有数字签名。Windows 首次运行会显示「Windows 已保护你的电脑」：点「更多信息」→「仍要运行」。

## 使用

| 操作 | 默认 |
|---|---|
| 显示 / 隐藏叠加层 | `F9` |
| 呼出 / 隐藏「本局事件与排期」悬浮窗 | `F8` |
| 切换地图顶部筛选工具栏 | `F10` |
| 锁定 / 解锁事件悬浮窗（解锁后可拖动位置、点行切换关注） | `F7` |
| 切换预设（默认 → 全部 → 精简） | `F11` |

托盘图标右键菜单包含：「显示事件悬浮窗」「解锁移动位置」「不透明度」「关注事件」（控制悬浮窗，默认开启、锁定穿透，可按 `F7` 或托盘菜单解锁后拖动并点击事件行切换关注，关注事件在开始前按提醒分钟数通知），以及「显示状态」「导出诊断信息」「打开日志」「为什么看不到叠加层」「问题反馈」「退出」。

游戏以管理员身份运行时（WeGame 启动通常如此），Windows 只把热键送给同样以管理员身份运行的程序：ArcRadar 启动时会请求提权重启（UAC 确认一次）。不同意时仍可用托盘与工具栏，只是游戏窗口在前台时热键不生效。

## 配置

配置在 `%APPDATA%\ArcRadar\config.json`，日志在 `%LOCALAPPDATA%\ArcRadar\logs\`。常用项：

| 键 | 默认 | 说明 |
|---|---|---|
| `monitor` | `1` | 显示器序号，1 = 主显示器 |
| `cell` | `26.0` | 合并格边长（界面像素） |
| `icon_scale` | `1.0` | 图标大小倍数（0.6–2.0），在地图上方工具栏的「大小」上逐档调 |
| `badge_alpha` | `1.0` | 徽标不透明度（0.2–1.0），在地图上方工具栏的「不透明」上逐档调 |
| `max_markers` | `700` | 最多绘制的格数 |
| `use_cn_schedule` | `true` | 是否联网拉取活动事件排期 |
| `events` | `[]` | 手动指定的事件名，与排期取并集 |
| `kinds` | `{}` | `"类别/子类别"` → 开关，覆盖种类默认值 |
| `presets` | 内置三套 | 预设：`默认` / `全部` / `精简` |
| `hotkeys` | 见上表 | `toggle_overlay` / `toggle_panel` / `cycle_preset` / `toggle_event_hud` |
| `event_hud` | 见说明 | 事件悬浮窗：`position`（`[x, y]` 或 `null`）、`opacity`（0.3–1.0，默认 0.85）、`remind_minutes`（1–30，默认 5）、`followed`（关注事件规范名列表） |
| `log_level` | `"info"` | 日志级别 |

命令行：`--export-diagnostics` 导出诊断，`--help` 列出全部参数。

## 工作原理

1. **捕获**：DXGI Desktop Duplication 取桌面帧（失败时回退 GDI），地图关闭时只以 5 Hz 探测一小块区域。
2. **门控**：在图例标题带与图标列上做两个像素统计，判定地图是否打开。
3. **布局与面板**：每帧检测图例、任务面板与地图底图可见范围。
4. **锁定**：对当前地图楼层跑 SIFT 特征匹配，解出参考图到屏幕的缩放与平移。
5. **跟踪**：地图拖动 / 缩放时用光流逐帧更新变换，不再匹配；可信度不够时丢弃变换并重新锁定。
6. **绘制**：把点位投影到屏幕，用 Direct2D 画到 DirectComposition 叠加层上。

数据包（`data\`）里是预先算好的参考图、SIFT 特征、种类表与离线点位文件，运行时不再下载参考图；只有事件排期需要联网。

点位文件与随包数据文件的对应关系：

- `data\cn\*.cn`：离线点位文件，坐标与参考图同一坐标系。它不联网、不刷新，随 Release 数据包版本更新。
- `data\kinds.json`、`data\ref\*.json|.jpg|.feat|.corner`：种类表与参考图及其特征数据。
- `data\manifest.json`：数据包清单（仅列出白名单内的数据文件及 SHA-256）。

点位数据文件 `data/cn/*.cn` 随 Release 数据包分发，公开仓库不包含点位生成脚本与离线点位数据。

## 从源码构建

环境：Windows 11 x64、MSVC Build Tools 2022（含 CMake 与 VC.Llvm.Clang 组件）、Windows 11 SDK、NASM、Rust 1.100+、Python 3.10+。

```powershell
# 1. 构建静态 OpenCV 4.14（安装到 <仓库根>\.toolchain\opencv，src\.cargo\config.toml 已指向它）
#    先把 OpenCV 4.14 源码放到 .toolchain\src\opencv
tools\build_opencv.cmd .toolchain\src\opencv .toolchain\opencv .toolchain\build

# 2. 构建程序
cd src
cargo build --release -p arcradar-app

# 3. 构建参考图与种类表（需要 numpy 与 opencv-python-headless；会按 --tile-base 下载参考图瓦片）
#    --tile-base 指定瓦片服务的基础 URL（默认空，此时直接使用内置的瓦片路径模板）。
python tools\pack.py --out data --tile-base https://<你的瓦片服务域名>

# 4. 打包发行 zip 与单文件版（需要先用点位数据包准备 data\cn\*.cn）
powershell -ExecutionPolicy Bypass -File tools\make_zip.ps1
python tools\make_single.py
```

`src\.cargo\config.toml` 里的路径都相对仓库根目录；clang / libclang 不在默认位置时，用环境变量 `LIBCLANG_PATH` / `CLANG_PATH` 覆盖。

打包完成后可用 `python tools\verify_release_artifacts.py --zip <zip路径> --single <单文件exe路径>` 校验发行包内只有白名单数据文件与随包许可文件。

测试：`cd src && cargo test --workspace`。

## 目录结构

```
src/                  Rust 源码（arcradar-core 识别引擎、arcradar-app 捕获/叠加层/外壳）
tools/                参考图与种类表打包、zip 与单文件打包、发行包校验、图标收集与 OpenCV 构建脚本
assets/               界面效果图
docs/                 说明文档（docs/KINDS.md 点位种类表）
GLOSSARY.md           术语表
```

## 问题反馈与隐私

- 遇到兼容性或识别问题，请通过 GitHub Issues 反馈（见 `SECURITY.md` 与问题模板）。
- **上传诊断包或截图前，请先检查并遮盖截图中的 `openid[...]` 个人账号标识**，以及其它可能暴露个人身份的文字。

## 声明

- 本工具为非官方社区作品，与 Embark Studios 及腾讯无关。地图与游戏内名称版权归 Embark Studios 所有。
- 活动排期为外部服务提供的参考信息，以游戏内实际情况为准。
- 图标字形来自 [game-icons.net](https://game-icons.net)，按 CC BY 3.0 使用（个别作者 CC0）；作者与逐个图标的出处见随包 `CREDITS-icons.txt` 与 `src/arcradar-app/assets/icons/CREDITS.txt`。
- 第三方代码组件许可与署名见 `THIRD_PARTY_NOTICES.txt` 与随包 `LICENSE-game-icons.txt`。
- 本工具只读取屏幕像素与离线数据包，不读取或修改游戏进程的任何内存，运行时也不访问游戏文件。使用第三方工具可能受游戏服务条款约束，请自行判断是否使用。

## 许可证

本软件源码采用 [GNU General Public License v3.0](LICENSE)（GPL-3.0-only）开源许可，对玩家个人完全免费。

- 你可以自由使用、复制、研究和修改本软件。
- 如果你修改后对外分发（包括打包传播），分发版本也必须采用 GPL-3.0 并公开对应的完整源代码。
- 第三方组件仍按其各自原有许可证授权（OpenCV 与 Rust 依赖的许可文本见 `THIRD_PARTY_NOTICES.txt`）；图标字形按 CC BY 3.0 使用（见随包 `CREDITS-icons.txt` 与 `LICENSE-game-icons.txt`）。
