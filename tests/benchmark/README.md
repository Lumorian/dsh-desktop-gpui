# 在同一台 Linux 桌面上对比本机 dsh web 与 GPUI

[实测数据和范围](../../docs/web-comparison.md) · [原始测量记录](../../docs/benchmarks/2026-12-30/)

这个测试需要本机安装的 `dsh`、Node.js、Chrome、Xvfb 和已解压的 GPUI 发布版。应用日常启动使用包内的 Harness，无需 Xvfb。

窗口测试默认在后台使用独立的 Xvfb（Arch Linux 包名 `xorg-server-xvfb`，Debian / Ubuntu 包名 `xvfb`）。仅测原生窗口时，虚拟屏幕与 920 × 800 的测试窗口等大。对比 Chrome 时会预留浏览器启动和工具栏所需的空间。缺少 Xvfb 时会报错退出，不会自动弹出测试桌面。

在仓库根目录运行。测试机使用 Python 3.14、python-xlib 0.33、Pillow 13.0.0、playwright-core 1.66.0-alpha-2026-11-09。Chrome 默认为 /opt/google/chrome/chrome，可用 CHROME 指定绝对路径。GPUI 使用 dist/DSH-Desktop-linux-x64/dsh-desktop-gpui。

```bash
python3 -m venv target/bench-env
target/bench-env/bin/python -m pip install python-xlib Pillow
target/bench-env/bin/python tests/benchmark/test_display.py
npm install --prefix target/bench-tools --ignore-scripts playwright-core@1.66.0-alpha-2026-11-09
export NODE_PATH="$PWD/target/bench-tools/node_modules"
for task in long short stream; do
    target/bench-env/bin/python tests/benchmark/compare.py --case "$task" --turns 200 --rounds 3 --output "target/ab/$task" || break
done
python3 tests/benchmark/report.py target/ab/{long,short,stream}
```

如只要复核已存数据，汇总脚本仅依赖 Python 标准库。

```bash
python3 tests/benchmark/report.py docs/benchmarks/2026-12-30/{long,short,stream}
```

## 测试条件

- `meta.json` 的 `display_server` 记录显示后端。Xvfb 可能使用软件渲染，适合功能回归。复测已发布的 Xwayland 数据时，在对应命令前加 `DSH_TEST_DISPLAY=xwayland`，并准备好 Xwayland 和可用的 Wayland 桌面。两种后端的帧间隔和 CPU 占用不宜直接比较。
- 显式使用 Xwayland 时会打开独立桌面。平铺窗口管理器可能把桌面放大，左上角测试窗口以外的区域会显示为黑色。保持显示器刷新率、系统缩放、性能模式和窗口可见性一致。不要遮挡、缩放或点击测试桌面，也不要同时运行其他基准测试。
- 测试只对本次启动的专用 X 服务器发送输入和抓取窗口。使用临时 Xauthority、DSH_HOME、Chrome 用户目录和本机模拟服务。禁止将测试服务地址、令牌、Cookie 和浏览器配置目录复制到结果文件。
- 每组启动本机 dsh web，调用真实会话接口生成数据，所有模型输出来自 127.0.0.1 上的测试服务。Playwright 以有界面模式打开网页，等待目标末条消息出现。GPUI 通过 DSH_WEB_URL 和 DSH_SESSION 连接同一台服务，直接打开对应会话。测量时两端依次运行。
- 脚本依赖当前版本的中文控件名和窗口尺寸。机器上若有其他缩放设置，先检查各目录中的 start.png、warm.png、end.png。确认窗口内显示测试会话，页面底部包含序号 999 的回复，滚动后正文确实移动，流式测试末尾可见第 119 条。浏览器工具栏在测试机占 87 像素，若有差异应调整采样区域。
- long 和 short 均先向上预滚三格。每轮独立滚轮事件间隔 250 毫秒，交替上下各 10 次，随后连续滚动 4 秒，每秒 60 格，每 10 格换向。stream 每轮发送 120 个带序号的段落，每 40 毫秒一段。客户端有不同的合并、动画和自动跟随策略。
- 每个 result.json 记录单次滚轮观测延迟以及连续阶段输入时间、正文区域变化时间、CPU 占用和采样间隔。单位为毫秒，时间从每轮连续阶段开始计算。汇总只在同一轮内做时间差，再合并样本，按最近秩求分位数。失去响应的独立输入记为 null，单独报告。进程树变化时不计算该组平均 CPU，无法完整读取所有进程时不报告 PSS。

## 回归对照

用 `--native` 指定待测二进制。加上 `--baseline` 后，旧版 GPUI 将代替 Chrome，仍连接同一份临时 dsh web 会话。每次测试使用新的输出目录，避免混入旧数据。

```bash
python3 tests/benchmark/compare.py --case long --rounds 3 \
    --native target/release/dsh-desktop-gpui \
    --baseline target/baseline-0.2.0 --output target/ab/native-long
python3 tests/benchmark/report.py target/ab/native-long
```

`meta.json` 记录二进制的 SHA-256。两版原生客户端对照滚动时，`positions.json` 记录刚打开、预滚三格、全部往返结束后的正文区域像素是否分别相同。另记录每版结束时是否回到自己的预滚位置。若出现差异，请对比对应截图，检查滚动距离、文本排版或停稳位置。流式输出会修改会话，两个客户端分别使用独立副本，不做像素一致性检查。
