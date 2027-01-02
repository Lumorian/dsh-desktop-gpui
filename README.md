# DSH Desktop · GPUI

DSH Desktop 使用 [GPUI](https://github.com/zed-industries/gpui) 绘制原生窗口。当前源码打包时内置 [DeepSeek Harness 0.4.0-rc.2](https://github.com/deepseek-ai/deepseek-harness/releases/tag/dsh-v0.4.0-rc.2)、Node.js 26.15.1 和 pnpm 12.29.0。启动和对话无需安装 dsh、Node.js、npm 或浏览器。桌面端的进程管理和目录选择参考了 [DSH Desktop](https://github.com/dataelement/dsh-desktop)。

[与 dsh web 逐屏对照](docs/web-parity.md) · [0.2.2 修复及验证](docs/recovery-0.2.2.md) · [首次启动](docs/linux-home.png) · [对话](docs/linux-session.png) · [模型设置](docs/linux-models.png) · [0.2.1 实测对比](docs/scroll-0.2.1.md) · [0.2.0 与本机 dsh web 对比](docs/web-comparison.md) · [GPUI 单端测试](docs/performance.md)

## 从 Harness 0.3 升级

**首次启动前请关闭使用同一数据目录的服务，并备份整个 `DSH_HOME`（默认 `~/.dsh`）。** Harness 会把[工作区](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.4.0-rc.2/docs/upgrade-guide/v0.4.0-alpha.1/workspace-environment/guide.zh.md)和[计划任务](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.4.0-rc.2/docs/upgrade-guide/v0.4.0-alpha.1/workspace-identity-by-id/guide.zh.md)迁移到版本 3。旧版无法读取迁移后的存储，也可能无法打开在新版运行过的工作区会话。回退前请停服并恢复升级前的备份。想单独试用时可指定空的 `DSH_HOME`。

标题、时间线报告、翻译和自动审核使用新版[辅助模型配置](https://github.com/deepseek-ai/deepseek-harness/blob/dsh-v0.4.0-rc.2/docs/upgrade-guide/v0.4.0-alpha.1/auxiliary-models/guide.zh.md)。这些任务使用的服务商可能与对话模型不同。已有自定义配置的用户请先查阅[升级指南](https://github.com/deepseek-ai/deepseek-harness/tree/dsh-v0.4.0-rc.2/docs/upgrade-guide)，通过「打开 Harness」在模型和插件设置中核对。

## 使用发布包

完整解压对应平台的压缩包。应用根据自己的位置寻找运行环境，请保留整个目录。

| 系统 | 入口 |
| --- | --- |
| Linux x64 | 解压 DSH-Desktop-linux-x64.tar.gz，运行目录里的 dsh-desktop-gpui |
| Windows | 解压 ZIP，运行 dsh-desktop-gpui.exe |
| macOS | 解压 ZIP，打开 DSH Desktop.app |

已在 Linux x86_64 验证。Windows 和 macOS 配有原生 CI 构建，尚待实机验证。macOS 使用本地签名，未公证。Linux 需有图形驱动、Wayland 或 X11、XCB、XKB、libatomic、libstdc++ 和中文字体。首次自动创建默认工作区需要系统提供 xdg-user-dir 和文档目录，若不可用可直接选择文件夹。各类开发工具及插件自己的额外依赖仍需用户的系统提供。

1. 首次打开时，Harness 会初始化用户配置。可用首页的文件夹菜单选择工作区，或用侧栏的文件夹加号新建工作区。在工作区列表中点击「目录」可添加、移除目录或指定新会话的主目录。保存会更新共享工作区，移除目录会保留磁盘文件。
   - 若保存前或排队期间收到目录变更，客户端会拦截旧请求。请取消编辑并重新打开目录列表。若 Harness 明确拒绝保存，可直接在原草稿上调整。
   - 若保存回执丢失，或回执与订阅消息的先后顺序无法确定，客户端会向 Harness 重新读取工作区列表，逐一核对目录。请核对最新列表后再编辑。其他工作区的目录如果没有变化，原草稿仍然有效。每次确认最长等待 15 秒，可在工作区列表点「刷新」重试。
   - 如果新会话所选的工作区已被删除，客户端会保留输入内容。请重新选择工作区后再发送。
   - 工作区订阅中断时，客户端会保留上次确认的目录供查看。重新连接后请重新打开编辑器，避免用断线前的草稿覆盖其他客户端的更改。
2. 如已有模型配置，直接选择模型。新用户可点击输入框右下角的模型名，在「模型」中填写 DeepSeek API Key 并保存。凭据写入 Harness 的共享凭据存储。使用第三方服务商和账号登录可从设置中打开内置 Harness 的完整网页。
3. 输入消息，回车发送，Shift + Enter 换行。首页首次发送才会创建会话。草稿随附所选模型、访问模式和 Agent 预设；提交期间这三项暂时不可改，仍可编辑下一条草稿，提交结束后可为下一条消息重新选择设置并手动发送。若首发设置失败，切回「新会话」可以继续编辑。加号可选择一个文件，原生上传限制为 16 MiB，实际还受 Harness 限制。PNG、JPEG、WebP 和 GIF 作为图片发送，点击缩略图可先查看。附件在选择时读入，读完前不能发送，发送的就是当时的内容，文件后来改过要重新选择。点击附件上的关闭按钮可在发送前移除。输入 / 可选择指令和技能，指令直接在 Harness 中执行，不会发给模型。消息或指令没有发出、被拒绝或结果未知时，原文和附件留在原会话。如果已经写了下一条，点「切换草稿」就能找回原文，当前编辑也会保留，两份都需要手动发送，重试时会先向服务确认所选设置。
4. 侧栏按 Harness 的工作区和置顶状态显示会话，隐藏已归档项。放大镜可搜索标题、目录、会话 ID 及 Harness 索引的正文、思考和工具调用。索引构建期间结果会自动更新，服务未启用全文搜索时仍可按本地列表过滤。滑杆切换分组或平铺。聊天页支持改名、查看轨迹、加载更早消息、跳至最新、复制、展开工具结果、排队、停止及基础权限请求。停止后若仍有待发消息，清空输入框并移除附件即可点击「继续队列」。需要审批、回答问题或审阅计划时，输入框会换成对应的卡片，侧栏标出等待中的会话。
5. 对话右上方的终端按钮或 Ctrl + ` 打开会话终端。终端进程由 Harness 管理，与网页共用，关闭面板后继续运行。
6. 「插件」中可以按名称或包名搜索插件，查看运行状态和加载失败，安装、启停和卸载插件，修改内置插件的配置，阅读说明；运行中的原生插件可跳到对应设置页，含网页模块的插件可打开完整界面。左下「更多」进入设置，可修改 Harness 公布的全部配置项。修改先暂存再一起保存，使用版本号检查冲突，离开页面时保留未保存的修改。启停和卸载均需确认，部分变更需要重启。

## 共享与同步

默认启动内置 Harness 的 web profile，使用随机回环端口、启动令牌及登录 cookie。沿用同一用户的 DSH_HOME，默认目录为 ~/.dsh。会话、工作区、插件、设置和凭据均由 Harness 管理。关闭最后一个窗口会停止应用启动的服务。

内置进程意外退出时会尝试自动恢复，30 秒内最多自动重启一次。启动和自动恢复期间仍锁定当前配置。启动失败或停止自动恢复后，如果子进程已退出，可以保留报错窗口，修正配置后重新启动。旧窗口点击「重新连接 Harness」时会先检查是否已有其他窗口接管。连接外部服务时只尝试重连，不会代管外部进程。

如果桌面端启动的 Harness 仍在运行，只有交互连接中断，重复启动会让原窗口重新连接该服务。交互连接就绪后才确认启动请求。等待期间按 Ctrl+C 取消或超时的请求不会在稍后重连时切换会话或打开网页。

### 复用正在运行的服务

同一台机器、同一用户、相同的 `DSH_HOME` 和 `DSH_PROFILE` 下，重复启动会唤起已有桌面窗口。桌面端和内置 Harness 使用同一个绝对路径，按路径文本先消解 `..`，再访问目录。

传入 `DSH_SESSION` 可以切换会话。指定当前会话时会回到对话页，保留草稿、滚动位置和现有订阅。如果只有会话订阅中断，再次指定当前会话或点击「刷新会话」会重新订阅。正在加载时不会重复订阅，收到新快照后才能继续查看「更早消息」。恢复后需手动发送草稿。

如果消息或会话设置正在等待确认，桌面端会等这次请求结束，再切换到最后一次明确指定的会话。未指定会话时保留当前页面和待处理的选择，重连时也会保留插件页和对话草稿。

关闭桌面端时只停止它自己启动的服务。如果关闭最后一个窗口后立即重开，旧窗口未接收的启动请求会等旧实例释放锁，再由新进程启动。已收到回执的请求不会因旧窗口退出而再次打开网页或启动服务。

Linux 上，内置 Harness 与桌面端共同持有同一把配置锁。指定 `DSH_BIN` 时，监管进程持锁并管理启动脚本及其前台服务。前台服务退出后会限时清理同组的辅助进程，再按上述规则尝试恢复。如果监管进程失去响应或异常退出，桌面端会接管清理。关窗时要等旧进程组退出才会释放锁。桌面端被强制结束时，由监管进程完成清理。显式连接的外部服务不受影响。

- **先打开桌面端**，在「更多」中选「打开 Harness 完整界面」，或再运行一次 `dsh-desktop-gpui --web`。首次运行加 `--web` 会同时打开桌面端和浏览器。
- **先启动官方 dsh web**，第一次连接时把它输出的完整本机启动地址通过 `DSH_WEB_URL` 传给桌面端。该地址须为包含 token 的本机 HTTP 回环根地址。显式传入地址始终开新窗口直连指定服务。多个窗口连接外部服务时，只有在线窗口会接收普通启动请求。负责接收的窗口关闭或断线后，其他在线窗口可以接管。如需指定某个服务，请显式传入其地址。
- **希望使用系统安装的 dsh 启动两端**，可在首次启动桌面端时设置 `DSH_BIN` 为系统 dsh 的路径，并加 `--web`。

Harness 0.3.0-rc.4 的启动令牌只在服务进程中保存。桌面端无法自动登录单独启动且从未提供地址的官方实例。两个独立服务可以读取相同的持久化历史，各自维护运行状态和订阅，避免并发写入同一会话。启动地址和 cookie 具有本机操作权限，请勿公开。桌面端在 `DSH_HOME/desktop-gpui` 下使用系统文件锁协调启动，临时请求只传递是否打开网页和会话 ID。锁文件保留，进程退出后操作系统释放锁。

### 插件兼容范围

插件页读取当前 Harness 的插件清单和网页模块配置，只在请求插件列表时解析网页公开的模块名。匹配的插件可通过「网页」打开同一服务的完整首页，进入对应的插件界面。模型、工作区、会话模式、访问模式、自动化任务提供原生功能入口。运行状态反映服务端插件的加载阶段，不能保证每项功能都适用于 GPUI。网页清单不可用时，插件列表与开关仍可使用。第三方网页脚本由浏览器运行，GPUI 不执行它们。

| 可选环境变量 | 用途 |
| --- | --- |
| DSH_HOME | 覆盖 Harness 用户数据目录 |
| DSH_PROFILE | 启动的 profile，默认 web，支持已有的带空格名称，如 `work team` |
| DSH_SESSION | 启动后直接打开的会话 ID |
| DSH_WEB_URL | 使用已有服务的完整启动地址，优先级最高 |
| DSH_RUNTIME | 开发时指定已生成的 runtime 目录 |
| DSH_BIN | 显式使用其他 Harness 可执行文件，指定 JS 入口时需要系统 Node。Linux 脚本可使用 exec 或前台运行，服务应留在原进程组中 |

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

### 本地 CI

准备好上述构建依赖、rustfmt 和 Clippy，在仓库根目录运行 `python3 packaging/ci.py`。Windows 可以使用 `python packaging/ci.py`。脚本执行格式检查、严格 Clippy、release 单测和构建、打包失败回归测试，在系统临时目录用 `npm ci` 安装锁定的依赖并组装运行环境。已有的 `packaging/node_modules` 和 `target/release/runtime` 保持不变。

本地 CI 在 `dist` 的临时子目录中生成候选包。解压后通过 80 轮普通历史和 24 轮大消息集成测试，才原子替换当前平台的 `dist/DSH-Desktop-*`。打包中断或验证失败时，上次的正式包保留原样。

每次只验证运行脚本的系统和架构。要覆盖其他平台，需在对应环境中分别运行。图形交互见 [Linux 窗口回归](tests/benchmark/README.md#单实例与插件回归)。本地执行不会上传构建产物，也不会更新 GitHub Actions 的检查状态。

## 长会话与测试

- [harness.rs](src/harness.rs) 在后台进行 HTTP、WebSocket 和 JSON 解码。首次订阅 `session/follow` 和历史翻页 `session/events` 从 32 条消息开始，超限时依次降到 8、2、1 条，按原始事件序号翻页。普通窗口限制为 16 MiB，单条兜底上限为 64 MiB。独立的交互连接在切换会话时保持有效，旧订阅的迟到事件按代次丢弃。审批请求到达时先查询会话日志写到了哪一条，历史读到那里之后才能允许。
- [search.rs](src/search.rs) 按页合并 `session/searchStream` 的匹配摘要。收起搜索或切换关键词时会取消旧请求，包括正在登录的被动连接。索引构建期间暂缓翻页，重查间隔从 2 秒逐步增加至 30 秒。会话标题或归档状态变更时会重新搜索，普通列表刷新保留分页进度。
- [worker.rs](src/worker.rs) 分开调度取消和授权、目录刷新、历史读取、写入与订阅。权限、模型或预设没有得到确认时，发送会被阻止。重新选择失败的选项后可继续发送。
- [drafts.rs](src/drafts.rs) 按会话在内存中保存草稿。消息或指令没有发出、结果未知时，原文和附件仍可取回，后续编辑独立保留。草稿随附所选模型、访问模式和 Agent 预设。关闭窗口后不保存草稿。
- [delivery.rs](src/delivery.rs) 管理待确认授权和消息提交编号，并按会话记录未获确认的访问模式、模型和 Agent 预设。切换会话或重连后仍需在原会话重新确认相应设置，其他会话可以正常发送。连接中断后保留草稿，不自动重发。同一进程中原样重试沿用请求编号，正文、附件路径或附件内容有变化时视为新请求。退出客户端后不保留这些内存状态。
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

# Linux 私有 Xvfb 上的侧栏输入、取消、翻页和工作区并发保存测试
# 需要 release 构建和 runtime，另需 Xvfb、python-xlib 和 Pillow
python3 tests/benchmark/test_sidebar.py

# 离线演示和窗口滚动测试，均不会启动 Harness
./target/release/dsh-desktop-gpui --demo 100000
./target/release/dsh-desktop-gpui --bench 1000
./target/release/dsh-desktop-gpui --bench 100000
./target/release/dsh-desktop-gpui --bench-stream 1000
./target/release/dsh-desktop-gpui --bench-stream 100000
```

集成测试需要已生成的 runtime、Python 3 和已缓存的 Cargo 依赖。它在启动 Harness 时移除继承的 PATH。它检查双客户端共享、多目录工作区、正文搜索、流式中文输出、停止与继续队列、旧版本配置写入遭拒、插件开关、重启后的逐页恢复以及重新订阅后的续聊。

界面测试使用临时目录和脚本模拟的模型，覆盖审批、提问、计划、终端、指令、图片、配置冲突、插件安装和卡片，截图保存在 target/screens。没有安装 Xcode 的 Mac 需要设置 `DSH_CARGO_FLAGS="--features gpui_platform/runtime_shaders"`，让 GPUI 在运行时编译着色器。

滚动测试和流式测试使用同一组重复的合成会话，经过与真实会话相同的解析路径，启动真实窗口，记录 200 次帧回调。流式模式在相邻回调之间注入 32 个中文文本增量并自动跟随。前 20 次作为预热，不计入帧间隔分位数。输出单位为微秒，`rendered_items` 统计全程列表项回调次数。它衡量当前机器和屏幕上的滚动行为，不能用来推断真实模型延迟、冷启动时间或相对其他客户端的加速倍数。

[Linux 发布版测试数据和测量范围](docs/performance.md)
