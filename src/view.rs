use super::*;
use gpui_component::input::{Input, Textarea};
use timeline::{Role, Row};

const INK: u32 = 0x101318;
const MUTED: u32 = 0x797f89;
const BLUE: u32 = 0x487fff;
const TINT: u32 = 0xebecee;
const LINE: u32 = 0xdddddd;
const PAPER: u32 = 0xf9fafb;
const GREEN: u32 = 0x08836b;

// Direct-mapped cache for the viewport, independent of history length.
// Compare content too: prepending pages and streaming can reuse an index.
#[derive(Default)]
pub(super) struct VisibleText([SharedString; 32]);

impl VisibleText {
    fn get(&mut self, index: usize, body: &str) -> SharedString {
        let text = body.trim_end_matches('\n');
        let slot = &mut self.0[index % self.0.len()];
        if slot.as_ref() != text {
            *slot = SharedString::from(text.to_owned());
        }
        slot.clone()
    }
}

fn row() -> Div {
    div().flex().items_center().gap_2()
}
fn col() -> Div {
    div().flex().flex_col()
}
fn fill() -> Div {
    div().flex_1().min_w_0()
}

pub(super) fn localized(v: &Value) -> Option<&str> {
    v.as_str()
        .or_else(|| v["zh"].as_str())
        .or_else(|| v["zh-cn"].as_str())
        .or_else(|| v["en"].as_str())
}
fn native_plugin(module: &str) -> Option<(Panel, &'static str)> {
    Some(match module.strip_prefix("@deepseek-ai/dsh-client-ui-")? {
        "agent-preset" => (Panel::Modes, "会话模式"),
        "permission-presets" => (Panel::Permissions, "访问模式"),
        "settings-models" => (Panel::Models, "模型"),
        "schedule" => (Panel::Tasks, "任务"),
        "workspace" => (Panel::Workspaces, "工作区"),
        _ => return None,
    })
}

fn folder_title(name: &str) -> &str {
    if name == "default-workspace" {
        "默认工作区"
    } else {
        name
    }
}
fn mode_name(id: &str) -> &str {
    match id {
        "standard" => "标准模式",
        "chat" => "聊天模式",
        "ptc" => "PTC 模式",
        "minimal" => "极简模式",
        "cordis" => "创造模式",
        _ => id,
    }
}
fn permission_name(id: &str) -> &str {
    match id {
        "read-only" => "只读",
        "workspace-write" => "工作区内修改",
        "danger-full-access" => "完全访问",
        "custom" => "自定义",
        "auto" => "自动审核",
        _ => id,
    }
}
fn arrow() -> Svg {
    icon("chevron-down").size(px(11.)).text_color(rgb(MUTED))
}
fn icon(name: &'static str) -> Svg {
    let icon = match name {
        "agent-preset" => svg().data(include_bytes!("../assets/agent-preset.svg")),
        "apps-add-compact" => svg().data(include_bytes!("../assets/apps-add-compact.svg")),
        "archive" => svg().data(include_bytes!("../assets/archive.svg")),
        "brand" => svg().data(include_bytes!("../assets/brand.svg")),
        "check" => svg().data(include_bytes!("../assets/check.svg")),
        "chevron-down" => svg().data(include_bytes!("../assets/chevron-down.svg")),
        "chevron-right" => svg().data(include_bytes!("../assets/chevron-right.svg")),
        "clock" => svg().data(include_bytes!("../assets/clock.svg")),
        "close" => svg().data(include_bytes!("../assets/close.svg")),
        "copy" => svg().data(include_bytes!("../assets/copy.svg")),
        "cordis-plugin" => svg().data(include_bytes!("../assets/cordis-plugin.svg")),
        "ellipsis" => svg().data(include_bytes!("../assets/ellipsis.svg")),
        "fish" => svg().data(include_bytes!("../assets/fish.svg")),
        "flat-list" => svg().data(include_bytes!("../assets/flat-list.svg")),
        "folder-close" => svg().data(include_bytes!("../assets/folder-close.svg")),
        "folder-open" => svg().data(include_bytes!("../assets/folder-open.svg")),
        "new-chat" => svg().data(include_bytes!("../assets/new-chat.svg")),
        "panel-left" => svg().data(include_bytes!("../assets/panel-left.svg")),
        "pin" => svg().data(include_bytes!("../assets/pin.svg")),
        "plugin-pinwheel" => svg().data(include_bytes!("../assets/plugin-pinwheel.svg")),
        "plus" => svg().data(include_bytes!("../assets/plus.svg")),
        "project-add" => svg().data(include_bytes!("../assets/project-add.svg")),
        "refresh" => svg().data(include_bytes!("../assets/refresh.svg")),
        "search" => svg().data(include_bytes!("../assets/search.svg")),
        "send" => svg().data(include_bytes!("../assets/send.svg")),
        "settings" => svg().data(include_bytes!("../assets/settings.svg")),
        "shield" => svg().data(include_bytes!("../assets/shield.svg")),
        "sliders-two" => svg().data(include_bytes!("../assets/sliders-two.svg")),

        _ => svg().path(format!("icons/{name}.svg")),
    };
    icon.text_color(rgb(INK)).size(px(16.)).flex_shrink_0()
}
fn button_base(id: &'static str, pic: &'static str, label: &str) -> Stateful<Div> {
    row()
        .id(id)
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .px_2()
        .h_8()
        .flex_shrink_0()
        .justify_center()
        .child(
            icon(pic).text_color(if matches!(id, "web" | "apply" | "save-key" | "send") {
                white()
            } else {
                rgb(INK).into()
            }),
        )
        .when(!label.is_empty(), |x| x.child(label.to_string()))
}
fn button(id: &'static str, pic: &'static str, label: &str) -> Stateful<Div> {
    button_base(id, pic, label).hover(|x| x.bg(rgb(TINT)))
}
fn primary(id: &'static str, pic: &'static str, label: &str) -> Stateful<Div> {
    button_base(id, pic, label)
        .bg(rgb(BLUE))
        .text_color(white())
        .hover(|x| x.bg(rgb(0x244fd5)))
}
fn small(label: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(rgb(MUTED))
        .truncate()
        .child(label.into())
}
fn title(v: &Value) -> String {
    if s(&v["title"]).is_empty() {
        "未命名会话".into()
    } else {
        s(&v["title"]).into()
    }
}

impl Panel {
    fn dialog(self) -> bool {
        matches!(
            self,
            Self::Settings | Self::Models | Self::Permissions | Self::Modes | Self::Workspaces
        )
    }
}

impl Desktop {
    fn panel_button(
        &self,
        button: Stateful<Div>,
        panel: Panel,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // The first submission already captured these choices. Keep editing
        // the next draft possible without offering changes that would be lost.
        let option = matches!(panel, Panel::Models | Panel::Modes | Panel::Permissions);
        if option && self.pending.is_some() {
            return button.opacity(0.5).cursor(CursorStyle::OperationNotAllowed);
        }
        button.on_click(cx.listener(move |this, _, _, cx| {
            if !option || this.pending.is_none() {
                this.panel(panel, cx);
            }
        }))
    }
    fn nav(
        &self,
        id: &'static str,
        pic: &'static str,
        label: &str,
        panel: Panel,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button(id, pic, label)
            .justify_start()
            .gap(px(6.))
            .h(px(34.))
            .when(self.panel == panel, |x| x.bg(rgb(TINT)))
            .map(|button| self.panel_button(button, panel, cx))
    }
    fn toggle_sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        button("side", "panel-left", "")
            .text_color(rgb(MUTED))
            .on_click(cx.listener(|this, _, _, cx| {
                this.sidebar = !this.sidebar;
                cx.notify();
            }))
    }
    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        col()
            .w(px(280.))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(PAPER))
            .border_r_1()
            .border_color(rgb(LINE))
            .px_3()
            .pt(px(16.))
            .pb(px(9.))
            .child(
                row()
                    .h(px(40.))
                    .pl_1()
                    .mr(px(-6.))
                    .child(icon("brand").w(px(185.)).h(px(24.)))
                    .child(fill())
                    .child(self.toggle_sidebar(cx)),
            )
            .child(
                button("new", "new-chat", "新会话")
                    .h(px(38.))
                    .mt(px(10.))
                    .mb(px(17.))
                    .gap(px(5.))
                    .bg(white())
                    .border_1()
                    .border_color(rgb(LINE))
                    .rounded(px(10.))
                    .font_weight(FontWeight::MEDIUM)
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.select(String::new(), w, cx);
                        this.composer.update(cx, |input, cx| input.focus(w, cx));
                    })),
            )
            .child(self.nav("plugins", "plugin-pinwheel", "插件", Panel::Plugins, cx))
            .child(self.nav("tasks", "clock", "自动化任务", Panel::Tasks, cx))
            .child(self.nav("extra", "apps-add-compact", "更多", Panel::More, cx))
            .child(
                row()
                    .mt(px(10.))
                    .h(px(34.))
                    .pl_2()
                    .gap_0()
                    .mr(px(-5.))
                    .text_color(rgb(MUTED))
                    .child("工作区")
                    .child(fill())
                    .child(button("search", "search", "").on_click(cx.listener(
                        |this, _, w, cx| {
                            this.searching = !this.searching;
                            this.search.update(cx, |i, cx| {
                                if this.searching {
                                    i.focus(w, cx)
                                } else {
                                    i.set_value("", w, cx)
                                }
                            });
                            // Programmatic set_value suppresses InputEvent::Change.
                            if !this.searching {
                                this.search_sessions(false, cx);
                            }
                            cx.notify();
                        },
                    )))
                    .child(
                        button("group", "sliders-two", "")
                            .when(self.registry.flat, |x| x.bg(rgb(TINT)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.registry.flat = !this.registry.flat;
                                this.filter();
                                cx.notify();
                            })),
                    )
                    .child(
                        button("add", "project-add", "")
                            .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
                    ),
            )
            .when(self.searching, |x| x.child(Input::new(&self.search)))
            .when(self.searching && !self.results.query.is_empty(), |x| {
                let note = if self.results.note.is_empty() && self.filtered.is_empty() {
                    "没有匹配的会话"
                } else {
                    self.results.note
                };
                x.when(!note.is_empty() || self.results.more, |x| {
                    x.child(row().pl_2().child(small(note)).child(fill()).when(
                        self.results.more,
                        |r| {
                            r.child(
                                button("more-matches", "chevron-down", "更多结果")
                                    .text_xs()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_sessions(true, cx);
                                        cx.notify();
                                    })),
                            )
                        },
                    ))
                })
            })
            .child(
                uniform_list(
                    "sessions",
                    self.filtered.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                        range.filter_map(|i| this.entry(i, cx)).collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .min_h_0(),
            )
            .child(self.nav("options", "ellipsis", "更多", Panel::Settings, cx))
    }
    fn entry(&self, i: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let excerpts = !self.results.hits.is_empty();
        let base = row()
            .id(("entry", i))
            .w_full()
            .h(px(if excerpts { 50. } else { 34. }))
            .gap(px(6.))
            .rounded(px(8.))
            .cursor_pointer()
            .px_2()
            .hover(|x| x.bg(rgb(TINT)));
        Some(match self.filtered.get(i)?.clone() {
            workspace::Entry::Folder(id, label) => {
                let closed = self.registry.collapsed.contains(&id);
                base.child(
                    icon(if id == "pins" {
                        "pin"
                    } else if closed {
                        "folder-close"
                    } else {
                        "folder-open"
                    })
                    .text_color(rgb(if closed { MUTED } else { BLUE })),
                )
                .child(fill().truncate().child(folder_title(&label).to_string()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.registry.collapsed.remove(&id) {
                        this.registry.collapsed.insert(id.clone());
                    }
                    if !id.is_empty() && id != "pins" {
                        this.choose_workspace(&id);
                    }
                    this.filter();
                    cx.notify();
                }))
            }
            workspace::Entry::Session(index) => {
                let v = self.sessions.get(index)?;
                let sid = s(&v["sessionId"]).to_owned();
                let active = sid == self.session;
                let pinned = self.registry.pinned.contains(&sid);
                let pin = if pinned {
                    "workspace/unpinSession"
                } else {
                    "workspace/pinSession"
                };
                base.pl(px(if self.registry.flat { 8. } else { 30. }))
                    .when(active, |x| x.bg(rgb(TINT)))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(title(v)))
                            .when(excerpts, |x| {
                                let excerpt = self
                                    .results
                                    .hits
                                    .get(&sid)
                                    .map_or(s(&v["cwd"]), String::as_str);
                                x.child(small(excerpt.to_owned()))
                            }),
                    )
                    .when(v["running"] == true, |x| {
                        x.child(div().size_2().rounded_full().bg(rgb(BLUE)))
                    })
                    .when(active, |x| {
                        x.child(
                            button("pin", "pin", "")
                                .w(px(22.))
                                .opacity(if pinned { 1. } else { 0.5 })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.call(pin, json!({"request":{"sessionId":this.session}}));
                                })),
                        )
                    })
                    .on_click(cx.listener(move |this, _, w, cx| this.select(sid.clone(), w, cx)))
            }
        })
    }
    fn header(&self, cx: &mut Context<Self>) -> Div {
        let current = self.current();
        let chat = matches!(self.panel, Panel::Chat | Panel::Trace) || self.panel.dialog();
        let home = chat && self.session.is_empty();
        let label = match if self.panel.dialog() {
            Panel::Chat
        } else {
            self.panel
        } {
            Panel::Chat | Panel::Trace => current.map(title).unwrap_or_default(),
            Panel::Detail => self
                .detail
                .as_ref()
                .map(|d| d.title.clone())
                .unwrap_or_default(),
            Panel::Models => "选择模型".into(),
            Panel::Permissions => "访问模式".into(),
            Panel::Modes => "会话模式".into(),
            Panel::Tasks => "自动化任务".into(),
            Panel::Workspaces => "选择工作区".into(),
            Panel::Plugins => "插件".into(),
            Panel::Settings => "设置".into(),
            Panel::More => "更多".into(),
        };
        let mut top = row()
            .h(px(if chat { 46. } else { 70. }))
            .pl(px(if chat { 28. } else { 48. }))
            .pr(px(10.))
            .flex_shrink_0()
            .when(!self.sidebar, |x| x.child(self.toggle_sidebar(cx)));
        if self.renaming {
            top = top
                .child(fill().child(Input::new(&self.title_input)))
                .child(
                    button("save", "check", "保存")
                        .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                )
                .child(
                    button("close", "close", "").on_click(cx.listener(|this, _, _, cx| {
                        this.renaming = false;
                        cx.notify()
                    })),
                );
        } else if !chat {
            top = top
                .child(
                    div()
                        .text_size(px(21.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(label),
                )
                .child(fill())
                .child(
                    button("back", "close", "")
                        .on_click(cx.listener(|this, _, _, cx| this.panel(Panel::Chat, cx))),
                );
        } else {
            top = top
                .when(home && self.pending.is_some(), |x| {
                    x.child(small("正在提交，请稍后再更改模型、访问模式或 Agent 预设"))
                })
                .when(!home, |x| {
                    x.child(div().truncate().min_w_0().child(label)).child(
                        button("mode", "agent-preset", mode_name(self.mode_id()))
                            .text_color(rgb(MUTED))
                            .text_xs()
                            .map(|button| self.panel_button(button, Panel::Modes, cx)),
                    )
                })
                .child(fill())
                .when(self.timeline.before.is_some(), |x| {
                    x.child(
                        button(
                            "older",
                            "clock",
                            if self.loading_page {
                                "加载中"
                            } else {
                                "更早消息"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.loading_page
                                && let (Some(seq), Some(tx)) = (this.timeline.before, &this.jobs)
                            {
                                this.loading_page = true;
                                let _ = tx.send(Job::Older(this.epoch, this.session.clone(), seq));
                                cx.notify();
                            }
                        })),
                    )
                })
                .when(!home, |x| {
                    x.child(button("tail", "arrow-down", "").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.wheel.clear();
                            this.list.set_follow_mode(FollowMode::Tail);
                            cx.notify();
                        },
                    )))
                    .child(button("rename", "pencil", "").on_click(cx.listener(
                        |this, _, w, cx| {
                            let text = this.current().map(title).unwrap_or_default();
                            this.renaming = true;
                            this.title_input.update(cx, |input, cx| {
                                input.set_value(text, w, cx);
                                input.focus(w, cx);
                                input.select_all(w, cx);
                            });
                            cx.notify();
                        },
                    )))
                })
                .child(button("inspector", "panel-right", "").on_click(cx.listener(
                    |this, _, w, cx| {
                        this.inspector = !this.inspector;
                        if this.inspector && w.viewport_size().width < px(860.) {
                            this.sidebar = false;
                        }
                        cx.notify()
                    },
                )));
        }
        col().flex_shrink_0().child(top).when(chat && !home, |x| {
            x.child(
                row()
                    .pl(px(28.))
                    .gap(px(30.))
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .children(
                        [
                            ("chat", "对话", Panel::Chat),
                            ("trace", "轨迹", Panel::Trace),
                        ]
                        .map(|(id, text, panel)| {
                            div()
                                .id(id)
                                .h(px(29.))
                                .text_size(px(13.))
                                .text_color(rgb(MUTED))
                                .cursor_pointer()
                                .when(self.panel == panel, |x| {
                                    x.text_color(rgb(BLUE)).border_b_2().border_color(rgb(BLUE))
                                })
                                .child(text)
                                .on_click(cx.listener(move |this, _, _, cx| this.panel(panel, cx)))
                        }),
                    ),
            )
        })
    }
    fn inspector(&self, cx: &mut Context<Self>) -> Div {
        let folder = if self.session.is_empty() {
            self.registry.current()
        } else {
            self.registry.for_session(&self.session)
        };
        let cwd = self.current().and_then(|v| v["cwd"].as_str());
        col()
            .w(px(240.))
            .h_full()
            .border_l_1()
            .border_color(rgb(LINE))
            .p_4()
            .gap_3()
            .child(
                row()
                    .child("工作区")
                    .child(fill())
                    .child(
                        button("hide", "close", "").on_click(cx.listener(|this, _, _, cx| {
                            this.inspector = false;
                            cx.notify()
                        })),
                    ),
            )
            .child(
                col()
                    .id("workspace-paths")
                    .max_h(relative(0.45))
                    .overflow_y_scroll()
                    .gap_2()
                    .when_some(cwd, |x, path| {
                        x.child(small("会话目录"))
                            .child(div().text_sm().child(path.to_owned()))
                    })
                    .when_some(folder, |x, f| {
                        x.child(small(format!(
                            "{} · 工作区目录",
                            folder_title(s(&f["title"]))
                        )))
                        .children(
                            self.registry
                                .directories(f)
                                .into_iter()
                                .map(|path| div().text_sm().child(path.to_owned())),
                        )
                    })
                    .when(folder.is_none() && cwd.is_none(), |x| {
                        x.child(small("未选择工作区"))
                    }),
            )
            .child(small("模型"))
            .child(div().text_sm().child(self.model_label()))
            .child(small("会话 ID"))
            .child(div().text_xs().child(self.session.clone()))
            .child(
                button("sync", "refresh", "刷新会话")
                    .on_click(cx.listener(|this, _, w, cx| this.resync(w, cx))),
            )
    }
    fn message(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        if let Some(b) = &mut self.bench {
            b.draws += 1;
        }
        let Some(Row {
            role,
            label,
            body,
            detail,
        }) = self.timeline.rows.get(index)
        else {
            return div().into_any_element();
        };
        let heading = !label.is_empty();
        let user = *role == Role::User;
        let compact = matches!(role, Role::Tool | Role::Thinking | Role::Note);
        let copy = button("copy", "copy", "")
            .size(px(26.))
            .opacity(0.6)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(this.timeline.copy_text(index)));
            }));
        let text = self.visible_text.get(index, body);
        let mut item = col()
            .w_full()
            .max_w(px(680.))
            .when(heading, |x| x.pt(px(if compact { 5. } else { 16. })));
        if compact || *role == Role::Error {
            item =
                item.child(
                    row()
                        .rounded_md()
                        .bg(rgb(if *role == Role::Error {
                            0xffeeee
                        } else {
                            PAPER
                        }))
                        .px_2()
                        .py_1()
                        .child(icon("chevron-right").text_color(rgb(MUTED)))
                        .child(small(label.clone()).max_w(px(190.)))
                        .child(small(text).flex_1().min_w_0())
                        .when(detail.is_some(), |x| {
                            x.child(button("inspect", "maximize-2", "展开").on_click(
                                cx.listener(move |this, _, _, cx| this.expand(index, cx)),
                            ))
                        })
                        .child(copy),
                );
        } else {
            item = item
                .when(user, |x| x.items_end())
                .when(heading && !user, |x| {
                    x.child(
                        row()
                            .mb(px(12.))
                            .pb(px(8.))
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(
                                small(if index >= self.timeline.live_start() {
                                    "生成中…"
                                } else {
                                    "已完成"
                                })
                                .text_size(px(14.)),
                            )
                            .child(icon("chevron-down").size(px(12.)).text_color(rgb(MUTED))),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .line_height(px(22.))
                        .whitespace_normal()
                        .when(user, |x| {
                            x.bg(rgb(0xedf3fd))
                                .px_4()
                                .py(px(10.))
                                .rounded(px(16.))
                                .max_w(relative(0.92))
                        })
                        .child(text),
                )
                .when(heading, |x| x.child(row().mt(px(6.)).child(copy)));
        }
        div()
            .id(("msg", index))
            .flex()
            .justify_center()
            .w_full()
            .px_5()
            .child(item)
            .into_any_element()
    }
    fn expand(&mut self, index: usize, cx: &mut Context<Self>) {
        self.renaming = false;
        if let Some(r) = self.timeline.rows.get(index)
            && let Some(text) = &r.detail
        {
            let detail = timeline::Detail::new(r.label.clone(), text.clone());
            self.detail_list.reset(detail.ranges.len());
            self.detail = Some(detail);
            self.panel = Panel::Detail;
            cx.notify();
        }
    }
    fn detail_view(&self, d: &timeline::Detail, cx: &mut Context<Self>) -> Div {
        let text = d.text.clone();
        let slices = d.ranges.clone();
        let page_button = |id, icon, label, forward| {
            button(id, icon, label).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(detail) = &mut this.detail {
                    detail.advance(forward);
                    this.detail_list.reset(detail.ranges.len());
                    cx.notify();
                }
            }))
        };
        col()
            .flex_1()
            .min_h_0()
            .p_5()
            .gap_3()
            .child(
                row()
                    .child(small(format!("第 {} 页", d.page())))
                    .when(d.page() > 1, |x| {
                        x.child(page_button("prev", "chevron-left", "上一页", false))
                    })
                    .when(d.has_next(), |x| {
                        x.child(page_button("next", "chevron-right", "下一页", true))
                    })
                    .child(fill())
                    .child(button("full-copy", "copy", "复制全部").on_click({
                        let text = text.clone();
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()))
                        }
                    })),
            )
            .child(
                list(self.detail_list.clone(), move |i, _, _| {
                    div()
                        .w_full()
                        .line_height(px(22.))
                        .text_sm()
                        .child(text[slices[i].clone()].trim_end_matches('\n').to_owned())
                        .into_any_element()
                })
                .flex_1()
                .min_h_0()
                .w_full(),
            )
    }

    fn model_label(&self) -> String {
        if let Some((_, name)) = &self.new_model {
            return name.clone();
        }
        let model = if self.model.is_empty() {
            &self.default_model
        } else {
            &self.model
        };
        if model.is_empty() {
            "请选择模型".into()
        } else {
            model
                .split_once('/')
                .map_or(model.as_str(), |(_, m)| m)
                .into()
        }
    }
    fn composer(&self, cx: &mut Context<Self>) -> Div {
        let home = self.session.is_empty();
        let folder = self
            .registry
            .current()
            .and_then(|f| f["title"].as_str())
            .map(folder_title)
            .unwrap_or("选择工作区");
        let permission = if self.permission.is_empty() {
            &self.default_permission
        } else {
            &self.permission
        };
        let resume = self.can_resume(cx);
        let disabled = self.blocked()
            || (self.composer.read(cx).text().len() == 0 && self.attachment.is_none());
        col()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .px_4()
            .when(!home, |x| x.pt_3().pb_4())
            .child(
                col()
                    .w_full()
                    .max_w(px(712.))
                    .when(
                        !self.session_busy() && self.drafts.next(&self.session).is_some(),
                        |x| {
                            x.child(
                                row()
                                    .gap_2()
                                    .mb_1()
                                    .child(
                                        button("switch-draft", "refresh", "切换草稿")
                                            .text_color(rgb(BLUE))
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.switch_draft(w, cx)
                                            })),
                                    )
                                    .child(
                                        small("还有未发送的草稿，切换会保留当前内容").truncate(),
                                    ),
                            )
                        },
                    )
                    .when(home, |x| {
                        x.child(
                            row()
                                .justify_center()
                                .gap(px(10.))
                                .mb(px(20.))
                                .child(icon("fish").w(px(34.)).h(px(25.)))
                                .child(
                                    div()
                                        .text_size(px(26.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("探索未至之境"),
                                )
                                .child(
                                    div()
                                        .bg(rgb(0xe6eeff))
                                        .rounded_full()
                                        .px_2()
                                        .py(px(2.))
                                        .text_xs()
                                        .text_color(rgb(0x20438c))
                                        .child("预览版"),
                                ),
                        )
                        .child(
                            row()
                                .pl_1()
                                .mb(px(6.))
                                .gap_1()
                                .child(
                                    button("cwd", "folder-open", folder)
                                        .gap_1()
                                        .max_w(relative(0.55))
                                        .overflow_hidden()
                                        .text_size(px(13.))
                                        .child(arrow())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if this.registry.folders.is_empty() {
                                                this.pick_folder(cx)
                                            } else {
                                                this.panel(Panel::Workspaces, cx)
                                            }
                                        })),
                                )
                                .child(
                                    button("modes", "agent-preset", mode_name(self.mode_id()))
                                        .gap_1()
                                        .text_size(px(13.))
                                        .child(arrow())
                                        .map(|button| self.panel_button(button, Panel::Modes, cx)),
                                ),
                        )
                    })
                    .child(
                        col()
                            .bg(white())
                            .rounded(px(24.))
                            .border_1()
                            .border_color(rgb(0xe5e6e8))
                            .shadow(vec![BoxShadow {
                                inset: false,
                                color: rgba(0x0000000e).into(),
                                offset: point(px(0.), px(2.)),
                                blur_radius: px(12.),
                                spread_radius: px(0.),
                            }])
                            .p_2()
                            .when_some(self.attachment.as_ref(), |x, path| {
                                let name = path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned();
                                x.child(
                                    row()
                                        .bg(rgb(PAPER))
                                        .rounded_lg()
                                        .pl_2()
                                        .child(icon("paperclip"))
                                        .child(fill().truncate().child(name))
                                        .child(button("remove-file", "close", "").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                if this.pending.is_none() {
                                                    this.attachment = None;
                                                    cx.notify();
                                                }
                                            }),
                                        )),
                                )
                            })
                            .child(
                                div().min_h(px(if home { 67. } else { 51. })).child(
                                    Textarea::new(&self.composer)
                                        .appearance(false)
                                        .bordered(false),
                                ),
                            )
                            .child(
                                row()
                                    .gap_1()
                                    .child(
                                        button("plus", "plus", "")
                                            .rounded_full()
                                            .bg(rgb(0xf5f6f7))
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.attach(cx)),
                                            ),
                                    )
                                    .when(!permission.is_empty(), |x| {
                                        x.child(
                                            button(
                                                "permission",
                                                "shield",
                                                permission_name(permission),
                                            )
                                            .text_size(px(13.))
                                            .gap_1()
                                            .child(arrow())
                                            .map(
                                                |button| {
                                                    self.panel_button(
                                                        button,
                                                        Panel::Permissions,
                                                        cx,
                                                    )
                                                },
                                            ),
                                        )
                                    })
                                    .child(fill())
                                    .when(self.queue > 0, |x| {
                                        x.child(small(format!("排队 {}", self.queue)))
                                    })
                                    .child(
                                        row()
                                            .id("models")
                                            .cursor_pointer()
                                            .rounded_md()
                                            .min_w_0()
                                            .h_8()
                                            .px_2()
                                            .mr_2()
                                            .hover(|x| x.bg(rgb(PAPER)))
                                            .child(small(self.model_label()).text_size(px(13.)))
                                            .child(arrow())
                                            .map(|button| {
                                                self.panel_button(button, Panel::Models, cx)
                                            }),
                                    )
                                    .when(self.running, |x| {
                                        x.child(
                                            button("cancel", "square", "")
                                                .rounded_full()
                                                .bg(rgb(TINT))
                                                .on_click(cx.listener(|this, _, _, _| {
                                                    this.call(
                                                        "session/cancel",
                                                        json!({"request":{"sessionId":this.session}}),
                                                    );
                                                })),
                                        )
                                    })
                                    .when(resume, |x| {
                                        x.child(
                                            primary("send", "send", "继续队列")
                                                .rounded_full()
                                                .when(self.blocked(), |x| x.bg(rgb(0xb1c9fb)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.resume_queue(cx)
                                                })),
                                        )
                                    })
                                    .when(!resume, |x| {
                                        x.child(
                                            primary("send", "send", "")
                                                .rounded_full()
                                                .size(px(32.))
                                                .when(disabled, |x| x.bg(rgb(0xb1c9fb)))
                                                .on_click(
                                                    cx.listener(|this, _, w, cx| this.send(w, cx)),
                                                ),
                                        )
                                    }),
                            ),
                    ),
            )
    }
    fn open_web(&self, cx: &App) {
        if self.connection == Connection::Online {
            cx.open_url(&self.url);
        }
    }
    fn more(&self, cx: &mut Context<Self>) -> Div {
        col()
            .p_8()
            .gap_2()
            .child(self.nav("prefs", "settings", "设置", Panel::Settings, cx))
            .child(self.nav("manage", "plugin-pinwheel", "插件", Panel::Plugins, cx))
            .child(self.nav("workspace", "folder-open", "工作区", Panel::Workspaces, cx))
            .child(self.nav("catalog", "agent-preset", "会话模式", Panel::Modes, cx))
            .child(
                button("sync", "refresh", "刷新会话")
                    .justify_start()
                    .on_click(cx.listener(|this, _, w, cx| this.resync(w, cx))),
            )
            .child(
                button("web", "external-link", "打开 Harness 完整界面")
                    .justify_start()
                    .on_click(cx.listener(|this, _, _, cx| this.open_web(cx))),
            )
    }
    fn trace(&self, cx: &mut Context<Self>) -> Div {
        col().flex_1().min_h_0().px_6().child(
            uniform_list(
                "trace-list",
                self.timeline.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .filter_map(|i| {
                            let v = this.timeline.rows.get(i)?;
                            Some(
                                row()
                                    .id(("trace", i))
                                    .h(px(38.))
                                    .rounded_md()
                                    .cursor_pointer()
                                    .hover(|x| x.bg(rgb(PAPER)))
                                    .child(small(format!("{:04}", i + 1)))
                                    .child(div().truncate().max_w(px(180.)).child(v.label.clone()))
                                    .child(
                                        small(v.body.lines().next().unwrap_or("").to_owned())
                                            .flex_1()
                                            .min_w_0(),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.panel(Panel::Chat, cx);
                                        this.wheel.clear();
                                        this.list.pause_following_tail();
                                        this.list.scroll_to_reveal_item(i);
                                    })),
                            )
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .min_h_0(),
        )
    }
    fn settings_dialog(&self, cx: &mut Context<Self>) -> Div {
        let error = match &self.directory_edit {
            Some(edit) => &edit.error,
            None if self.panel == Panel::Workspaces && self.error.is_empty() => self
                .registry
                .rejection()
                .unwrap_or(&self.directory_check_error),
            None => &self.error,
        };
        let (label, sections) = match self.panel {
            Panel::Models => ("模型", true),
            Panel::Modes => ("Agent 预设", true),
            Panel::Permissions => ("访问模式", true),
            Panel::Workspaces if self.directory_edit.is_some() => ("编辑工作区目录", false),
            Panel::Workspaces => ("选择工作区", false),
            _ => ("通用设置", true),
        };
        let close = cx.listener(|this, _, _, cx| this.panel(Panel::Chat, cx));
        let card = col()
            .w_full()
            .h_full()
            .max_w(px(if sections { 824. } else { 560. }))
            .max_h(px(if sections { 800. } else { 480. }))
            .rounded(px(24.))
            .bg(white())
            .p_3()
            .shadow_lg()
            .occlude()
            .child(
                row()
                    .h(px(44.))
                    .px_3()
                    .mb_2()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(16.))
                            .child(if sections { "设置" } else { label }),
                    )
                    .child(fill())
                    .child(button("exit-dialog", "close", "").on_click(close)),
            )
            .child(
                row()
                    .items_start()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .when(sections, |x| {
                        x.child(
                            col()
                                .w(relative(0.235))
                                .gap_1()
                                .child(
                                    self.nav(
                                        "general",
                                        "settings",
                                        "通用设置",
                                        Panel::Settings,
                                        cx,
                                    )
                                    .h(px(40.)),
                                )
                                .child(
                                    self.nav(
                                        "settings-models",
                                        "database",
                                        "模型",
                                        Panel::Models,
                                        cx,
                                    )
                                    .h(px(40.)),
                                )
                                .child(
                                    self.nav(
                                        "settings-modes",
                                        "agent-preset",
                                        "Agent 预设",
                                        Panel::Modes,
                                        cx,
                                    )
                                    .h(px(40.)),
                                )
                                .child(
                                    self.nav(
                                        "settings-permission",
                                        "shield",
                                        "访问模式",
                                        Panel::Permissions,
                                        cx,
                                    )
                                    .h(px(40.)),
                                ),
                        )
                    })
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .when(sections, |x| {
                                x.child(
                                    div()
                                        .pl_4()
                                        .mb_2()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_size(px(18.))
                                        .child(label),
                                )
                            })
                            .when(!error.is_empty(), |x| {
                                x.child(
                                    div()
                                        .mx_4()
                                        .p_2()
                                        .rounded_md()
                                        .bg(rgb(0xffeeee))
                                        .text_sm()
                                        .line_clamp(2)
                                        .child(error.clone()),
                                )
                            })
                            .child(self.inventory(cx)),
                    ),
            );
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x00000040))
            .p_6()
            .flex()
            .justify_center()
            .items_center()
            .child(card)
    }
    fn directory_editor(&self, edit: &workspace::DirectoryEdit, cx: &mut Context<Self>) -> Div {
        let saving = self.registry.saving();
        let mut paths = col()
            .id("workspace-directories")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (i, path) in edit.paths.iter().enumerate() {
            paths = paths.child(
                row()
                    .id(("dir", i))
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(icon("folder-open"))
                    .child(fill().text_sm().child(path.clone()))
                    .when(i == 0, |r| r.child(small("主目录").text_color(rgb(BLUE))))
                    .when(!saving && i != 0, |r| {
                        r.child(
                            button("main-dir", "pin", "设为主目录").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(edit) = &mut this.directory_edit
                                        && !this.registry.saving()
                                        && i < edit.paths.len()
                                    {
                                        edit.paths[..=i].rotate_right(1);
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
                    .when(!saving && edit.paths.len() > 1, |r| {
                        r.child(button("remove-dir", "close", "移除").on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(edit) = &mut this.directory_edit
                                    && !this.registry.saving()
                                    && edit.paths.len() > 1
                                    && i < edit.paths.len()
                                {
                                    edit.paths.remove(i);
                                    cx.notify();
                                }
                            },
                        )))
                    }),
            );
        }
        col()
            .flex_1()
            .min_h_0()
            .px_4()
            .pb_4()
            .gap_3()
            .child(div().truncate().child(folder_title(&edit.title).to_owned()))
            .child(div().text_sm().text_color(rgb(MUTED)).child(
                "保存后，工作区会话可使用下列目录。新会话从主目录启动。移除目录会保留磁盘文件。",
            ))
            .child(paths)
            .child(
                row()
                    .when(!saving, |r| {
                        r.child(
                            button("add-dir", "plus", "添加目录")
                                .on_click(cx.listener(|this, _, _, cx| this.add_directories(cx))),
                        )
                        .child(fill())
                        .child(button("back-dirs", "close", "取消").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.directory_edit = None;
                                cx.notify();
                            },
                        )))
                        .when(self.registry.ready, |r| {
                            r.child(
                                primary("apply", "check", "保存").on_click(
                                    cx.listener(|this, _, _, cx| this.save_directories(cx)),
                                ),
                            )
                        })
                        .when(!self.registry.ready, |r| r.child(small("正在同步工作区")))
                    })
                    .when(saving, |r| r.child(small("正在保存…"))),
            )
    }
    fn inventory(&self, cx: &mut Context<Self>) -> Div {
        if self.panel == Panel::Workspaces
            && let Some(edit) = &self.directory_edit
        {
            return self.directory_editor(edit, cx);
        }
        let (name, count) = match self.panel {
            Panel::Models => ("models-list", self.models.len()),
            Panel::Modes => ("modes-list", self.modes.len()),
            Panel::Permissions => ("permissions-list", self.permissions.len()),
            Panel::Tasks => ("tasks-list", self.tasks.len()),
            Panel::Workspaces => ("workspaces-list", self.registry.folders.len()),
            Panel::Plugins => ("plugin-list", self.plugin_rows.len()),
            _ => ("settings-list", self.settings.len()),
        };
        let note = match self.panel {
            Panel::Models => "选择会话使用的模型",
            Panel::Tasks => "查看自动化任务",
            Panel::Modes => "选择 Agent 的工具和工作方式",
            Panel::Permissions => "决定 Agent 可以执行哪些操作",
            Panel::Workspaces => "为新会话选择工作区",
            Panel::Plugins => "安装和高级配置请打开 Harness",
            _ => "配置与当前 Harness 共享",
        };
        let mut body = col()
            .flex_1()
            .min_h_0()
            .px(px(if self.panel.dialog() { 16. } else { 48. }))
            .pb_5()
            .gap_4()
            .child(
                row()
                    .child(small(note))
                    .child(fill())
                    .child(
                        button("reload", "refresh", "刷新")
                            .border_1()
                            .border_color(rgb(LINE))
                            .on_click(cx.listener(|this, _, _, cx| this.panel(this.panel, cx))),
                    )
                    .child(
                        button("web", "external-link", "打开 Harness")
                            .bg(rgb(INK))
                            .text_color(white())
                            .on_click(cx.listener(|this, _, _, cx| this.open_web(cx))),
                    ),
            );
        if self.panel == Panel::Plugins {
            let web = self.plugins.iter().filter(|v| v["web"] == true).count();
            let failed = self
                .plugins
                .iter()
                .filter(|v| v["phase"] == "failed")
                .count();
            let status = if self.plugins.first().is_some_and(|v| v["web"].is_null()) {
                "网页清单不可用".to_owned()
            } else {
                format!("{web} 个含网页模块")
            };
            body = body.child(
                row()
                    .child(fill().child(Input::new(&self.plugin_search)))
                    .child(small(format!("共 {} 个 · {status}", self.plugins.len())))
                    .when(failed > 0, |x| {
                        x.child(small(format!("{failed} 个加载失败")).text_color(rgb(0xb43432)))
                    }),
            );
        }
        if self.panel == Panel::Models {
            let key_hint = match self.key_configured {
                Some(true) => "已配置 · 保存会替换共享凭据",
                Some(false) => "未配置 · 保存到 Harness",
                None => "保存到 Harness",
            };
            let save = cx.listener(|this, _, _, cx| {
                let key = this.api_key.read(cx).value();
                if !key.trim().is_empty() {
                    this.call(
                        "credentials/set",
                        json!({"ref":"DEEPSEEK_API_KEY","value":key.trim()}),
                    );
                }
            });
            body = body.child(
                col()
                    .gap_2()
                    .p_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgb(LINE))
                    .child(row().child("DeepSeek API Key").child(small(key_hint)))
                    .child(
                        row()
                            .child(fill().child(Input::new(&self.api_key)))
                            .child(primary("save-key", "check", "保存").on_click(save)),
                    ),
            );
        }
        if self.panel == Panel::Workspaces {
            body = body.child(
                button("add-workspace", "project-add", "添加工作区")
                    .justify_start()
                    .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
            );
        }
        if let Some(change) = &self.confirm {
            body = body.child(
                col()
                    .rounded_md()
                    .bg(rgb(0xfff6e0))
                    .p_3()
                    .gap_2()
                    .child(format!(
                        "确认{} {}？",
                        if change.enable { "启用" } else { "禁用" },
                        change.key
                    ))
                    .child(
                        row()
                            .child(small("此操作会写入共享配置，可能需要重启。"))
                            .child(fill())
                            .child(button("back-change", "x", "取消").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.confirm = None;
                                    cx.notify()
                                },
                            )))
                            .child(primary("apply", "check", "确认").on_click(cx.listener(
                                |this, _, _, cx| {
                                    if let Some(change) = this.confirm.take() {
                                        let (method, args) = change.rpc();
                                        this.call(method, args);
                                        cx.notify();
                                    }
                                },
                            ))),
                    ),
            );
        }
        body.when(count == 0, |x| x.child(small("暂无条目"))).child(
            uniform_list(
                name,
                count,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|i| this.inventory_item(i, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .flex_1()
            .min_h_0(),
        )
    }
    fn inventory_item(&self, i: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let item = row()
            .id(("inv", i))
            .w_full()
            .h(px(54.))
            .px_3()
            .border_b_1()
            .border_color(rgb(LINE))
            .text_sm();
        if self.panel == Panel::Tasks {
            let task = &self.tasks[i];
            return item
                .child(icon("clock"))
                .child(fill().truncate().child(s(&task["title"]).to_owned()))
                .child(small(s(&task["status"]).to_owned()));
        }
        if self.panel == Panel::Workspaces {
            let f = &self.registry.folders[i];
            let id = s(&f["workspaceId"]).to_owned();
            let edit_id = id.clone();
            let missing = self.registry.unavailable(f);
            return item
                .when(!missing, |r| r.cursor_pointer().hover(|x| x.bg(rgb(PAPER))))
                .when(missing, |r| r.text_color(rgb(MUTED)))
                .child(icon("folder-open"))
                .child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(s(&f["title"]).to_owned()))
                        .child(small(self.registry.directories(f).join("  ·  "))),
                )
                .when(
                    self.registry.environment(f).is_some()
                        && !self.registry.saving()
                        && self.registry.ready
                        && !self.registry.syncing(f),
                    |r| {
                        r.child(
                            button("edit-dirs", "settings", "目录").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.directory_edit = this.registry.edit(&edit_id);
                                    if this.directory_edit.is_none() {
                                        this.error = "请在 Harness 中编辑此工作区".into();
                                    } else if this.error == harness::DirectorySaveUnknown::MESSAGE {
                                        this.error.clear();
                                    }
                                    cx.notify();
                                },
                            )),
                        )
                    },
                )
                .when(missing, |r| r.child(small("已不可用，请重新选择")))
                .when(self.registry.syncing(f), |r| {
                    r.child(if self.registry.checking() {
                        small("正在确认目录…")
                    } else if self.registry.saving() || !self.registry.ready {
                        small("目录待确认")
                    } else {
                        small("目录未确认，请刷新").text_color(rgb(0xb42318))
                    })
                })
                .on_click(cx.listener(move |this, _, w, cx| {
                    if !this.choose_workspace(&id) {
                        cx.notify();
                        return;
                    }
                    if this.session.is_empty() {
                        this.panel(Panel::Chat, cx);
                    } else {
                        this.select(String::new(), w, cx);
                    }
                }));
        }
        if matches!(self.panel, Panel::Modes | Panel::Permissions) {
            let mode = self.panel == Panel::Modes;
            let v = if mode {
                &self.modes[i]
            } else {
                &self.permissions[i]
            };
            let id = s(&v[if mode { "id" } else { "value" }]).to_owned();
            let label = if mode {
                mode_name(&id)
            } else {
                permission_name(&id)
            }
            .to_string();
            return item
                .cursor_pointer()
                .hover(|x| x.bg(rgb(PAPER)))
                .child(icon(if mode { "agent-preset" } else { "shield" }))
                .child(label)
                .when(id == "danger-full-access", |x| {
                    x.child(small("允许访问工作区以外的文件并运行命令").text_color(rgb(0xc23737)))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.pending.is_some() {
                        return;
                    }
                    if this.session.is_empty() {
                        if mode {
                            this.mode = id.clone();
                        } else {
                            this.permission = id.clone();
                        }
                    } else if mode {
                        this.change_option(
                            "agentPresets/select",
                            json!({"agentId":this.session,"agentPreset":id}),
                            cx,
                        );
                    } else {
                        this.change_option(
                            "permissionPresets/set",
                            json!({"request":{"sessionId":this.session,"preset":id}}),
                            cx,
                        );
                    }
                    this.panel(Panel::Chat, cx);
                }));
        }
        if self.panel == Panel::Models {
            let (provider, model) = self.models[i].clone();
            let selected = if let Some((p, m)) = &self.new_model {
                p == &provider && m == &model
            } else {
                let chosen = if self.model.is_empty() {
                    &self.default_model
                } else {
                    &self.model
                };
                chosen == &format!("{provider}/{model}")
            };
            let pick = cx.listener(move |this, _, _, cx| {
                if this.pending.is_some() {
                    return;
                }
                if this.session.is_empty() {
                    this.new_model = Some((provider.clone(), model.clone()));
                } else {
                    this.change_option(
                        "session/selectModel",
                        json!({"request":{
                            "sessionId":this.session, "provider":provider, "model":model
                        }}),
                        cx,
                    );
                }
                this.panel(Panel::Chat, cx);
            });
            let (provider, model) = &self.models[i];
            return item
                .cursor_pointer()
                .hover(|x| x.bg(rgb(TINT)))
                .child(fill().truncate().child(format!("{provider} / {model}")))
                .when(selected, |x| x.child(icon("check").text_color(rgb(BLUE))))
                .on_click(pick);
        }
        let (v, key, sub) = if self.panel == Panel::Plugins {
            let v = &self.plugins[self.plugin_rows[i]];
            (
                v,
                s(&v["entryId"]),
                localized(&v["description"])
                    .map(str::to_string)
                    .unwrap_or_else(|| s(&v["moduleName"]).to_owned()),
            )
        } else {
            let v = &self.settings[i];
            (
                v,
                s(&v["ns"]),
                format!("{}   ·   rev {}", s(&v["applies"]), v["revision"]),
            )
        };
        let mut item = item
            .when(self.panel == Panel::Plugins, |x| {
                x.h(px(68.)).border_b_0().px_0().gap_3().child(
                    row()
                        .size(px(50.))
                        .justify_center()
                        .rounded_xl()
                        .border_1()
                        .border_color(rgb(LINE))
                        .child(icon("plugin-pinwheel").text_color(rgb(BLUE)).size(px(24.))),
                )
            })
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .child(localized(&v["title"]).unwrap_or(key).to_owned()),
                    )
                    .child(small(sub)),
            );
        if let Some(enabled) = v["enabled"].as_bool() {
            let phase = s(&v["phase"]);
            if self.panel == Panel::Plugins
                && enabled
                && phase == "active"
                && let Some((target, label)) = native_plugin(s(&v["moduleName"]))
            {
                item = item.child(
                    button("native-plugin", "chevron-right", label)
                        .map(|button| self.panel_button(button, target, cx)),
                );
            }
            if self.panel == Panel::Plugins && (v["web"] == true || phase == "failed") {
                item = item.child(
                    button("plugin-web", "external-link", "网页")
                        .on_click(cx.listener(|this, _, _, cx| this.open_web(cx))),
                );
            }
            let (state, color) = match (enabled, phase) {
                (_, "failed") => ("加载失败", 0xb43432),
                (false, _) => ("已禁用", MUTED),
                (_, "pending") => ("等待依赖", MUTED),
                (_, "loading") => ("加载中", MUTED),
                (_, "unloading") => ("卸载中", MUTED),
                (_, "active") => ("运行中", GREEN),
                _ => ("已启用", GREEN),
            };
            item = item.child(small(state).text_color(rgb(color)));
            if v["writable"] == true {
                let change = Change {
                    key: key.to_owned(),
                    enable: !enabled,
                    revision: v["revision"].as_u64(),
                };
                item = item.child(
                    row()
                        .id("toggle")
                        .cursor_pointer()
                        .w(px(36.))
                        .h(px(20.))
                        .p(px(2.))
                        .rounded_full()
                        .bg(rgb(if enabled { BLUE } else { LINE }))
                        .when(enabled, |x| x.justify_end())
                        .child(div().size(px(16.)).bg(white()).rounded_full())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.confirm = Some(change.clone());
                            cx.notify()
                        })),
                );
            }
        }
        item
    }
}
impl Render for Desktop {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = self.panel == Panel::Chat || self.panel.dialog();
        if self.panel != Panel::Chat || cx.reduce_motion() {
            self.wheel.clear();
        } else if self.wheel.active() {
            self.list
                .scroll_by(px(self.wheel.step(std::time::Instant::now())));
            if self.wheel.active() {
                w.request_animation_frame();
            }
        }
        let wide = !self.sidebar || w.viewport_size().width >= px(860.);
        let error = if self.error.is_empty() {
            self.registry.rejection().unwrap_or(&self.error)
        } else {
            &self.error
        };
        let approval = self
            .approvals
            .items
            .iter()
            .position(|v| v["agentId"] == self.session);
        row()
            .size_full()
            .gap_0()
            .bg(white())
            .text_color(rgb(INK))
            .text_size(px(14.))
            .when(self.sidebar, |x| x.child(self.sidebar(cx)))
            .child(
                col()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(self.header(cx))
                    .when(self.connection == Connection::Offline, |x| {
                        x.child(
                            button("reconnect", "refresh", "重新连接 Harness")
                                .on_click(cx.listener(|this, _, w, cx| this.resync(w, cx))),
                        )
                    })
                    .when(
                        !self.registry.ready && !self.client.is_empty() && !self.demo,
                        |x| x.child(small("正在重新同步工作区，暂不可新建会话").mx_4()),
                    )
                    .when(self.options.pending(), |x| {
                        x.child(small("正在确认会话设置，暂不可发送").mx_4())
                    })
                    .when_some(self.options.failed(&self.session), |x, failed| {
                        let mut labels = Vec::new();
                        for (method, label) in [
                            ("session/selectModel", "模型"),
                            ("agentPresets/select", "Agent 预设"),
                            ("permissionPresets/set", "访问模式"),
                        ] {
                            if failed.contains(method) {
                                labels.push(label);
                            }
                        }
                        x.child(
                            small(format!("{}未生效，请重新选择后再发送", labels.join("、")))
                                .mx_4()
                                .text_color(rgb(0xc23737)),
                        )
                    })
                    .when_some(
                        self.approvals
                            .items
                            .iter()
                            .find(|a| a["agentId"] != self.session),
                        |x, a| {
                            let id = s(&a["agentId"]).to_owned();
                            let name = self
                                .sessions
                                .iter()
                                .find(|v| v["sessionId"] == id)
                                .map(title)
                                .unwrap_or_else(|| id.clone());
                            x.child(
                                button(
                                    "background-approval",
                                    "shield",
                                    &format!("待授权 · {name}"),
                                )
                                .on_click(
                                    cx.listener(move |this, _, w, cx| {
                                        this.select(id.clone(), w, cx)
                                    }),
                                ),
                            )
                        },
                    )
                    .when(!error.is_empty() && !self.panel.dialog(), |x| {
                        x.child(
                            row()
                                .m_3()
                                .p_2()
                                .rounded_md()
                                .bg(rgb(0xffeeee))
                                .text_sm()
                                .child(div().flex_1().min_w_0().line_clamp(3).child(error.clone()))
                                .child(button("clear", "x", "").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if this.error.is_empty() {
                                            this.registry.dismiss_rejection();
                                        } else {
                                            this.error.clear();
                                        }
                                        cx.notify()
                                    },
                                ))),
                        )
                    })
                    .when(matches!(self.panel, Panel::Plugins | Panel::Tasks), |x| {
                        x.child(self.inventory(cx))
                    })
                    .when_some(self.detail.as_ref(), |x, d| {
                        x.child(self.detail_view(d, cx))
                    })
                    .when(self.panel == Panel::More, |x| x.child(self.more(cx)))
                    .when(self.panel == Panel::Trace, |x| x.child(self.trace(cx)))
                    .when(chat && self.session.is_empty(), |x| {
                        x.child(
                            col()
                                .flex_1()
                                .min_h_0()
                                .justify_center()
                                .pb(px(46.))
                                .child(self.composer(cx))
                                .when(self.client.is_empty() && self.error.is_empty(), |x| {
                                    x.child(small("正在启动 Harness…").mt_4().text_center())
                                }),
                        )
                    })
                    .when(chat && !self.session.is_empty(), |x| {
                        x.when(self.timeline.rows.is_empty(), |x| {
                            x.child(
                                col()
                                    .flex_1()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .child(small(match self.subscription {
                                        Subscription::Ready => "发送消息开始对话",
                                        Subscription::Loading => "正在同步会话…",
                                        Subscription::Interrupted => "会话订阅已中断",
                                    })),
                            )
                        })
                        .when(!self.timeline.rows.is_empty(), |x| {
                            x.child(
                                col()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(
                                        list(
                                            self.list.clone(),
                                            cx.processor(|this, i, _, cx| this.message(i, cx)),
                                        )
                                        .flex_1()
                                        .min_h_0()
                                        .w_full(),
                                    )
                                    // Handle discrete wheels before the list's default bubble
                                    // handler. This hitbox does not occlude message buttons.
                                    .child(div().absolute().inset_0().on_scroll(cx.listener(
                                        |this, event, _, cx| {
                                            if this.panel == Panel::Chat
                                                && this.wheel.accept(event, cx.reduce_motion())
                                            {
                                                cx.stop_propagation();
                                                cx.notify();
                                            }
                                        },
                                    ))),
                            )
                        })
                        .when_some(approval, |x, i| {
                            let v = &self.approvals.items[i];
                            let submitting = self.approvals.sending(s(&v["eventId"]));
                            let req = &v["request"];
                            x.child(
                                col()
                                    .mx_6()
                                    .p_3()
                                    .rounded_md()
                                    .bg(rgb(0xfff6e0))
                                    .gap_2()
                                    .child(format!("需要授权  ·  {}", s(&req["toolName"])))
                                    .child(
                                        div().text_sm().child(
                                            localized(&req["displayReason"])
                                                .unwrap_or_else(|| s(&req["reason"]))
                                                .to_owned(),
                                        ),
                                    )
                                    .child(
                                        row().children(
                                            [
                                                ("deny", "拒绝", "rejected"),
                                                ("allow", "仅允许一次", "allowed-once"),
                                            ]
                                            .map(
                                                |(id, label, decision)| {
                                                    let event_id = v["eventId"].clone();
                                                    button(
                                                        id,
                                                        "shield",
                                                        if submitting {
                                                            "提交中…"
                                                        } else {
                                                            label
                                                        },
                                                    )
                                                    .when(!submitting, |btn| {
                                                        btn.on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                if let Some(a) = this
                                                                    .approvals
                                                                    .items
                                                                    .iter()
                                                                    .find(|a| {
                                                                        a["eventId"] == event_id
                                                                            && a["agentId"]
                                                                                == this.session
                                                                    })
                                                                    .cloned()
                                                                {
                                                                    this.answer(
                                                                        &a,
                                                                        Some(decision),
                                                                        cx,
                                                                    );
                                                                    cx.notify();
                                                                }
                                                            },
                                                        ))
                                                    })
                                                },
                                            ),
                                        ),
                                    ),
                            )
                        })
                        .child(self.composer(cx))
                    }),
            )
            .when(self.inspector && wide && self.panel == Panel::Chat, |x| {
                x.child(self.inspector(cx))
            })
            .when(self.panel.dialog(), |x| x.child(self.settings_dialog(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::VisibleText;
    #[test]
    fn visible_text_handles_updated_and_reused_indices() {
        let mut cache = VisibleText::default();
        let first = cache.get(1, "前文\n");
        assert_eq!(first.as_ref(), "前文");
        assert_eq!(cache.get(1, "前文续写").as_ref(), "前文续写");
        assert_eq!(cache.get(33, "后文").as_ref(), "后文");
        assert_eq!(cache.get(1, "历史").as_ref(), "历史");
        assert_eq!(first.as_ref(), "前文");
    }
}
