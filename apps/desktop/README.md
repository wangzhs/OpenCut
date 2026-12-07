# OpenCut Desktop

Built with [GPUI](https://www.gpui.rs).

## 关键词批量静音（模拟识别）

启动后点击「导入视频」，选择一条音视频均从零时刻开始、含一条视频流和一条音轨的本地素材。此版本对每个视频使用同一组普通话模拟时间戳，自动过滤超出素材时长的命中。运行时需要在 PATH 中提供 ffprobe、ffmpeg 和 ffplay。

1. 输入词表后点击「查找」。逗号、顿号、分号和空格均可分词。应用将最近查找的词表保存到系统配置目录下的 OpenCut/keywords.txt。
2. 核对上下文和边界。精确定位默认勾选，整句定位需要手动勾选。每次可将起点或终点移动 50 毫秒。试听截取命中前后各 600 毫秒，可切换原声、候选静音效果或已应用结果。
3. 点击「应用勾选区间」将本批区间加入当前素材。相交或相接区间合并。「撤销整批」恢复上次应用前的区间。重新导入素材或关闭窗口会结束当前编辑会话。
4. 点击「导出 MOV」并选择新文件名。导出逐样本处理第一条音轨，使用 ALAC 编码，直接复制原视频流，视频编码须能封装进 MOV。成功后才生成目标文件。

### 复现合成样例

在仓库根目录执行以下命令生成 8 秒、25 fps、48 kHz 双声道的测试视频。导入后查找「最低价」可见三处精确命中和一处整句命中。默认勾选项应用后，静音区间为 1.200–1.800 和 3.000–4.200 秒。

```sh
ffmpeg -n -f lavfi -i 'testsrc2=size=160x90:rate=25:duration=8' -f lavfi -i 'aevalsrc=0.25+0.1*sin(2*PI*440*t)|0.2+0.1*cos(2*PI*330*t):s=48000:d=8' -c:v mpeg4 -c:a pcm_s16le demo.mov
cargo test --locked -p opencut-desktop
cargo test --locked -p opencut-desktop synthetic_round_trip -- --ignored
```

集成测试对照原片、默认静音版与撤销版，核对解码画面、帧时间戳、时长、双声道采样和试听片段。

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
- **Windows**: no extra dependencies (Win32 + DirectWrite).
- **Linux**: renders via Vulkan (Blade), windows via Wayland or X11 (both enabled by default). System packages (Debian/Ubuntu names): `libvulkan1` + working Vulkan drivers, `libwayland-dev`, `libx11-xcb-dev`, `libxkbcommon-x11-dev`, `libfontconfig-dev`, plus a C toolchain and `cmake`.
- **WSL2/WSLg**: uses XWayland automatically when available. GPUI 0.2.2 requires `xdg_wm_base` v2–5, while WSLg advertises v1.
