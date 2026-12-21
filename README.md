# ArcRadar — 弧光猎人国服资源雷达

只靠**截屏**和**离线地图数据**工作的资源点位叠加层：打开游戏内地图时，自动识别地图与楼层、对齐底图、把资源点位实时画在游戏地图上。

**不读游戏内存、不注入、不 hook、不模拟键盘鼠标、不打开游戏进程。**

![演示](assets/demo.gif)

| 地图全图 | 单个区域 |
|---|---|
| ![地图全图](assets/screenshot-map.jpg) | ![单个区域](assets/screenshot-layer.jpg) |

## 功能

- **自动识别地图**：打开游戏地图后自动判定是否在地图界面、当前是哪张图、哪个楼层、哪种界面布局（居中 / 贴边），不需要任何手动配置。
- **点位叠加**：资源点位按种类画在游戏地图上，同一格按优先级合并，鼠标悬停显示种类、名称、战利品区域与事件条件。点位只有一份来源：随数据包分发的**国服点位**（`data\cn\*.cn`）。
- **拖动 / 缩放跟随**：地图移动时逐帧跟踪，不重新做特征匹配。
- **种类筛选**：工具栏按类别（容器、地点、自然物、活动物件）开关，另有「全部 / 精简 / 默认」三套预设。
- **事件排期**：联网拉取国服官方工具页的公开接口，只显示当前地图模式下的专属点位；断网时照常启动，只显示常驻点位。
- **纯资料模式**：不截屏、不叠加，只看数据和事件。
- **诊断导出**：一键导出最近一帧截图、匹配报告、配置副本与日志尾部。

## 快速开始

1. 从 [Releases](../../releases) 下载最新版本并解压，保持 `arcradar-app.exe` 与 `data\` 在同一目录；或只取单文件版 `ArcRadar-single-<版本号>.exe`（数据包已附加在 exe 尾部，首次运行自动解到 `%LOCALAPPDATA%\ArcRadar\data-<摘要>`）。
2. 游戏以**无边框**或**窗口化全屏**运行；独占全屏下叠加层不可见。
3. 双击 `arcradar-app.exe`。首次运行会弹出一次性说明：「是」开叠加层，「否」进纯资料模式。
4. 游戏里打开地图，点位自动出现。

> 程序没有数字签名。Windows 首次运行会显示「Windows 已保护你的电脑」：点「更多信息」→「仍要运行」。

## 使用

| 操作 | 默认 |
|---|---|
| 显示 / 隐藏叠加层 | `F9` |
| 切换事件面板 | `F10` |
| 切换预设（默认 → 全部 → 精简） | `F11` |
| 纯资料模式 | `Ctrl+Shift+F9` |

托盘图标右键：仅显示数据、显示状态、导出诊断信息、打开日志、退出。

游戏以管理员身份运行时（WeGame 启动通常如此），Windows 只把热键送给同样以管理员身份运行的程序：ArcRadar 启动时会请求提权重启（UAC 确认一次）。不同意时仍可用托盘与工具栏，只是游戏窗口在前台时热键不生效。

## 配置

配置在 `%APPDATA%\ArcRadar\config.json`，日志在 `%LOCALAPPDATA%\ArcRadar\logs\`。常用项：

| 键 | 默认 | 说明 |
|---|---|---|
| `monitor` | `1` | 显示器序号，1 = 主显示器 |
| `cell` | `26.0` | 合并格边长（界面像素） |
| `max_markers` | `700` | 最多绘制的格数 |
| `show_datamined` | `true` | 是否显示批量点位 |
| `use_cn_schedule` | `true` | 是否联网拉取国服事件排期 |
| `events` | `[]` | 手动指定的事件名，与排期取并集 |
| `kinds` | `{}` | `"类别/子类别"` → 开关，覆盖种类默认值 |
| `presets` | 内置三套 | 预设：`默认` / `全部` / `精简` |
| `hotkeys` | 见上表 | `toggle_overlay` / `toggle_panel` / `cycle_preset` / `toggle_pure_data` |
| `pure_data` | `false` | 纯资料模式 |
| `log_level` | `"info"` | 日志级别 |

命令行：`--pure-data` 直接进纯资料模式，`--export-diagnostics` 导出诊断，`--help` 列出全部参数。

## 工作原理

1. **捕获**：DXGI Desktop Duplication 取桌面帧（失败时回退 GDI），地图关闭时只以 5 Hz 探测一小块区域。
2. **门控**：在图例标题带与图标列上做两个像素统计，判定地图是否打开。
3. **布局与面板**：每帧检测图例、任务面板与地图底图可见范围。
4. **锁定**：对当前地图楼层跑 SIFT 特征匹配，解出参考图到屏幕的缩放与平移。
5. **跟踪**：地图拖动 / 缩放时用光流逐帧更新变换，不再匹配；可信度不够时丢弃变换并重新锁定。
6. **绘制**：把点位投影到屏幕，用 Direct2D 画到 DirectComposition 叠加层上。

数据包（`data\`）里是预先算好的参考图、SIFT 特征与点位，运行时不再下载参考图；只有事件排期需要联网。

点位只有一份来源，在数据包里离线读取：

- `data\cn\*.cn`：国服点位，坐标与参考图同一坐标系。它不联网、不刷新，随数据包版本更新。

## 从源码构建

环境：Windows 11 x64、MSVC Build Tools 2022（含 CMake 与 VC.Llvm.Clang 组件）、Windows 11 SDK、NASM、Rust 1.100+、Python 3.10+。

```powershell
# 1. 构建静态 OpenCV 4.14（安装到 <仓库根>\.toolchain\opencv，src\.cargo\config.toml 已指向它）
#    先把 OpenCV 4.14 源码放到 .toolchain\src\opencv
tools\build_opencv.cmd .toolchain\src\opencv .toolchain\opencv .toolchain\build

# 2. 构建程序
cd src
cargo build --release -p arcradar-app

# 3. 构建数据包（需要 numpy 与 opencv-python-headless；会下载参考图瓦片）
python tools\pack.py --out data

# 4. 打包
powershell -ExecutionPolicy Bypass -File tools\make_zip.ps1
python tools\make_single.py
```

国服点位的来源与打包：

- `data\cn\*.cn` 由离线的转换工具生成，不随仓库分发。格式定义在 `tools\cn_format.py`：坐标按格量化后与一个常量异或、种类换成种类表下标，仓库里的文件不能被直接当点位表用。改 `docs/KINDS.md` 的种类表后必须重新生成这些文件，否则程序读入时会因指纹不符而报错。

`src\.cargo\config.toml` 里的路径都相对仓库根目录；clang / libclang 不在默认位置时，用环境变量 `LIBCLANG_PATH` / `CLANG_PATH` 覆盖。

测试：`cd src && cargo test --workspace`。

## 目录结构

```
src/arcradar-core/    识别引擎：门控、布局、面板、锁定、跟踪、点位、事件、配置
src/arcradar-app/     捕获、叠加层、渲染、工具栏、托盘、热键、日志、诊断、打包
reference/python-prototype/arcradar/   算法原型（Python + OpenCV），打包工具复用其瓦片拼接与地图定义
tools/                数据包构建、国服点位打包、图标收集、zip 与单文件打包、OpenCV 构建脚本
docs/KINDS.md         点位种类表
GLOSSARY.md           术语表
```

## 声明

- 地图底图几何取自公开瓦片；点位数据为国服点位。
- 事件排期来自腾讯官方工具页的公开接口。
- 图标字形来自 [game-icons.net](https://game-icons.net)，按 CC BY 3.0 使用（个别作者 CC0）；作者与逐个图标的出处见 `src/arcradar-app/assets/icons/CREDITS.txt`。
- 《ARC Raiders》及其相关内容版权归 Embark Studios / 腾讯所有。本项目是第三方工具，与二者无关。
- 本工具只读取屏幕像素与离线数据包，不读取或修改游戏进程的任何内存，运行时也不访问游戏文件。使用第三方工具可能受游戏服务条款约束，请自行判断是否使用。

## 许可证

[MIT](LICENSE)
