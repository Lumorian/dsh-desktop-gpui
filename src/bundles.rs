//! The plugins screen: packages with their parts, configuration pages and
//! documentation, and installing, updating or removing one.
use super::*;
use crate::view::fill;
use crate::{
    form,
    markdown::{self, Block},
    sheet::visible,
    view::*,
};
use gpui_component::input::Input;

#[derive(Clone, Debug, PartialEq)]
enum Change {
    Enable(bool),
    Remove,
}

pub struct Bundles {
    pub items: Vec<Value>,
    pub loaded: bool,
    /// Package whose page is open.
    pub open: Option<String>,
    /// The request for the documentation of that page.
    reading: String,
    detail: Option<(String, chat::Laid<Vec<Block>>)>,
    pub parts: bool,
    pub query: Entity<InputState>,
    pub spec: Entity<InputState>,
    adding: bool,
    /// What the Harness found, with the address that it was asked for.
    inspection: Option<(String, Value)>,
    /// The typed address has a login, and the user is done with writing it.
    hidden: bool,
    confirm: Option<(String, Change)>,
    /// What the Harness is working on. Package changes run one at a time.
    busy: Option<String>,
    request: String,
    /// What the running installation was asked for.
    target: Value,
    outcome: Option<Outcome>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Outcome {
    text: String,
    failed: bool,
    output: String,
    /// Packages whose install scripts need permission.
    builds: Vec<String>,
    /// What was to be installed, for another try.
    target: Value,
}
impl Outcome {
    /// Words for a finished change, from what the Harness reports.
    fn read(v: &Value) -> Self {
        let target = public_address(s(&v["target"]));
        let kind = s(&v["packageResult"]["kind"]);
        // The Harness names every package that is still undecided, also when
        // something else went wrong. Permission would not help then.
        let blocked = matches!(kind, "build-blocked" | "unknown" | "");
        let builds: Vec<String> = v["pendingBuilds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|_| blocked)
            .map(|name| s(name).to_owned())
            .collect();
        let verb = match (s(&v["stage"]), v["enabled"].as_bool()) {
            ("install", _) => "安装",
            ("remove", _) => "卸载",
            (_, Some(false)) => "停用",
            _ => "启用",
        };
        let reason = match (s(&v["error"]["code"]), kind) {
            ("already-installed", _) => "该插件已安装。",
            ("not-bundle", _) => "这个包没有声明插件组合包。",
            ("incompatible-version", _) => "与当前 DSH 版本不兼容。",
            ("bundle-in-use", _) => "仍被其他配置使用。",
            ("unsupported-platform", _) => "不支持当前系统。",
            ("unexpected-package", _) => "包名或版本与检查时不同，请重新检查。",
            (_, "network") => "无法连接插件源，请检查网络。",
            (_, "not-found" | "no-matching-version") => "未找到相关插件。",
            (_, "timeout") => "操作超时。",
            (_, "permission") => "没有写入权限。",
            (_, "disk-full") => "磁盘空间不足。",
            (_, "integrity") => "下载的安装包校验失败。",
            (_, "pnpm-missing") => "没有找到 pnpm，无法安装。",
            (_, "build-blocked") if builds.is_empty() => {
                "有依赖的安装脚本被 pnpm 拦下，请在 profile 的 pnpm-workspace.yaml 的 allowBuilds 中放行后重试。"
            }
            (_, "build-blocked") => "有依赖的安装脚本需要你允许后才能继续。",
            _ => "",
        };
        let failed = !matches!(
            s(&v["application"]),
            "applied" | "restart-required" | "overridden"
        );
        let diagnostic = s(&v["error"]["diagnostic"]);
        let mut text = match s(&v["application"]) {
            "applied" => format!("已{verb} {target}"),
            "restart-required" => format!("已保存 {target} 的更改，重启 DSH 后生效。"),
            "overridden" => format!("{target} 已保存，但被更高优先级的配置覆盖，当前未生效。"),
            "cancelled" => "已取消，原有文件已恢复。".into(),
            _ if reason.is_empty() => format!("{verb}失败 · {diagnostic}"),
            _ => format!("{verb}失败 · {reason}"),
        };
        // No option keeps the Harness from asking the next one it knows.
        if let Some([_, .., used]) = v["registries"].as_array().map(Vec::as_slice) {
            let used = public_address(used.as_str().unwrap_or("默认安装源"));
            let end = if text.ends_with('。') { "" } else { "。" };
            text += &format!("{end}首选源不可用，已改用 {used}");
        }
        Self {
            text: public(&text),
            failed,
            output: public(s(&v["packageResult"]["output"]).trim()),
            builds,
            target: Value::Null,
        }
    }
    fn failure(text: String) -> Self {
        Self {
            text: public(&text),
            failed: true,
            ..Self::default()
        }
    }
}

/// A text as it can be shown: its addresses without a secret. What counts as
/// one is the same as for the Harness.
fn public(text: &str) -> String {
    without_login(text, char::is_whitespace)
}
/// The same for an address that stands alone. No space ends it.
fn public_address(text: &str) -> String {
    without_login(text, |_| false)
}
fn without_login(text: &str, ends: fn(char) -> bool) -> String {
    let (mut shown, mut rest) = (String::new(), text);
    while let Some(at) = rest.find("://") {
        let (scheme, address) = rest.split_at(at + 3);
        let before = scheme.to_ascii_lowercase();
        let web = before.ends_with("http://") || before.ends_with("https://");
        // For these, "\" is a "/", and a longer row of them is the same as two.
        let slash = |c: char| c == '/' || (web && c == '\\');
        let start = address.find(|c| !(web && slash(c)));
        let (slashes, address) = address.split_at(start.unwrap_or(address.len()));
        // A login comes before the host. An "@" after that is no part of it.
        let mut parts = address.split(|c| slash(c) || matches!(c, '?' | '#') || ends(c));
        let host = parts.next().unwrap_or("");
        shown += scheme;
        shown += slashes;
        rest = match host.rfind('@') {
            // The name alone can be a token here.
            Some(at) if web => &address[at + 1..],
            Some(at) => {
                shown.extend(host[..at].split(':').next());
                &address[at..]
            }
            None => address,
        };
    }
    shown + rest
}

/// What to install: the version that the user saw. By then, the address can
/// name another one. The registry that knew it is asked first.
fn target(spec: &str, found: &Value) -> Value {
    let (name, version) = (s(&found["name"]), s(&found["version"]));
    let known = !name.is_empty() && !version.is_empty();
    let mut target = json!({"spec":spec,"options":{"enabled":true,"registry":found["registry"]}});
    match s(&found["kind"]) {
        "registry" if known => target["spec"] = json!(format!("{name}@{version}")),
        // A folder has just one version. The Harness undoes the installation
        // if it is not this one.
        "path" if known => {
            target["options"]["expected"] = json!({"name":name,"version":version});
        }
        _ => (),
    }
    target
}

/// Whether a package belongs on the screen, and in which part of it.
fn group(v: &Value) -> Option<&'static str> {
    if v["installed"] == true {
        return Some("已安装插件");
    }
    if v["optional"] == true || (v["official"] == true && v["installTarget"].is_object()) {
        return Some("实验性插件");
    }
    None
}
fn name_of(v: &Value) -> String {
    let title = localized(&v["meta"]["title"]);
    visible(title.unwrap_or_else(|| s(&v["name"]))).into_owned()
}
/// Which package it really is, beside the title that it chose for itself.
fn identity(v: &Value) -> String {
    let text = format!("包名 {} · 来源 {}", s(&v["name"]), source_of(v));
    visible(&text).into_owned()
}
fn source_of(v: &Value) -> String {
    public_address(match (s(&v["source"]), s(&v["installTarget"]["spec"])) {
        ("", _) if v["availability"] == "installation" => "随 DSH 提供",
        ("", "") => "未知",
        ("", target) => target,
        (source, _) => source,
    })
}
/// A line that is never cut.
fn whole(text: String) -> Div {
    div().text_xs().text_color(rgb(MUTED)).child(text)
}
fn text_of(v: &Value) -> String {
    localized(&v["meta"]["description"])
        .unwrap_or_else(|| s(&v["description"]))
        .to_owned()
}

impl Bundles {
    pub fn new(query: Entity<InputState>, spec: Entity<InputState>) -> Self {
        Self {
            items: Vec::new(),
            loaded: false,
            open: None,
            reading: String::new(),
            detail: None,
            parts: false,
            query,
            spec,
            adding: false,
            inspection: None,
            hidden: false,
            confirm: None,
            busy: None,
            request: String::new(),
            target: Value::Null,
            outcome: None,
        }
    }
    #[cfg(all(test, not(windows)))]
    pub fn is_busy(&self) -> bool {
        self.busy.is_some()
    }
    /// Code in the documentation on screen.
    #[cfg(all(test, not(windows)))]
    pub fn documentation(&self) -> Option<String> {
        let blocks = self.detail.as_ref()?.1.get()?;
        Some(blocks.iter().filter_map(|block| block.source()).collect())
    }
    /// Another connection does not know about requests of this one.
    pub fn disconnected(&mut self) {
        self.busy = None;
        self.confirm = None;
    }
    /// The typed address changed, so the last check no longer applies.
    pub fn spec_changed(&mut self) {
        self.inspection = None;
        self.outcome = None;
    }
}

/// Pages that dsh web shows as built-in configuration.
const BUILT_IN: [(&str, &str); 5] = [
    ("subagent", "bot"),
    ("web", "globe"),
    ("agent-loop", "refresh"),
    ("bash-sandbox", "square-terminal"),
    ("mcp-manager", "plug"),
];

impl Desktop {
    pub fn load_bundles(&mut self) {
        self.call("pluginManager/listBundles", json!({}));
        self.call("pluginManager/listPlugins", json!({}));
        self.call("settings/describe", json!({}));
    }
    pub fn open_bundle(&mut self, name: &str, cx: &mut Context<Self>) {
        self.bundles.open = Some(name.into());
        self.bundles.confirm = None;
        self.read_bundle();
        cx.notify();
    }
    /// Read the documentation of the open page. What was asked for before no
    /// longer counts.
    fn read_bundle(&mut self) {
        self.bundles.detail = None;
        self.bundles.reading = uuid::Uuid::new_v4().to_string();
        let args = json!({"name":self.bundles.open,"language":"zh"});
        let id = self.bundles.reading.clone();
        self.start(id, "pluginManager/readBundleDetail", args, None);
    }
    /// The files that the open page is about.
    fn edition(&self) -> Option<[Value; 4]> {
        let name = self.bundles.open.as_deref()?;
        let found = self
            .bundles
            .items
            .iter()
            .find(|item| item["name"] == name)?;
        let keys = ["version", "source", "installTarget", "availability"];
        Some(keys.map(|key| found[key].clone()))
    }
    /// Start a change, and lock the others until its reply.
    fn bundle_job(&mut self, busy: String, subject: String, method: &'static str, args: Value) {
        // Whichever button it comes from, and however long it was on screen.
        if self.bundles.busy.is_some() {
            return;
        }
        self.bundles.outcome = None;
        if self.start(subject, method, args, None) {
            self.bundles.busy = Some(busy);
        } else {
            let text = "未连接 Harness，没有执行。".into();
            self.bundles.outcome = Some(Outcome::failure(text));
        }
    }
    /// What the user has to confirm, and about which plugin.
    fn asked(&self) -> Option<(String, String)> {
        let (name, change) = self.bundles.confirm.as_ref()?;
        let found = self.bundles.items.iter().find(|item| item["name"] == *name);
        let plain = visible(name);
        let title = found.map_or_else(|| plain.to_string(), name_of);
        let text = match change {
            Change::Enable(true) => {
                format!("启用 {title}？插件在本机以你的权限运行，并写入共享配置。")
            }
            Change::Enable(false) => format!("停用 {title}？使用它的会话会失去相应功能。"),
            Change::Remove => format!("卸载 {title}？插件文件会从当前配置中移除。"),
        };
        let about = found.map_or_else(|| format!("包名 {plain}"), identity);
        Some((text, about))
    }
    pub fn change_bundle(&mut self, cx: &mut Context<Self>) {
        if self.bundles.busy.is_some() {
            return;
        }
        let Some((name, change)) = self.bundles.confirm.take() else {
            return;
        };
        let (busy, method, args) = match change {
            Change::Enable(enabled) => (
                format!("正在应用 {name} 的更改…"),
                "pluginManager/setBundleEnabled",
                json!({"name":name,"enabled":enabled}),
            ),
            Change::Remove => (
                format!("正在卸载 {name}…"),
                "pluginManager/removeBundle",
                json!({"name":name}),
            ),
        };
        self.bundle_job(busy, name, method, args);
        cx.notify();
    }
    pub fn inspect_spec(&mut self, cx: &mut Context<Self>) {
        let spec = self.bundles.spec.read(cx).value().trim().to_owned();
        if spec.is_empty() || self.bundles.busy.is_some() {
            return;
        }
        self.bundles.inspection = None;
        self.bundles.hidden = public_address(&spec) != spec;
        let args = json!({"spec":spec});
        self.bundle_job("正在检查…".into(), spec, "pluginManager/inspect", args);
        cx.notify();
    }
    pub fn install(&mut self, target: Value, builds: Vec<String>, cx: &mut Context<Self>) {
        // The running one needs its id to be cancelled.
        if self.bundles.busy.is_some() {
            return;
        }
        self.bundles.request = uuid::Uuid::new_v4().to_string();
        let mut args = target.clone();
        args["options"]["requestId"] = json!(self.bundles.request);
        if !builds.is_empty() {
            args["options"]["approvedBuilds"] = json!(builds);
        }
        let spec = s(&target["spec"]).to_owned();
        self.bundles.target = target;
        self.bundle_job(
            "插件安装中…".into(),
            spec,
            "pluginManager/installBundle",
            args,
        );
        cx.notify();
    }
    /// Replies about plugins, with the package or address that they are for.
    /// Returns whether the method was handled.
    pub fn bundle_reply(
        &mut self,
        subject: &str,
        method: &str,
        result: &Result<Value, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        match (method, result) {
            ("pluginManager/listBundles", Ok(list)) => {
                let before = self.edition();
                self.bundles.items = list.as_array().cloned().unwrap_or_default();
                self.bundles.loaded = true;
                // Other files have another text.
                if self.edition() != before {
                    self.read_bundle();
                }
            }
            ("pluginManager/readBundleDetail", Ok(detail)) => {
                if self.bundles.reading == subject
                    && let Some(name) = self.bundles.open.clone()
                {
                    let text = s(&detail["markdown"]).to_owned();
                    let read = move || markdown::colored(&text, 300);
                    self.bundles.detail = Some((name, Self::lay_out(None, read, |_| (), cx)));
                }
            }
            // A page without documentation is still complete.
            ("pluginManager/readBundleDetail", Err(_)) => (),
            ("pluginManager/inspect", result) => {
                self.bundles.busy = None;
                match result {
                    Ok(found) => self.bundles.inspection = Some((subject.into(), found.clone())),
                    Err(e) => {
                        let text = format!("无法获取插件信息 · {e}");
                        self.bundles.outcome = Some(Outcome::failure(text));
                    }
                }
            }
            (
                "pluginManager/setBundleEnabled"
                | "pluginManager/removeBundle"
                | "pluginManager/installBundle",
                result,
            ) => {
                self.bundles.busy = None;
                let mut outcome = match result {
                    Ok(change) => Outcome::read(change),
                    Err(e) => Outcome::failure(format!("无法确认结果，请刷新列表查看 · {e}")),
                };
                outcome.target = self.bundles.target.take();
                let changed = |change: &Value| change["error"]["code"] == "unexpected-package";
                if result.as_ref().is_ok_and(changed) {
                    self.bundles.inspection = None;
                }
                if !outcome.failed {
                    self.bundles.adding = false;
                    self.bundles.inspection = None;
                    if method == "pluginManager/removeBundle" {
                        self.bundles.open = None;
                    }
                }
                self.bundles.outcome = Some(outcome);
                self.load_bundles();
            }
            _ => return false,
        }
        cx.notify();
        true
    }
    pub fn plugins_screen(&mut self, cx: &mut Context<Self>) -> Div {
        let body = col().flex_1().min_h_0().px(px(48.)).pb_5().gap_3();
        if let Some(form) = &self.form {
            return body.child(self.form_view(form, cx));
        }
        let opened = self.bundles.open.clone().and_then(|name| {
            let found = self.bundles.items.iter().find(|item| item["name"] == name);
            found.cloned()
        });
        body.child(self.bundle_tools(opened.is_some(), cx))
            .children(self.bundle_notice(cx))
            .when(self.bundles.adding, |x| x.child(self.add_bundle(cx)))
            .map(|x| match opened {
                Some(bundle) => x.child(self.bundle_page(&bundle, cx)),
                None if self.bundles.parts => x.child(self.inventory(cx).px_0()),
                None => x.child(self.bundle_list(cx)),
            })
    }
    fn bundle_tools(&self, opened: bool, cx: &mut Context<Self>) -> Div {
        let tab = |id: &'static str, label: &'static str, parts: bool| {
            let current = self.bundles.parts == parts && !opened;
            div()
                .id(id)
                .px_1()
                .pb_1()
                .cursor_pointer()
                .text_color(rgb(if current { INK } else { MUTED }))
                .when(current, |x| x.border_b_2().border_color(rgb(BLUE)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.bundles.parts = parts;
                    this.bundles.open = None;
                    cx.notify();
                }))
        };
        row()
            .flex_shrink_0()
            .gap_4()
            .child(tab("bundle-tab", "插件", false))
            .child(tab("parts-tab", "全部组件", true))
            .child(fill())
            .child(
                div()
                    .w(px(200.))
                    .child(Input::new(&self.bundles.query).h(px(32.))),
            )
            .child(
                button("reload-bundles", "refresh", "刷新")
                    .border_1()
                    .border_color(rgb(LINE_COLOR))
                    .on_click(cx.listener(|this, _, _, _| this.load_bundles())),
            )
            .child(
                button("add-bundle", "plus", "添加插件")
                    .mark("add-bundle")
                    .border_1()
                    .border_color(rgb(LINE_COLOR))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.bundles.adding = !this.bundles.adding;
                        this.bundles.outcome = None;
                        if this.bundles.adding {
                            this.bundles.spec.update(cx, |input, cx| input.focus(w, cx));
                        }
                        cx.notify();
                    })),
            )
    }
    fn bundle_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let base = |color: u32| {
            col()
                .flex_shrink_0()
                .p_3()
                .gap_2()
                .rounded(px(10.))
                .bg(rgb(color))
                .text_size(px(13.))
        };
        if let Some(text) = &self.bundles.busy {
            let installing = !self.bundles.request.is_empty() && text.contains("安装中");
            return Some(
                base(PAPER).child(row().child(div().flex_1().child(text.clone())).when(
                    installing,
                    |x| {
                        x.child(
                            button("stop-install", "x", "取消安装")
                                .mark("stop-install")
                                .on_click(cx.listener(|this, _, _, _| {
                                    let id = this.bundles.request.clone();
                                    this.call(
                                        "pluginManager/cancelInstall",
                                        json!({"requestId":id}),
                                    );
                                })),
                        )
                    },
                )),
            );
        }
        if let Some(asked) = self.asked() {
            let (text, about) = asked.clone();
            let id = SharedString::from(format!("{text} {about}"));
            let question = div().mark(format!("text {text}")).child(text);
            let question = col().flex_1().min_w_0().gap_1().child(question);
            return Some(
                base(0xfff6e0).child(
                    row()
                        .child(question.child(whole(about.clone()).mark(format!("about {about}"))))
                        .child(button("cancel-bundle", "x", "取消").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.bundles.confirm = None;
                                cx.notify();
                            },
                        )))
                        .child(
                            primary("apply", "check", "确认")
                                .id(id)
                                .mark("confirm-bundle")
                                .on_click(once(cx.listener(move |this, _, _, cx| {
                                    // It only confirms what was there.
                                    if this.asked().as_ref() == Some(&asked) {
                                        this.change_bundle(cx);
                                    }
                                }))),
                        ),
                ),
            );
        }
        let outcome = self.bundles.outcome.as_ref()?;
        let (builds, target) = (outcome.builds.clone(), outcome.target.clone());
        // A press on the button of other scripts is not for this one.
        let asked = SharedString::from(format!("{target} {builds:?}"));
        let output: Vec<_> = outcome.output.lines().rev().take(12).collect();
        Some(
            base(if outcome.failed { 0xffeeee } else { 0xeaf7ee })
                .child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .mark(format!("text {}", outcome.text))
                                .child(outcome.text.clone()),
                        )
                        .child(button("close-outcome", "x", "").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.bundles.outcome = None;
                                cx.notify();
                            },
                        ))),
                )
                .when(!builds.is_empty(), |x| {
                    let risk = "允许后，脚本会以你的权限在本机运行，授权保存在当前 profile，之后不再询问。\
                                只在信任这些包时允许。";
                    x.child("以下包声明了安装脚本，pnpm 默认不运行：")
                        .child(col().font_family(chat::mono(cx)).children(builds.iter().map(
                            |name| {
                                let name = visible(name).into_owned();
                                div().mark(format!("text {name}")).child(name)
                            },
                        )))
                        .child(small(risk).mark(format!("text {risk}")))
                        .child(
                            row().child(
                                button("approve-builds", "check", "允许这些脚本并重试")
                                    .id(asked)
                                    .mark("approve-builds")
                                    .border_1()
                                    .border_color(rgb(LINE_COLOR))
                                    .on_click(once(cx.listener(move |this, _, _, cx| {
                                        this.install(target.clone(), builds.clone(), cx);
                                    }))),
                            ),
                        )
                })
                .when(outcome.failed && !output.is_empty(), |x| {
                    x.child(
                        col()
                            .font_family(chat::mono(cx))
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .children(output.into_iter().rev().map(|line| {
                                div().truncate().child(line.to_owned())
                            })),
                    )
                }),
        )
    }
    /// Where the user writes an address. One with a login is only there as long
    /// as they write, or when they ask for it.
    fn address_field(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        if !self.bundles.hidden {
            let input = Input::new(&self.bundles.spec).disabled(busy);
            return div().flex_1().mark("spec").child(input);
        }
        let address = public_address(self.bundles.spec.read(cx).value().trim());
        let note = "登录信息已隐藏";
        row()
            .flex_1()
            .min_w_0()
            .pl_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(LINE_COLOR))
            .child(fill().mark(format!("text {address}")).child(address))
            .child(small(note).flex_shrink_0().mark(format!("text {note}")))
            .when(!busy, |x| {
                x.child(
                    button("edit-spec", "pencil", "编辑")
                        .mark("edit-spec")
                        .on_click(cx.listener(|this, _, w, cx| {
                            this.bundles.hidden = false;
                            this.bundles.spec.update(cx, |input, cx| input.focus(w, cx));
                            cx.notify();
                        })),
                )
            })
    }
    fn add_bundle(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.bundles.busy.is_some();
        let card = col()
            .flex_shrink_0()
            .p_4()
            .gap_3()
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(LINE_COLOR))
            .child(div().font_weight(FontWeight::MEDIUM).child("添加插件"))
            .child(small(
                "输入插件的 npm 包名、Git 仓库地址或本地目录路径。插件以你的权限运行，请确认来源可信。",
            ))
            .child(
                row()
                    .child(self.address_field(busy, cx))
                    .child(
                        button("inspect-spec", "search", "检查")
                            .mark("inspect-spec")
                            .border_1()
                            .border_color(rgb(LINE_COLOR))
                            .on_click(cx.listener(|this, _, _, cx| this.inspect_spec(cx))),
                    ),
            );
        let Some((spec, found)) = &self.bundles.inspection else {
            return card;
        };
        if found["status"] == "refused" {
            let reason = match s(&found["problem"]) {
                "already-installed" => "该插件已安装。如需升级，请卸载后重新安装。",
                "not-found" => "未找到相关插件。",
                "not-a-package" => "该路径不存在或不是有效的插件包。",
                "not-a-bundle" => "这个包没有声明组合包，无法作为插件安装。",
                "network" => "无法连接插件源，请检查网络后重试。",
                "invalid-spec" => "无法识别这个包名或地址。",
                _ => s(&found["reason"]),
            };
            let reason = public(reason);
            return card.child(
                small(reason.clone())
                    .mark(format!("text {reason}"))
                    .text_color(rgb(RED)),
            );
        }
        let version = match (s(&found["version"]), s(&found["registry"])) {
            ("", _) => String::new(),
            (version, registry) if found["kind"] == "registry" && !registry.is_empty() => {
                format!("v{version} · 首选源 {}", public_address(registry))
            }
            (version, _) => format!("v{version}"),
        };
        let title = match s(&found["name"]) {
            "" => public_address(spec),
            name => name.to_owned(),
        };
        // An address can look as if it named another one.
        let host = found["host"].as_str().map(|host| format!("下载自 {host}"));
        let host = host.map(|text| visible(&text).into_owned());
        let about = s(&found["description"]);
        let texts = [version.as_str(), title.as_str(), about];
        let [version, title, about] = texts.map(|text| visible(text).into_owned());
        let target = target(spec, found);
        // The same for a package that was checked again.
        let asked = SharedString::from(target.to_string());
        card.child(
            row()
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            row()
                                .child(
                                    div()
                                        .min_w_0()
                                        .mark(format!("text {title}"))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(title),
                                )
                                .when(!version.is_empty(), |x| {
                                    x.child(small(version.clone()).mark(format!("text {version}")))
                                }),
                        )
                        .children(host.map(|text| whole(text.clone()).mark(format!("text {text}"))))
                        .child(small(about.clone()).mark(format!("text {about}")))
                        .when(found["bundle"].is_null(), |x| {
                            x.child(small("下载后才能确认它是不是插件。"))
                        }),
                )
                .when(!busy, |x| {
                    x.child(
                        primary("apply", "check", "安装")
                            .id(asked)
                            .mark("install-bundle")
                            .on_click(once(cx.listener(move |this, _, _, cx| {
                                this.install(target.clone(), Vec::new(), cx);
                            }))),
                    )
                }),
        )
    }
    fn bundle_list(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let query = self.bundles.query.read(cx).value().trim().to_lowercase();
        let found = |texts: [&str; 3]| {
            query.is_empty()
                || texts
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
        };
        let heading = |text: &'static str| {
            div()
                .pt_3()
                .pb_1()
                .font_weight(FontWeight::MEDIUM)
                .child(text)
        };
        let pages: Vec<_> = BUILT_IN
            .iter()
            .filter(|(ns, _)| self.settings.iter().any(|view| view["ns"] == *ns))
            .map(|(ns, pic)| (*ns, *pic, form::describe(&self.plugins, ns)))
            .filter(|(ns, _, (title, text))| found([ns, title, text]))
            .collect();
        let mut list = col()
            .id("bundle-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if !pages.is_empty() {
            list = list.child(heading("内置插件配置"));
        }
        for (ns, pic, (title, text)) in pages {
            list = list.child(
                entry(ns, pic, title, None, text)
                    .mark(format!("page-{ns}"))
                    .children(self.unsaved(ns))
                    .child(icon("chevron-right").size(px(14.)).text_color(rgb(MUTED)))
                    .on_click(cx.listener(move |this, _, w, cx| this.open_form(ns, w, cx))),
            );
        }
        let mut empty = true;
        for part in ["已安装插件", "实验性插件"] {
            let bundles: Vec<_> = self
                .bundles
                .items
                .iter()
                .filter(|item| group(item) == Some(part))
                .filter(|item| found([s(&item["name"]), &name_of(item), &text_of(item)]))
                .collect();
            if bundles.is_empty() {
                continue;
            }
            empty = false;
            list = list.child(heading(part));
            for bundle in bundles {
                let name = s(&bundle["name"]).to_owned();
                let open = name.clone();
                let (title, which) = (name_of(bundle), Some(identity(bundle)));
                list = list.child(
                    entry(&name, "plugin-pinwheel", title, which, text_of(bundle))
                        .mark(format!("bundle-{name}"))
                        .child(self.bundle_switch(bundle, cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_bundle(&open, cx))),
                );
            }
        }
        list.when(empty && self.bundles.loaded, |x| {
            x.child(small("没有匹配的插件").py_4())
        })
        .when(!self.bundles.loaded, |x| {
            x.child(small("正在读取插件…").py_4())
        })
    }
    fn bundle_switch(&self, bundle: &Value, cx: &mut Context<Self>) -> Div {
        let name = s(&bundle["name"]).to_owned();
        let enabled = bundle["enabled"] == true;
        if bundle["error"].is_object() {
            return small("异常").text_color(rgb(RED)).flex_shrink_0();
        }
        if bundle["readOnlyReason"].is_string() {
            return small(if enabled { "已启用" } else { "已禁用" }).flex_shrink_0();
        }
        let busy = self.bundles.busy.is_some();
        if bundle["availability"] == "missing" {
            let spec = s(&bundle["installTarget"]["spec"]).to_owned();
            return div().flex_shrink_0().child(
                button("get-bundle", "download", "安装")
                    .id(SharedString::from(format!("get-{name}")))
                    .mark(format!("get-{name}"))
                    .border_1()
                    .border_color(rgb(LINE_COLOR))
                    .when(busy, |x| x.opacity(0.45))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        if this.bundles.busy.is_some() {
                            return;
                        }
                        this.bundles.adding = true;
                        this.bundles
                            .spec
                            .update(cx, |input, cx| input.set_value(spec.clone(), w, cx));
                        this.inspect_spec(cx);
                    })),
            );
        }
        div().flex_shrink_0().child(
            form::toggle(SharedString::from(format!("switch-{name}")), enabled)
                .mark(format!("switch-{name}"))
                .when(!busy, |x| {
                    x.on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.bundles.outcome = None;
                        this.bundles.confirm = Some((name.clone(), Change::Enable(!enabled)));
                        cx.notify();
                    }))
                }),
        )
    }
    fn bundle_page(&self, bundle: &Value, cx: &mut Context<Self>) -> Stateful<Div> {
        let name = s(&bundle["name"]).to_owned();
        let source = source_of(bundle);
        let version = match s(&bundle["version"]) {
            "" => s(&bundle["installTarget"]["version"]),
            version => version,
        };
        let removable = bundle["removable"] == true && self.bundles.busy.is_none();
        let remove = name.clone();
        let parts: Vec<_> = bundle["rows"].as_array().cloned().unwrap_or_default();
        let detail = self
            .bundles
            .detail
            .as_ref()
            .filter(|(ready, _)| *ready == name)
            .and_then(|(_, blocks)| blocks.get().cloned());
        col()
            .id("bundle-page")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3()
            .child(
                row()
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name_of(bundle)),
                    )
                    .child(fill())
                    .when(removable, |x| {
                        x.child(
                            button("remove-bundle", "trash", "卸载")
                                .mark("remove-bundle")
                                .text_color(rgb(RED))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.bundles.outcome = None;
                                    this.bundles.confirm = Some((remove.clone(), Change::Remove));
                                    cx.notify();
                                })),
                        )
                    })
                    .child(self.bundle_switch(bundle, cx)),
            )
            .child(div().text_color(rgb(MUTED)).child(text_of(bundle)))
            .child(small(format!("{name}  ·  v{version}  ·  {source}")))
            .when(bundle["error"].is_object(), |x| {
                let error = &bundle["error"];
                let text = format!("{} {}", s(&error["code"]), s(&error["diagnostic"]));
                x.child(small(text).text_color(rgb(RED)))
            })
            .when_some(detail.filter(|blocks| !blocks.is_empty()), |x, blocks| {
                x.child(
                    div().max_w(px(720.)).children(
                        blocks
                            .iter()
                            .enumerate()
                            .map(|(i, block)| chat::block(2_000_000 + i, block, cx)),
                    ),
                )
            })
            .when(!parts.is_empty(), |x| {
                x.child(
                    div()
                        .pt_2()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("包含的组件（{}）", parts.len())),
                )
            })
            .children(parts.iter().enumerate().map(|(i, part)| {
                let live = self
                    .plugins
                    .iter()
                    .find(|plugin| plugin["entryId"] == part["entryId"]);
                let status = match live.map(|plugin| s(&plugin["phase"])) {
                    Some("active") => "运行中",
                    Some("failed") => "异常",
                    Some("pending" | "loading") => "加载中",
                    _ => "未运行",
                };
                let id = s(&part["rowId"]).to_owned();
                let title = localized(&part["meta"]["title"]).unwrap_or(&id).to_owned();
                let page = self.settings.iter().any(|view| view["ns"] == id);
                row()
                    .id(("part", i))
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(0xf0f1f3))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(13.)).child(title))
                            .child(small(
                                localized(&part["meta"]["description"])
                                    .unwrap_or_else(|| s(&part["moduleName"]))
                                    .to_owned(),
                            )),
                    )
                    .child(small(status).flex_shrink_0())
                    .when(page, |x| {
                        x.child(
                            button("configure-part", "settings", "配置")
                                .id(("configure-part", i))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_form(&id, w, cx);
                                })),
                        )
                    })
            }))
            .child(
                row()
                    .pt_2()
                    .child(small("插件自带的网页界面用 React 编写，只能在网页中显示。"))
                    .child(button("web-bundle", "external-link", "打开网页").on_click(
                        cx.listener(|this, _, _, cx| {
                            if !this.url.is_empty() {
                                cx.open_url(&this.url);
                            }
                        }),
                    )),
            )
    }
}

fn entry(
    id: &str,
    pic: &'static str,
    title: String,
    which: Option<String>,
    text: String,
) -> Stateful<Div> {
    row()
        .id(SharedString::from(format!("entry-{id}")))
        .py(px(9.))
        .gap_3()
        .cursor_pointer()
        .child(
            row()
                .size(px(46.))
                .flex_shrink_0()
                .justify_center()
                .rounded_xl()
                .border_1()
                .border_color(rgb(LINE_COLOR))
                .child(icon(pic).text_color(rgb(BLUE)).size(px(22.))),
        )
        .child(
            col()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(title))
                .children(which.map(|which| whole(which.clone()).mark(format!("text {which}"))))
                .child(small(text)),
        )
}

#[cfg(test)]
mod tests {
    use super::{Outcome, group, source_of};
    use serde_json::json;
    #[test]
    fn outcomes_explain_what_happened() {
        let read = |v| Outcome::read(&v);
        let done =
            read(json!({"application":"applied","stage":"enable","target":"a","enabled":false}));
        assert_eq!((done.text.as_str(), done.failed), ("已停用 a", false));
        let restart =
            read(json!({"application":"restart-required","stage":"install","target":"a"}));
        assert!(!restart.failed && restart.text.contains("重启"));
        let failed = read(
            json!({"application":"failed","stage":"install","target":"a",
            "packageResult":{"kind":"network","output":"ERR\n"}}),
        );
        assert_eq!(failed.text, "安装失败 · 无法连接插件源，请检查网络。");
        assert_eq!((failed.failed, failed.output.as_str()), (true, "ERR"));
        // Scripts that are still undecided are not the reason of every failure.
        let install = |kind: &str| {
            read(
                json!({"application":"failed","stage":"install","pendingBuilds":["x@1"],
                "packageResult":{"kind":kind}}),
            )
        };
        assert!(install("build-blocked").text.contains("安装脚本"));
        assert_eq!(install("build-blocked").builds, ["x@1"]);
        assert_eq!(install("unknown").builds, ["x@1"]);
        assert_eq!(install("network").text, failed.text);
        assert!(install("network").builds.is_empty());
        let odd = read(
            json!({"application":"failed","error":{"code":"operation-error","diagnostic":"EIO"}}),
        );
        assert!(odd.text.ends_with("EIO"));
        // The Harness can turn to another registry than that on the card.
        let (first, second) = ("https://a.example/", "https://b.example/");
        let from = |registries| {
            read(
                json!({"application":"applied","stage":"install","target":"a",
                "registries":registries}),
            )
            .text
        };
        assert_eq!(from(json!([first])), "已安装 a");
        for (used, name) in [(json!(second), second), (json!(null), "默认安装源")] {
            let told = format!("已安装 a。首选源不可用，已改用 {name}");
            assert_eq!(from(json!([first, used])), told);
        }
        let blocked = read(
            json!({"application":"failed","stage":"install","pendingBuilds":["x@1"],
            "packageResult":{"kind":"build-blocked"},"registries":[first, second]}),
        );
        assert!(blocked.text.ends_with(second), "{}", blocked.text);
    }
    /// Who may read a registry is part of its address, also in what pnpm says.
    #[test]
    fn a_login_in_an_address_is_not_shown() {
        let (own, next) = ("https://me:secret@a.example/", "HTTPS://token@b.example");
        let git = "git+https://me:p@ss@c.example/x.git";
        let done = Outcome::read(
            &json!({"application":"applied","stage":"install","target":git,
            "registries":[own, next]}),
        );
        let told = "已安装 git+https://c.example/x.git。首选源不可用，已改用 HTTPS://b.example";
        assert_eq!(done.text, told);
        let pnpm = format!("GET {own}x: 401\nsee http://me@b.example, or a@b.example\n");
        let failed = Outcome::read(
            &json!({"application":"failed","stage":"install","target":"x",
            "error":{"diagnostic":pnpm},"packageResult":{"output":pnpm}}),
        );
        let told = "GET https://a.example/x: 401\nsee http://b.example, or a@b.example";
        assert!(failed.text.trim().ends_with(told), "{}", failed.text);
        assert_eq!(failed.output, told);
        assert_eq!(
            Outcome::failure(format!("x {own}")).text,
            "x https://a.example/"
        );
        // Another protocol needs the name, and only the password is a secret.
        for (address, told) in [
            (
                "git+ssh://me:p@ss@a.example:22/x",
                "git+ssh://me@a.example:22/x",
            ),
            ("SSH://me:@a.example/x", "SSH://me@a.example/x"),
            ("ftp://:secret@a.example/x", "ftp://@a.example/x"),
            ("ssh://me:p\\ss@a.example/x", "ssh://me@a.example/x"),
            // More slashes change nothing for these.
            (
                "git+https:///me:secret@a.example/x/y",
                "git+https:///a.example/x/y",
            ),
            ("https:///\\me:secret@a.example/x", "https:///\\a.example/x"),
        ] {
            assert_eq!(Outcome::failure(address.into()).text, told);
        }
        // These name no login, or one without a secret.
        for address in [
            "x@1",
            "github:a/x",
            "ssh://git@a.example/x",
            "git+ssh://git@a.example:22/x",
            "ssh://a.example:22/@x:y",
            "http://a.example/@x/y",
            "ssh:///me:x@a.example/y",
            // The host is already named here, and "@" is part of the rest.
            "git+https://a.example#topic@b.example/v2",
            "git+ssh://a.example#topic@b.example/v2",
            "git+https://a.example?topic@b.example/v2",
            "git://a.example?topic@b.example/v2",
            "https://a.example\\@b.example/v2",
        ] {
            assert_eq!(Outcome::failure(address.into()).text, address);
        }
    }
    /// A space ends an address in a text, but not one that stands alone.
    #[test]
    fn a_login_with_a_space_is_not_shown() {
        for (address, told) in [
            ("https://me:p ss@a.example/x", "https://a.example/x"),
            (
                "https://b.example\u{3000}@a.example/x",
                "https://a.example/x",
            ),
            ("ssh://me:p ss@a.example/x", "ssh://me@a.example/x"),
        ] {
            let item = json!({"name":"x","source":address});
            assert_eq!(source_of(&item), told);
            let done = json!({"application":"applied","stage":"install","target":address,
                "registries":["a", address]});
            let told = format!("已安装 {told}。首选源不可用，已改用 {told}");
            assert_eq!(Outcome::read(&done).text, told);
        }
    }
    #[test]
    fn only_packages_a_user_can_manage_are_listed() {
        assert_eq!(group(&json!({"installed":true})), Some("已安装插件"));
        assert_eq!(
            group(&json!({"optional":true,"official":true})),
            Some("实验性插件")
        );
        assert_eq!(
            group(&json!({"official":true,"installTarget":{"spec":"a@1"}})),
            Some("实验性插件")
        );
        assert_eq!(
            group(&json!({"readOnlyReason":"management-required"})),
            None
        );
    }
}
