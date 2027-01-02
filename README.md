# DSH Desktop · GPUI

DSH Desktop 0.2.2 使用 [GPUI](https://github.com/zed-industries/gpui) 绘制原生窗口。发布包包含 [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness) 0.3.0-rc.4、Node.js 26.15.1 和 pnpm 12.29.0。启动和对话无需安装 dsh、Node.js、npm 或浏览器。桌面端的进程管理和目录选择参考了 [DSH Desktop](https://github.com/dataelement/dsh-desktop)。

[与 dsh web 逐屏对照](docs/web-parity.md) · [0.2.2 修复及验证](docs/recovery-0.2.2.md) · [首次启动](docs/linux-home.png) · [对话](docs/linux-session.png) · [模型设置](docs/linux-models.png) · [0.2.1 实测对比](docs/scroll-0.2.1.md) · [0.2.0 与本机 dsh web 对比](docs/web-comparison.md) · [GPUI 单端测试](docs/performance.md)

## 使用发布包

完整解压对应平台的压缩包。应用根据自己的位置寻找运行环境，请保留整个目录。

| 系统 | 入口 |
| --- | --- |
| Linux x64 | 解压 DSH-Desktop-linux-x64.tar.gz，运行目录里的 dsh-desktop-gpui |
| Windows | 解压 ZIP，运行 dsh-desktop-gpui.exe |
| macOS | 解压 ZIP，打开 DSH Desktop.app |

已在 Linux x86_64 验证。Windows 和 macOS 配有原生 CI 构建，尚待实机验证。macOS 使用本地签名，未公证。Linux 需有图形驱动、Wayland 或 X11、XCB、XKB、libatomic、libstdc++ 和中文字体。首次自动创建默认工作区需要系统提供 xdg-user-dir 和文档目录，若不可用可直接选择文件夹。各类开发工具及插件自己的额外依赖仍需用户的系统提供。

1. 首次打开时，Harness 会初始化用户配置。可用首页的文件夹菜单选择工作区，或用侧栏的文件夹加号添加目录。
2. 如已有模型配置，直接选择模型。新用户可点击输入框右下角的模型名，在「模型」中填写 DeepSeek API Key 并保存。凭据写入 Harness 的共享凭据存储。使用第三方服务商和账号登录可从设置中打开内置 Harness 的完整网页。
3. 输入消息，回车发送，Shift + Enter 换行。首页首次发送才会创建会话。加号可选择一个文件，原生上传限制为 16 MiB，实际还受 Harness 限制。PNG、JPEG、WebP 和 GIF 作为图片发送，点击缩略图可先查看。附件在选择时读入，读完前不能发送，发送的就是当时的内容，文件后来改过要重新选择。点击附件上的关闭按钮可在发送前移除。输入 / 可选择指令和技能，指令直接在 Harness 中执行，不会发给模型。消息或指令没有发出、被拒绝或结果未知时，原文和附件留在原会话。如果已经写了下一条，点「切换草稿」就能找回原文，当前编辑也会保留，两份都需要手动发送。
4. 侧栏按 Harness 的工作区和置顶状态显示会话，隐藏已归档项。放大镜搜索，滑杆切换分组或平铺。聊天页支持改名、查看轨迹、加载更早消息、跳至最新、复制、展开工具结果、排队和停止。需要审批、回答问题或审阅计划时，输入框会换成对应的卡片，侧栏标出等待中的会话。
5. 对话右上方的终端按钮或 Ctrl + ` 打开会话终端。终端进程由 Harness 管理，与网页共用，关闭面板后继续运行。
6. 「插件」中可以安装、启停和卸载插件，修改内置插件的配置，阅读说明。左下「更多」进入设置，可修改 Harness 公布的全部配置项。修改先暂存再一起保存，使用版本号检查冲突，离开页面时保留未保存的修改。启停和卸载均需确认，部分变更需要重启。

## 共享与同步

默认启动内置 Harness 的 web profile，使用随机回环端口、启动令牌及登录 cookie。沿用同一用户的 DSH_HOME，默认目录为 ~/.dsh。会话、工作区、插件、设置和凭据均由 Harness 管理。首次使用其他版本的已有目录前，建议备份。关闭最后一个窗口会停止应用启动的服务。

内置进程意外退出时会尝试自动恢复，30 秒内最多自动重启一次。连接外部服务时只尝试重连，不会代管外部进程。

**实时协作请连接同一个服务。** 从设置中「打开 Harness」可访问当前服务的网页。已有独立服务时，可将其完整启动 URL 传入 DSH_WEB_URL，应用关闭后该服务继续运行。只接受本机 HTTP 回环根地址。启动令牌和 cookie 具有本机操作权限，请勿公开。分别启动的两个服务能读取同一目录中的持久化历史，各自拥有独立的运行状态和订阅。请避免让它们同时写入同一会话。

| 可选环境变量 | 用途 |
| --- | --- |
| DSH_HOME | 覆盖 Harness 用户数据目录 |
| DSH_PROFILE | 启动的 profile，默认 web |
| DSH_SESSION | 启动后直接打开的会话 ID |
| DSH_WEB_URL | 使用已有服务的完整启动地址，优先级最高 |
| DSH_RUNTIME | 开发时指定已生成的 runtime 目录 |
| DSH_BIN | 显式使用其他 Harness 可执行文件，指定 JS 入口时需要系统 Node |

原生界面对照同版本 dsh web 的中文浅色主题实现。[品牌和图标](assets/) 取自 @deepseek-ai/dsh-client-ui-primitives 的 BrandWordmark、FishLogo 和 icons/artwork，遵循 [DeepSeek MIT 许可](assets/LICENSE)。

对话、轨迹、终端、审批与提问、图片、插件管理和高级配置均为原生界面。插件自带的 React 界面、插件市场、文件提及补全、多个附件、右侧栏的文件与浏览器、自动化编辑、服务商管理页面和账号登录仍需通过「打开 Harness」访问，完整清单见 [逐屏对照](docs/web-parity.md)。自定义配置和预设能否生效由当前 Harness 决定。

## 从源码构建

构建机使用 Rust 2024 工具链、Python 3.11+ 和含 npm 的 Node.js 26.15.1。Linux 依赖及三平台构建见 [desktop.yml](.github/workflows/desktop.yml)。从项目根目录执行以下命令。

```sh
npm ci --prefix packaging --ignore-scripts --no-audit --no-fund
cargo build --release --locked -j 1
python3 packaging/bundle.py
```

打包器从官方发行目录下载对应平台的 Node.js，核对 [SHA-256](packaging/node.sha256)，生成 target/release/runtime 和 dist 下的压缩包。分发时只打包可执行文件和构建所需的运行环境。首次开发调试可用 `python3 packaging/bundle.py --debug --stage-only`，之后执行 `cargo run --locked`。仅打包运行环境可用 `--stage-only`。

## 长会话与测试

- [harness.rs](src/harness.rs) 在后台进行 HTTP、WebSocket 和 JSON 解码。首次订阅和历史翻页从 32 条消息开始，超限时依次降到 8、2、1 条，按原始事件序号翻页。普通窗口限制为 16 MiB，单条兜底上限为 64 MiB。独立的交互连接在切换会话时保持有效，旧订阅的迟到事件按代次丢弃。审批请求到达时先查询会话日志写到了哪一条，历史读到那里之后才能允许。
- [worker.rs](src/worker.rs) 分开调度取消和授权、目录刷新、历史读取、写入与订阅。权限、模型或预设没有得到确认时，发送会被阻止。重新选择失败的选项后可继续发送。
- [drafts.rs](src/drafts.rs) 按会话在内存中保存草稿。消息或指令没有发出、结果未知时，原文和附件仍可取回，后续编辑独立保留。关闭窗口后不保存草稿。
- [delivery.rs](src/delivery.rs) 管理待确认授权和消息提交编号。连接中断后保留草稿，不自动重发。同一进程中原样重试沿用请求编号，正文、附件路径或附件内容有变化时视为新请求。退出客户端后不保留这些内存状态。
- [timeline.rs](src/timeline.rs) 提取显示内容，丢弃重复的流记录。文本和 [Markdown](src/markdown.rs) 按 UTF-8 边界切成最多 2,048 字节或 32 行的块，解析在后台与 JSON 解码一起完成。流式输出只重排变化的后缀，回复超过 16 KiB 后，已写完的段落不再解析，还在写的长代码块、列表和段落只解析末尾，代码只着色新写的行。
- [calls.rs](src/calls.rs) 把一次工具调用的参数、结果、子调用和审批合并为一项，记录跨页或乱序到达时结果相同。[sheet.rs](src/sheet.rs) 把输出整理成定高的行，参数里看不见的字符写成编号，整理和着色都在后台进行，一帧最多等 5 毫秒。[highlight.rs](src/highlight.rs) 按行着色，长代码切开后颜色仍然连续。
- [chat.rs](src/chat.rs) 绘制对话，[trace.rs](src/trace.rs) 和 [ledger.rs](src/ledger.rs) 是轨迹的数据与界面，[pictures.rs](src/pictures.rs) 在后台生成缩略图，最多保留 128 张，仍在屏幕上的除外，查看时才解码原图。
- [ask.rs](src/ask.rs) 是提问和审阅的作答规则，[decisions.rs](src/decisions.rs) 绘制这些卡片和审批，[aim.rs](src/aim.rs) 让 Enter 和按钮只对已经显示出来的内容起作用，按住 Enter 只算一次。[slash.rs](src/slash.rs) 处理指令和技能，[place.rs](src/place.rs) 把导出的日志写进选定的文件夹，同名文件按内容核对，文件有变化或文件夹被移动时不覆盖，[cards.rs](src/cards.rs) 绘制插件在回复中给出的卡片。
- [terminal.rs](src/terminal.rs) 维护终端画面，输入按序编号，按 Harness 给出的上限分段发送，断线后不重放，[shells.rs](src/shells.rs) 负责标签、按键和输入法，切换后等已经接受的输入送完，才离开原来的终端。
- [form.rs](src/form.rs) 按 Schema 生成配置表单，只提交改动的部分，[bundles.rs](src/bundles.rs) 管理插件包。
- [main.rs](src/main.rs) 用有界通道接收更新，一批最多 128 个事件，约每 16 毫秒合并一次尾部更新。空增量和重复状态跳过重绘，列表只从首个变动块开始重新测量。[view.rs](src/view.rs) 用 GPUI 的可变高度虚拟列表渲染视口和附近区域。可见文本使用 32 个缓存槽，已翻阅的历史保留在内存中，切换会话时释放。单个巨型事件的传输、解析和 Harness 自身的历史恢复仍会有成本。
- [scroll.rs](src/scroll.rs) 把普通鼠标滚轮的位移分配到相邻帧，停下后自动结束刷新。触控板的像素级输入、触摸手势及系统减少动态效果模式沿用 GPUI 默认滚动。

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings

# 真实 dsh 服务 + 仅监听本机的模拟模型，使用临时 DSH_HOME
DSH_TEST_TURNS=80 python3 tests/integration.py
DSH_TEST_TURNS=24 DSH_TEST_LARGE=1 python3 tests/integration.py

# 不需要显示器，在真实窗口里点击和输入，检查 Harness 收到的内容，仅支持 macOS 和 Linux
python3 tests/screens.py
python3 tests/screens.py live_terminal live_decisions

# 解压本机发布归档，在独立配置下运行上述两组 release 测试
python3 tests/release.py

# 离线演示和窗口滚动测试，均不会启动 Harness
./target/release/dsh-desktop-gpui --demo 100000
./target/release/dsh-desktop-gpui --bench 1000
./target/release/dsh-desktop-gpui --bench 100000
./target/release/dsh-desktop-gpui --bench-stream 1000
./target/release/dsh-desktop-gpui --bench-stream 100000
```

集成测试需要已生成的 runtime、Python 3 和已缓存的 Cargo 依赖。它在启动 Harness 时移除继承的 PATH。它检查双客户端共享、流式中文输出、旧版本配置写入遭拒、插件开关、重启后的逐页恢复以及重新订阅后的续聊。

界面测试使用临时目录和脚本模拟的模型，覆盖审批、提问、计划、终端、指令、图片、配置冲突、插件安装和卡片，截图保存在 target/screens。没有安装 Xcode 的 Mac 需要设置 `DSH_CARGO_FLAGS="--features gpui_platform/runtime_shaders"`，让 GPUI 在运行时编译着色器。

滚动测试和流式测试使用同一组重复的合成会话，经过与真实会话相同的解析路径，启动真实窗口，记录 200 次帧回调。流式模式在相邻回调之间注入 32 个中文文本增量并自动跟随。前 20 次作为预热，不计入帧间隔分位数。输出单位为微秒，`rendered_items` 统计全程列表项回调次数。它衡量当前机器和屏幕上的滚动行为，不能用来推断真实模型延迟、冷启动时间或相对其他客户端的加速倍数。

[Linux 发布版测试数据和测量范围](docs/performance.md)
