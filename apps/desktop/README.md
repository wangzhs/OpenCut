# 魔法消音

Built with [GPUI](https://www.gpui.rs).

## Windows 安装

在仓库的 Actions 中打开最近一次成功的 **Magic Mute Windows installer**，下载 `magic-mute-windows-x64` 并解压，双击「魔法消音-安装包.exe」。安装后可从桌面或开始菜单打开「魔法消音」，运行时任务栏显示同一枚紫色消音图标。通过 Windows 的已安装应用卸载时，两个快捷方式都会移除。

安装包适用于 Windows 10（1903 或更新版本）和 Windows 11 的 x64 系统，随包提供 FFmpeg、whisper.cpp 和多语言 Whisper Small。模型约 465 MiB，安装完成后可以离线查找关键词、试听和导出。安装器将程序和内置依赖放入当前用户的本地应用目录。卸载后词表和转录缓存仍保存在用户配置及缓存目录中。

在 Windows 上本地打包时，可从另一台电脑拷贝完整的 `ggml-small.bin`。将它放到仓库的 `target/keyword-mute-model/ggml-small.bin`，或启动打包脚本时传入模型路径。

```powershell
pwsh -File .\apps\desktop\windows\package.ps1 -ModelPath 'D:\模型\ggml-small.bin'
```

打包脚本按 SHA-256 校验本地模型，并将它放入安装包。本地模型缺失且未指定路径时，脚本将校验通过的下载保存到 `target/keyword-mute-model/`，供下次打包复用。Windows 用户只需要安装包。模型文件保存在构建目录中，无需加入 Git。

重新打包前，用 `cargo build --locked --release -p opencut-desktop` 生成带图标的程序。默认打包只生成安装文件。CI 在独立 Windows 环境中使用 `-VerifyInstallation` 安装后检查快捷方式，并验证卸载。

## 关键词消音

桌面端按三步打开操作页面：

1. **导入素材。** 选择带音轨的视频或单独的音频，导入成功后自动进入关键词页面。「移除素材」返回导入页面，保留原文件、词表和已完成的转录缓存。当前支持音视频流从零时刻开始的素材，识别与导出使用第一条音轨。
2. **添加关键词。** 每框填一个词，点「再加一个」继续添加。点击「查找并消音」，在本机识别或复用已有转录，自动应用能定位到词边界的命中。需要复核的命中保留原声。上一次保存的词表会自动填入。
3. **试听并导出。** 点命中可直接播放，命中列表按句子分卡片，完整句子只显示一次。点「听整句原声」或「听整句消音」可从句首播放到句尾，直接对照已应用的消音。卡片内的每个词各自显示时间并可试听，选中后只在原句高亮本次命中的位置。用「原声 / 消音」对比效果。含需复核项的句子优先显示，其次是含其他未勾选项的句子，最后是其余句子。点击「导出成品」选择新文件名。视频输出 MOV，复制视频流并使用 ALAC 写入处理后的音轨。音频输出 24 位 PCM WAV，大文件自动使用 RF64。

试听页默认收起详情。可直接勾选命中、更新或撤销消音，待复核项可在同一行试听或确认消音。点「微调」，在按钮下方点「开头还有声音」或「结尾还有声音」，会把对应一端多消 0.1 秒并自动重播试听。只有整句时间的条目通过「微调」选择更小的波形区间。点「查看详情」会定位到当前命中的原句和波形，并在波形旁提供同一范围的「听原声」「听消音」。预计和已应用的消音范围以绿色显示，细调按钮收在「精确微调」。右上角「关闭详情」返回当前命中，保留播放位置。两列列表各自滚动。可在全文的一句话内拖选文字，点「加入关键词并消音」查找整份转录。点击普通句子或关键词高亮可以跳转播放。空格播放、暂停和继续，关键词输入框保留正常空格。消音区间比命中起点提前 0.2 秒，最早从素材开头开始。边界有轻微偏差的命中可以按 0.1 秒微调，用「试听消音效果」对比，确认后再应用。

分析时显示进度条、已分析时长和百分比。识别了一部分新音频后，界面按本次实际的识别速度估算剩余时间。音频按 90 秒分段，每段附带最多 2 秒的两侧上下文。同一个识别进程最多连续处理 6 段，模型在这几段之间复用，每段结果单独保存。点击暂停后会处理完当前段再暂停。重开相同素材并点击查找时，根据源文件、模型和识别程序的路径、大小、修改时间及识别参数读取已完成的分段缓存。缓存只保存转录，临时音频在每组结束时清理。

### 本地依赖

从 Windows 安装包装入的程序优先使用安装目录内的工具和模型。以下是从源码运行时的配置方式。

安装提供 `ffmpeg`、`ffprobe`、`ffplay` 的 FFmpeg 及带完整 JSON 和 DTW 时间戳支持的 `whisper-cli`。本版使用 whisper.cpp 1.8.3 和多语言 Whisper Small，在 CPU 上运行。需要约 466 MiB 的 [ggml-small.bin](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-small.bin)。已安装的 FFmpeg 与 whisper-cli 可从 PATH 查找，macOS 还会检查 Homebrew 的常用目录。

- `OPENCUT_WHISPER_CLI` 指定识别程序的完整路径。
- `OPENCUT_WHISPER_MODEL` 指定模型文件的完整路径。
- `OPENCUT_CACHE_DIR` 指定缓存目录，默认使用系统缓存目录下的 `OpenCut`。
- 开发环境也可把模型放在 `target/keyword-mute-model/ggml-small.bin`，并使用 `target/keyword-mute-engine/build/bin/whisper-cli` 构建产物。

### 验证

```sh
cargo test --locked -p opencut-desktop
cargo test --locked -p opencut-desktop synthetic_round_trip -- --ignored
OPENCUT_TEST_MEDIA=/absolute/path/to/mandarin-video.mp4 cargo test --locked -p opencut-desktop real_sales_clip -- --ignored --nocapture
```

合成样例测试核对目标区间、区间外音频、试听、撤销、画面帧和时长。真实素材测试使用带有两处「大米」的 98 秒董宇辉卖大米片段，核对真实命中、零命中、视频成品和音频成品。

## Running

Rust is pinned in `.prototools` at the repo root (`proto use` installs it).

```sh
moon run desktop:dev     # cargo run
moon run desktop:check   # cargo check
moon run desktop:build   # cargo build --release
```

The first build compiles GPUI from source and takes a while. The root `Cargo.lock` is committed.

## Platform requirements

- **macOS**: Xcode command line tools (Metal renderer).
- **Windows**: building from source requires MSVC and the Windows SDK with `fxc.exe`. Set `GPUI_FXC_PATH` to the SDK compiler when it is outside `PATH`. The installer workflow compiles the app, bundles the offline dependencies, and verifies installation, launching, transcription, synthetic media export and uninstall on Windows.
- **Linux**: renders via Vulkan (Blade), windows via Wayland or X11 (both enabled by default). System packages (Debian/Ubuntu names): `libvulkan1` + working Vulkan drivers, `libwayland-dev`, `libx11-xcb-dev`, `libxkbcommon-x11-dev`, `libfontconfig-dev`, plus a C toolchain and `cmake`.
- **WSL2/WSLg**: uses XWayland automatically when available. GPUI 0.2.2 requires `xdg_wm_base` v2–5, while WSLg advertises v1.
