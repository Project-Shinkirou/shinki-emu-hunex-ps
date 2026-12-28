# Shinki HuneX PS

**兼容性：`playable`（可玩）** · ULJM-05889 日版 1.00 · Windows x64

ShinkiEMU ABI v4 原生 PSP 核心。静态审计通过，六条代表路线已在不同开发构建中走到片尾并返回标题。此评级不代表完整验收。支持直接读取原版加密 `ALLPAC.MRG`（配合用户本地 `key.toml` 与 `spcode.dat` / `allpac.cpk` 按需内存解密并校验 HMAC-SHA1）以及明文 `ALLPAC.MRG`；仓库不内置任何商业游戏素材、密钥或 S-box 数据。

**只读资源浏览** 支持 `shinki.emu.vfs` v1。浏览会话以游戏根目录或宿主授权的文件树打开 `parts.mrg`、`voice.mrg`、`voice2.mrg`、`bgm.afs`、`vse.afs` 和 `se.acx`，提供按范围读取、部件 PNG 与声音 PCM WAV 转换。多图部件按原顺序纵向排列。浏览器不启动游戏、不打开音频设备、不使用外部 FFmpeg，也不挂载 ALLPAC。

运行 `cargo test --locked --lib vfs::tests` 可检查合成样本。将 `SHINKI_TEST_HUNEX_ROOT` 指向本地游戏目录并追加 `-- --include-ignored --nocapture` 可抽查真实资源银行。

**独立存档（源码版）**：剧情中按 `A` 打开菜单，选择保存或读取。上下选槽，左右翻页，按 `X` 打开确认框，左右切换 YES/NO，`Z` 取消。也可从标题的「つづきから」读档。普通页和 Quick 页支持手动保存，Auto 页保留最近八个脚本自动存档点，只能读取。

存档位于 `.shinki/hunex-ps/<游戏 ID>/memory-<脚本指纹>.bin`。游戏 ID 优先使用光盘 `PARAM.SFO` 的 `DISC_ID`，缺失时使用 `HXPS-` 加脚本指纹。首次保存时导入匹配的旧 `.hxs`，不改写旧文件。请备份整个目录。

文件保存游戏提交给 PSP 前的内存区（`0x46C00` 字节），包含系统进度和 80 个槽位。背景音乐从头播放，动画重新计时，不写附加文件。此文件不是 PSP 记忆棒的 `DATA.BIN`，不能直接交给 PPSSPP。尚未逐字段验证所有设置、特效和回看数据。

## 画面输出

游戏逻辑坐标固定为 480×270。原版 480×272 贴图从上下各裁一行。支持 GPU 场景的原生 Manager 可在打开时请求更高渲染尺寸，例如 3840×2160。核心在目标画布重新合成背景、立绘、标题、日历和对话框，指针按同一视口反变换，黑边不响应点击。

可复用的贴图按资源注册，具体放大算法由 Manager 的资源滤镜决定。字形、视频、存档界面以及需要 CPU 像素的淡化和震屏效果不参与素材超分。没有 GPU 服务、宿主拒绝创建目标或使用 Web 版本时，保留原生 CPU 输出。仅请求更大的窗口尺寸不能验证资源超分。

## 本地运行

使用 Rust 2024 和 Python 3.11+。桌面端默认使用支持 ATRAC3plus、H.264 的 FFmpeg。运行时资源目录为包含 `allpac.hed`、`parts.hed` 等文件的 `USRDIR`，`INSDIR/ALLPAC.MRG` 放在同级，或按 Manager 扁平导入布局放在资源根下。

- **读取原版加密 `ALLPAC.MRG`**：使用本仓库自带的提取工具从自备同版明文 ELF 生成私有 `key.toml`，将其放到游戏目录根或 `USRDIR` 下（或在 Manager 核心设置中通过 `key_file` 选择），核心运行时按需内存解密并通过 `allpac.cpk` 校验完整性，不改写原始文件。
- **读取明文 `ALLPAC.MRG`**：自动识别明文头部，无需提供 `key.toml`。

```powershell
# 1. 从自备同版明文 ELF 提取本地私有 key.toml（不上传）
cargo run --locked --release -- extract-key <ULJM05889_ELF> <game>/key.toml

# 2. 运行测试与构建核心
cargo test --locked
cargo build --locked --release --lib --features dynamic-plugin-export
$env:SHINKI_EMU_FFMPEG = (Get-Command ffmpeg.exe).Source
shinki-emu-headless run --core target/release/shinki_emu_hunex_ps.dll --game-dir $game --audio-device nullaudiodevice --frames 180 --capture-frame 120 --output $out
```

使用与 CoreKit `d6606c3` 兼容的运行器。开机标志和演示影片可按 `X` 跳过，在「Press START button」画面按 `Enter` 进入标题菜单。`X` 确认，`Z` 取消，`A` 打开故事菜单，按住 `E` 快进。剧情选项初始没有焦点，先按下方向键选中首行，或按上方向键选中末行，再按 `X` 确认。触控可直接点选。

独立运行器可以直接打开资源目录；Manager 的 PSP 预识别只接受部分介质布局，可能在调用核心前拒绝扁平目录。

## 覆盖审计

```powershell
cargo run --locked --release --example audit_scenes -- $usrdir $allpac $elf
cargo run --locked --release --example route_graph -- $usrdir $allpac $elf
cargo run --locked --release --example audit_vm -- $usrdir
```

前两项从自备同版 ELF 读取脚本编号表，分别统计指令和检查静态跳转、推导选择与条件。第三项从初始场景逐组执行 VM，登记事件并通过选项控制器选择，不播放音画或写入存档。**这些工具不能证明实际通关。**

| Windows x64 检查 | 结果 |
|---|---|
| 真实脚本 | 55 个场景、330,707 条记录，Z 系列按前两字节归组后共 54 类 |
| 静态跳转 | 133 个显式目标均落在记录边界 |
| 零初值 VM | 88 组输入与静态推导逐组相符，返回脚本 2040、3040、4070、5050、6070、7070 |
| 原生无头实测 | 不同开发构建中，六组代表输入均播出片尾并返回标题；未验证冷启动解锁和双向存档 |
| 宿主交互 | 实测指针撤销、暂停恢复、手柄、按键、帧节拍、菜单命令、取消及关闭 |

## 生产包与 CI

仓库通过 [CoreKit 标准工作流](.github/workflows/ci.yml) 调用 .shinki/core-ci.py，使用锁定的 Cargo 依赖、依赖闭包、包校验和统一发布流程。发布目标为 Windows x64、Linux x64、macOS arm64 和 x64、Android arm64 和 x64 的独立核心包，以及 iOS arm64 和 OpenHarmony arm64 的组装输入。后两者需要另外组装到 Manager 并签名。构建成功不代表设备运行验证通过。

桌面版使用 SHINKI_EMU_FFMPEG 指向外部播放器。移动端在进程内使用 rust_h264 和 libatrac 解码 PSP 影片、音乐和语音。可在桌面构建中使用 portable-media 特性验证相同的解码路径。Web 端尚缺文件系统、线程和宿主适配。

```powershell
cargo test --locked --lib --features portable-media
$env:HUNEX_TEST_MOVIE = Join-Path $game 'USRDIR/MOVIE/logo.pmf'
cargo test --locked --lib --features portable-media decodes_psp_movie -- --ignored --nocapture
```

## 许可

自有代码采用 [GPL-3.0-only](LICENSE)。ABI 和会话代码部分改编自 [ShinkiEMU Tilefix](https://github.com/Project-Shinkirou/ShinkiEMU/tree/main/Source/Examples/shinki-emu-tilefix)，保留 MIT OR Apache-2.0 标识。资源读取复用 [knife-core](https://github.com/WorkingWarrior/knife) 的 MZP/MZX 和 [RoukakuEngine](https://github.com/Project-Shinkirou/RoukakuEngine) 的媒体库；未使用 HD 虚拟机。第三方组件保留原许可。