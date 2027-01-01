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
- 测试只对本次启动的专用 X 服务器发送输入和抓取窗口。如果继承了 Caps Lock，通过 libX11 的 XKB 接口在该显示器上解除并检查锁定状态。使用临时 Xauthority、DSH_HOME、Chrome 用户目录和本机模拟服务。禁止将测试服务地址、令牌、Cookie 和浏览器配置目录复制到结果文件。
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

## 单实例与插件回归

默认在独立的 Xvfb 显示器中运行，使用本机模拟模型。先构建 release 并准备好同目录下的 runtime。后两项还需要本机安装同版本 dsh。

```bash
python3 tests/benchmark/recovery.py --native target/release/dsh-desktop-gpui --output target/recovery
python3 tests/benchmark/shared_host.py --native target/release/dsh-desktop-gpui
python3 tests/benchmark/activation.py --native target/release/dsh-desktop-gpui
```

第一项用内置 Harness 从 web 模板创建临时 profile `work team`，检查重复启动是否仍使用相同窗口与内置服务，以及服务退出后的草稿恢复和单次提交。检查输出的 plugins.png 和 plugin-search.png，搜索 schedule 应同时列出任务调度服务和带有「任务」「网页」操作的界面插件。脚本在最后一个窗口消失时立即重开，检查旧服务已退出、只剩一个可见主窗口和一个内置服务，并从新窗口向模拟模型发送消息。

脚本随后用临时 `DSH_BIN` 在包内 Node.js 加载 `hold_rpc.cjs`，只断开交互连接。先拒绝重连握手，检查指定会话的启动请求超时、没有反复握手，普通启动后也没有执行过期请求。再暂缓重连握手，同时传入 `DSH_SESSION` 和 `--web`，分别中断发起进程、等待自然超时和正常放行。检查前两次都没有切换会话、打开网页或留下请求文件。最后一次通过模拟模型收到的上下文和临时 `xdg-open` 替身检查目标会话与网页调用次数。

在原会话保留草稿，让只读请求失败，再从插件页断开交互连接。普通启动重连后检查服务 PID、插件页标题和发送限制。显式指定会话后按回车，草稿仍须等重新确认只读后才能发送。

最后，分别只对临时桌面进程发送 SIGTERM 和 SIGKILL，立即重开相同 profile。再用不带 `exec` 的 `DSH_BIN` 脚本前台运行 Node，分别正常关窗和强制结束桌面进程，去掉 `DSH_BIN` 重开。通过 pidfd 检查新服务启动时旧服务已退出，重复启动后仍只有一个窗口和一个服务。

另外在脚本启动后分别暂停、强制结束监管进程，再正常关窗，确认服务进程退出后才能重开。最后让脚本在 `exec` 前启动一个同组的 `sleep`，让它忽略 SIGTERM，暂停它并只结束 Node，检查辅助进程被回收、原窗口恢复一个服务，普通启动能再次唤起它。

第二项在系统 dsh web 上创建三条临时会话。只在该测试服务中预加载 `hold_rpc.cjs`，暂缓第一条会话的消息提交，期间重复启动并指定第二条会话。恢复请求后，脚本通过 `session/page` 检查首条回复只写入第一条会话，下一条只写入第二条。随后在访问模式设置等待确认时连续指定第一条、第三条会话，让设置请求返回 HTTP 409，验证下一条回复只写入第三条。切回第二条会话后按回车，确认原草稿被拦截。重新选择只读再发送，检查草稿和回复只进入第二条会话。最后检查桌面关闭后外部服务仍可访问，以及协调目录没有遗留请求内容。

第二项还会在首页输入草稿、选择只读并发送，在设置请求返回 HTTP 409 前指定第三条会话。回到「新会话」后，检查所有会话都没有收到草稿。手动按回车后，检查只有新会话收到草稿，且 `turn/start` 之前最后一条 `permission/preset` 是 `read-only`。

随后在首页以默认权限提交首条消息，暂缓 `session/create`。将输入框改为下一条草稿并点击访问模式、Agent 预设和模型，检查三处均未打开选择面板。指定其他会话后放行首发并切回新会话，检查尚未发送第二条。手动选择只读再按回车，核对服务端两次 `turn/start` 前的权限分别为 `workspace-write` 和 `read-only`。

再让首发的只读设置请求返回 HTTP 409。等待期间把 `blankdraft` 改成 `newdraft`，同时指定第三条会话。回到首页点击「切换草稿」，先确认两份文本都未发出，再手动发送原文，检查权限已确认为只读。再次回首页手动发送第二份，核对两条回复分别进入各自的新会话，第三条会话没有收到任一草稿。

第三项检查以下启动和恢复场景。

- 指向缺失的运行环境，保留报错窗口，用有效环境再次启动。修复旧窗口的运行环境后点击重连，确认新窗口运行期间不会多出服务，关闭新窗口后旧窗口能重新接管。
- 将 `a/current` 链接到 `b/sub`，用 `a/current/../dsh` 启动，检查锁和服务都在 `a/dsh`，用绝对路径再次启动复用同一服务，`b/dsh` 则独立运行。
- 在已有草稿的会话里向上滚动后进入插件页。普通启动保留插件页，显式指定当前会话会返回对话。脚本对比对话区域像素、统计测试服务的 WebSocket 连接次数，并提交原草稿核对内容。
- 保持交互连接在线，单独断开目标会话的 WebSocket。从插件页指定当前会话，暂缓重连握手后再次指定同一会话。检查只新增一次连接、恢复时未自动发送，按回车后草稿和回复只出现在目标会话。
- 在 35 轮有序对话中加载一页历史，暂缓下一页响应，断开会话订阅并重新指定当前会话。重连握手期间点击原「更早消息」位置，检查没有额外的分页请求。分别让新快照和旧分页先到，重新翻完历史，逐屏对比从头到尾的轨迹与正常翻页结果。
- 两个窗口显式连接同一外部服务，关闭首个窗口后只传会话 ID 启动。另测第一个窗口缺少 token 或指定了不存在的 `DSH_BIN`，第二个窗口连接成功的情况。每次转发都要保持原窗口数量、没有新增内置服务，并在原服务的目标会话中查到回复。
- 启动 `--web` 后暂停发起进程，等外接窗口生成回执并调用临时网页入口，关闭窗口后再恢复发起进程。检查发起进程正常退出、网页仅打开一次、没有新窗口或残留请求，外部服务仍可访问。

`python3 tests/integration.py` 另行在临时 profile 中加载一个本地服务端插件，验证它在重启后再次执行，检查五个内置界面插件能否与当前 Web 模块表匹配，同时验证只读和可写条目、开关持久化和另一客户端的变更通知。该测试无需系统 dsh 或图形环境。
