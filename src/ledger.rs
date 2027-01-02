//! The trace screen: overview bars, one line per record, and an inspector.
use super::*;
use crate::view::fill;
use crate::{
    calls::{Call, Status},
    chat::changes,
    sheet::{Sheet, Tint},
    trace::{Entry, Filter, Kind, Record, clock, millis, tokens},
    view::*,
};
use gpui_component::input::Input;
use std::{cell::Cell, rc::Rc, sync::Arc};

const ROW: f32 = 30.;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Summary,
    Input,
    Output,
    Schema,
}

pub struct Ledger {
    pub entries: Vec<Entry>,
    /// What the entries were made from.
    seen: Option<(u64, Filter)>,
    pub filter: Filter,
    /// Sequence number of the selected record. Positions shift when older
    /// history is loaded.
    pub selected: Option<u64>,
    tab: Tab,
    by_time: bool,
    pub query: Entity<InputState>,
    scroll: UniformListScrollHandle,
    sheet: Option<Prepared>,
    sheet_scroll: UniformListScrollHandle,
    overview: Rc<Cell<Bounds<Pixels>>>,
}
struct Prepared {
    seq: u64,
    tab: Tab,
    call: Option<Arc<Call>>,
    schema: Option<Arc<str>>,
    lines: chat::Laid<Sheet>,
}

impl Ledger {
    pub fn new(query: Entity<InputState>) -> Self {
        Self {
            entries: Vec::new(),
            seen: None,
            filter: Filter::default(),
            selected: None,
            tab: Tab::default(),
            by_time: false,
            query,
            scroll: UniformListScrollHandle::new(),
            sheet: None,
            sheet_scroll: UniformListScrollHandle::new(),
            overview: Rc::default(),
        }
    }
    /// Another session has its own turns and records.
    pub fn reset(&mut self) {
        self.seen = None;
        self.filter.folded.clear();
        self.selected = None;
        self.sheet = None;
        self.scroll = UniformListScrollHandle::new();
    }
    /// Text of the inspector.
    #[cfg(all(test, not(windows)))]
    pub fn inspected(&self) -> String {
        let sheet = self.sheet.as_ref().and_then(|ready| ready.lines.get());
        let lines = sheet.into_iter().flat_map(|sheet| &sheet.lines);
        lines.map(|line| format!("{}\n", line.text)).collect()
    }
    /// The history was loaded again, so its version starts over.
    pub fn stale(&mut self) {
        self.seen = None;
    }
}

impl Desktop {
    pub fn show_in_trace(&mut self, id: &Arc<str>, w: &mut Window, cx: &mut Context<Self>) {
        let found = self
            .timeline
            .trace
            .records
            .iter()
            .find(|record| record.call.as_ref() == Some(id));
        let Some(seq) = found.map(|record| record.seq) else {
            return;
        };
        self.panel(Panel::Trace, cx);
        self.show_record(seq, w, cx);
    }
    /// Select a record and list it, whatever hid it before.
    fn show_record(&mut self, seq: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.select_record(seq, cx);
        if self.reveal_record(seq) {
            return;
        }
        let trace = &self.timeline.trace;
        let turn = trace.position(seq).map(|at| trace.records[at].turn);
        let filter = &mut self.ledger.filter;
        filter.folded.retain(|folded| Some(*folded) != turn);
        (filter.hide_calls, filter.hide_nested) = (false, false);
        if !self.reveal_record(seq) {
            // A search for something else hides it.
            self.ledger.filter.query.clear();
            let query = self.ledger.query.clone();
            query.update(cx, |input, cx| input.set_value("", w, cx));
            self.reveal_record(seq);
        }
    }
    fn select_record(&mut self, seq: u64, cx: &mut Context<Self>) {
        if self.ledger.selected != Some(seq) {
            self.ledger.selected = Some(seq);
            self.ledger.sheet_scroll = UniformListScrollHandle::new();
        }
        cx.notify();
    }
    /// Returns whether the record is listed.
    fn reveal_record(&mut self, seq: u64) -> bool {
        self.refresh_ledger();
        let Some(index) = self.timeline.trace.position(seq) else {
            return false;
        };
        let row = self
            .ledger
            .entries
            .iter()
            .position(|entry| matches!(entry, Entry::Record { index: i, .. } if *i == index));
        if let Some(row) = row {
            self.ledger
                .scroll
                .scroll_to_item(row, ScrollStrategy::Center);
        }
        row.is_some()
    }
    fn refresh_ledger(&mut self) {
        let version = self.timeline.trace.version;
        let current =
            |(seen, filter): &(u64, Filter)| *seen == version && *filter == self.ledger.filter;
        if !self.ledger.seen.as_ref().is_some_and(current) {
            self.ledger.seen = Some((version, self.ledger.filter.clone()));
            self.ledger.entries = self
                .timeline
                .trace
                .entries(&self.timeline.calls, &self.ledger.filter);
        }
    }
    fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        let trace = &self.timeline.trace;
        let records: Vec<_> = self
            .ledger
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Record { index, .. } => Some(trace.records.get(*index)?.seq),
                Entry::Turn(_) => None,
            })
            .collect();
        let at = self
            .ledger
            .selected
            .and_then(|seq| records.iter().position(|other| *other == seq));
        let next = at.map_or(0, |at| at.saturating_add_signed(by));
        if let Some(seq) = records.get(next.min(records.len().saturating_sub(1))) {
            let seq = *seq;
            self.select_record(seq, cx);
            self.reveal_record(seq);
        }
    }
    pub(crate) fn trace(&mut self, cx: &mut Context<Self>) -> Div {
        self.refresh_ledger();
        let count = self.ledger.entries.len();
        let empty = self.timeline.trace.records.is_empty();
        let list = uniform_list(
            "trace-list",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range
                    .filter_map(|i| this.trace_row(i, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.ledger.scroll)
        .flex_1()
        .min_h_0();
        col()
            .flex_1()
            .min_h_0()
            .child(self.trace_tools(cx))
            .when(!empty, |x| x.child(self.overview(cx)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        col()
                            .id("trace-records")
                            .track_focus(&self.trace_focus)
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                match event.keystroke.key.as_str() {
                                    "down" => this.move_selection(1, cx),
                                    "up" => this.move_selection(-1, cx),
                                    "escape" => {
                                        this.ledger.selected = None;
                                        cx.notify();
                                    }
                                    _ => return,
                                }
                                cx.stop_propagation();
                            }))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .when(self.timeline.before.is_some(), |x| {
                                x.child(self.older_button(cx).justify_center().w_full())
                            })
                            .when(count == 0, |x| {
                                x.child(
                                    small(if empty {
                                        "还没有轨迹记录"
                                    } else {
                                        "没有匹配的记录"
                                    })
                                    .p_6()
                                    .text_center(),
                                )
                            })
                            .child(list),
                    )
                    .children(self.inspect_record(cx)),
            )
    }
    fn trace_tools(&self, cx: &mut Context<Self>) -> Div {
        let usage = self.timeline.trace.usage();
        let turns: Vec<_> = self.timeline.turns.keys().copied().collect();
        let folded = !turns.is_empty()
            && turns
                .iter()
                .all(|turn| self.ledger.filter.folded.contains(turn));
        let tool = |id: &'static str, pic: &'static str, label: &str, on: bool| {
            button(id, pic, label)
                .h(px(24.))
                .text_xs()
                .text_color(rgb(if on { BLUE } else { MUTED }))
        };
        let fold = |on: bool| {
            if on { "square-plus" } else { "square-minus" }
        };
        row()
            .h(px(34.))
            .flex_shrink_0()
            .px_3()
            .gap_1()
            .border_b_1()
            .border_color(rgb(LINE_COLOR))
            .child(
                tool("by-time", "clock", "时长", self.ledger.by_time).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.ledger.by_time = !this.ledger.by_time;
                        cx.notify();
                    },
                )),
            )
            .child(
                tool("fold-turns", fold(folded), "轮次", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.ledger.filter.folded = if folded {
                            Default::default()
                        } else {
                            turns.iter().copied().collect()
                        };
                        cx.notify();
                    },
                )),
            )
            .child(
                tool(
                    "fold-calls",
                    fold(self.ledger.filter.hide_calls),
                    "调用",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ledger.filter.hide_calls = !this.ledger.filter.hide_calls;
                    cx.notify();
                })),
            )
            .child(
                tool(
                    "fold-nested",
                    fold(self.ledger.filter.hide_nested),
                    "子调用",
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ledger.filter.hide_nested = !this.ledger.filter.hide_nested;
                    cx.notify();
                })),
            )
            .child(fill())
            .when(usage.output > 0, |x| {
                let input = usage.input + usage.cached + usage.written;
                let hit = usage.cached * 100 / input.max(1);
                x.child(small(format!(
                    "输入 {} · 输出 {} · 缓存命中 {hit}%",
                    tokens(input),
                    tokens(usage.output)
                )))
            })
            .child(
                div()
                    .w(px(180.))
                    .child(Input::new(&self.ledger.query).h(px(26.)).text_xs()),
            )
    }
    fn overview(&self, cx: &mut Context<Self>) -> Div {
        let trace = &self.timeline.trace;
        let calls = &self.timeline.calls;
        let spans = trace.spans(calls, self.ledger.by_time);
        let selected = self.ledger.selected.and_then(|seq| trace.position(seq));
        let bars: Vec<_> = spans
            .iter()
            .map(|span| {
                let record = &trace.records[span.index];
                let color = if trace.failed(record, calls) {
                    0xe5484d
                } else {
                    record.kind.colors().0
                };
                (span.clone(), color, Some(span.index) == selected)
            })
            .collect();
        let place = self.ledger.overview.clone();
        let hit = self.ledger.overview.clone();
        row()
            .h(px(54.))
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .border_b_1()
            .border_color(rgb(LINE_COLOR))
            .child(
                col()
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .text_color(rgb(MUTED))
                    .children(["输入", "模型", "工具"]),
            )
            .child(
                div()
                    .id("overview")
                    .mark("trace-overview")
                    .flex_1()
                    .h(px(42.))
                    .cursor_pointer()
                    .child(
                        canvas(
                            move |bounds, _, _| place.set(bounds),
                            move |bounds, _, w, _| {
                                let left: f32 = bounds.left().into();
                                let width: f32 = bounds.size.width.into();
                                let mut drawn = [f32::MIN; 3];
                                for (span, color, selected) in &bars {
                                    let start = left + span.range.start * width;
                                    let end = (left + span.range.end * width - 1.).max(start + 1.5);
                                    let lane = span.lane as usize;
                                    // Thousands of records share a pixel.
                                    if end - drawn[lane] < 0.75 && !selected {
                                        continue;
                                    }
                                    drawn[lane] = end;
                                    let top = bounds.top() + px(3. + lane as f32 * 14.);
                                    let area = |start: f32, end: f32| Bounds {
                                        origin: point(px(start), top),
                                        size: size(px((end - start).max(1.)), px(8.)),
                                    };
                                    let color: Hsla = rgb(*color).into();
                                    let token = span.token.map(|token| left + token * width);
                                    match token.filter(|token| *token > start && *token < end) {
                                        Some(token) => {
                                            w.paint_quad(gpui::fill(
                                                area(start, token),
                                                color.opacity(0.5),
                                            ));
                                            w.paint_quad(gpui::fill(area(token, end), color));
                                        }
                                        None => w.paint_quad(gpui::fill(area(start, end), color)),
                                    }
                                    if *selected {
                                        w.paint_quad(outline(
                                            area(start, end).dilate(px(2.)),
                                            rgb(BLUE),
                                            BorderStyle::Solid,
                                        ));
                                    }
                                }
                            },
                        )
                        .size_full(),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                        let bounds = hit.get();
                        let position = event.position() - bounds.origin;
                        let x = f32::from(position.x) / f32::from(bounds.size.width).max(1.);
                        let lane = (f32::from(position.y) / 14.).clamp(0., 2.) as u8;
                        // The closest bar of that lane, then of any lane.
                        let distance = |span: &trace::Span| {
                            let inside = span.range.contains(&x);
                            let gap = (span.range.start - x).max(x - span.range.end).max(0.);
                            (span.lane != lane, if inside { 0. } else { gap })
                        };
                        let nearest = spans.iter().min_by(|a, b| {
                            distance(a)
                                .partial_cmp(&distance(b))
                                .unwrap_or(std::cmp::Ordering::Equal)
                        });
                        let seq = nearest
                            .and_then(|span| this.timeline.trace.records.get(span.index))
                            .map(|record| record.seq);
                        if let Some(seq) = seq {
                            this.show_record(seq, w, cx);
                        }
                    })),
            )
    }
    fn trace_row(&self, i: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let base = row()
            .id(("trace", i))
            .w_full()
            .h(px(ROW))
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(rgb(0xf0f1f3))
            .cursor_pointer()
            .hover(|x| x.bg(rgb(PAPER)))
            .text_size(px(12.));
        let trace = &self.timeline.trace;
        let calls = &self.timeline.calls;
        let (index, depth) = match self.ledger.entries.get(i)? {
            Entry::Turn(number) => {
                let number = *number;
                let turn = self.timeline.turns.get(&number);
                let folded = self.ledger.filter.folded.contains(&number);
                let label = if number == 0 {
                    "轮次之间".to_owned()
                } else {
                    format!("第 {number} 轮")
                };
                return Some(
                    base.bg(rgb(PAPER))
                        .child(
                            icon(if folded {
                                "chevron-right"
                            } else {
                                "chevron-down"
                            })
                            .size(px(12.))
                            .text_color(rgb(MUTED)),
                        )
                        .child(div().font_weight(FontWeight::MEDIUM).child(label))
                        .child(fill())
                        .children(
                            turn.and_then(|turn| turn.millis())
                                .map(|t| small(millis(t))),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.ledger.filter.folded.remove(&number) {
                                this.ledger.filter.folded.insert(number);
                            }
                            cx.notify();
                        })),
                );
            }
            Entry::Record { index, depth } => (*index, *depth),
        };
        let record = trace.records.get(index)?;
        let call = record.call.as_ref().and_then(|id| calls.get(id));
        let failed = trace.failed(record, calls);
        let (color, background) = record.kind.colors();
        let label = if depth > 0 {
            "子工具"
        } else {
            record.kind.label()
        };
        let (start, end) = trace.period(record, calls);
        // The clock of the computer can be set back meanwhile.
        let time = end.map(|end| end.saturating_sub(start));
        let time = time.filter(|time| *time > 0);
        let seq = record.seq;
        let output = call.map(|call| {
            let text = if call.output.trim().is_empty() {
                call.error.as_str()
            } else {
                &call.output
            };
            timeline::clip(text, 160)
        });
        Some(
            base.mark("trace-record")
                .pl(px(12. + depth.min(8) as f32 * 18.))
                .when(self.ledger.selected == Some(seq), |x| x.bg(rgb(0xe9f0fe)))
                .child(
                    div()
                        .w(px(44.))
                        .flex_shrink_0()
                        .rounded_sm()
                        .text_center()
                        .text_size(px(11.))
                        .line_height(px(18.))
                        .bg(rgb(background))
                        .text_color(rgb(color))
                        .child(label),
                )
                .map(|x| match call {
                    Some(call) => x
                        .font_family(chat::mono(cx))
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_weight(FontWeight::MEDIUM)
                                .child(call.name.clone()),
                        )
                        .child(
                            div()
                                .w(relative(0.36))
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(MUTED))
                                .child(timeline::clip(&call.raw, 160)),
                        )
                        .child(small("→").flex_shrink_0())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(if failed { RED } else { 0x5a616b }))
                                .child(output.unwrap_or_default()),
                        ),
                    None => x.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(failed, |x| x.text_color(rgb(RED)))
                            .child(record.text.clone()),
                    ),
                })
                .children(time.map(|time| small(millis(time)).flex_shrink_0()))
                .on_click(cx.listener(move |this, _, w, cx| {
                    w.focus(&this.trace_focus, cx);
                    this.select_record(seq, cx);
                })),
        )
    }
    fn facts(&self, record: &Record, call: Option<&Arc<Call>>) -> Vec<(&'static str, String)> {
        let trace = &self.timeline.trace;
        let (start, end) = trace.period(record, &self.timeline.calls);
        let mut facts = vec![(
            "位置",
            match (record.turn, record.step) {
                (0, _) => "轮次之间".into(),
                (turn, 0) => format!("第 {turn} 轮"),
                (turn, step) => format!("第 {turn} 轮 · 第 {step} 步"),
            },
        )];
        if let Some(call) = call {
            let status = match call.status {
                Status::Running if self.running => "运行中",
                Status::Running => "未收到结果",
                Status::Done => "已完成",
                Status::Failed => "失败",
                Status::Interrupted => "已中断",
            };
            facts.push(("状态", status.into()));
            if let Some(parent) = &call.parent {
                let name = self
                    .timeline
                    .calls
                    .get(parent)
                    .map(|call| call.name.clone());
                facts.push(("上级调用", name.unwrap_or_default()));
            }
            if !call.children.is_empty() {
                facts.push(("子调用", call.children.len().to_string()));
            }
            if !call.decision.is_empty() {
                let decision = match call.decision.as_str() {
                    "asked" => "等待审批",
                    "allowed-once" => "允许一次",
                    "rejected" => "已拒绝",
                    "cancelled" => "已撤回",
                    _ => "无人处理",
                };
                facts.push(("审批", format!("{decision} · {}", call.reason)));
            }
            if !call.error.is_empty() {
                facts.push(("错误", call.error.clone()));
            }
        }
        if !record.model.is_empty() {
            facts.push(("模型", record.model.clone()));
        }
        facts.push(("开始时间", clock(start, "%Y-%m-%d %H:%M:%S%.3f")));
        if let Some(end) = end.filter(|end| *end > start) {
            facts.push(("总时长", millis(end - start)));
            if let Some(token) = record.first_token {
                facts.push(("首 token 延迟", millis(token.saturating_sub(start))));
                let decode = end.saturating_sub(token);
                if let Some(usage) = record.usage.filter(|_| decode > 0) {
                    let speed = usage.output as f64 * 1000. / decode as f64;
                    facts.push(("吞吐量", format!("{speed:.1} tok/s")));
                }
            }
        }
        if let Some(usage) = record.usage {
            facts.push((
                "输入",
                format!(
                    "{} tok · 缓存读取 {} · 缓存写入 {}",
                    tokens(usage.input + usage.cached + usage.written),
                    tokens(usage.cached),
                    tokens(usage.written)
                ),
            ));
            let reasoning = match usage.reasoning {
                0 => String::new(),
                count => format!(" · 推理 {}", tokens(count)),
            };
            facts.push(("输出", format!("{} tok{reasoning}", tokens(usage.output))));
        }
        facts
    }
    fn prepare_record(
        &mut self,
        record: &Record,
        call: Option<Arc<Call>>,
        tab: Tab,
        cx: &mut Context<Self>,
    ) -> chat::Laid<Sheet> {
        let schema = call
            .as_ref()
            .filter(|_| tab == Tab::Schema)
            .and_then(|call| self.timeline.trace.schema(&call.name, record.seq))
            .cloned();
        let before =
            self.ledger.sheet.take().filter(|ready| {
                (ready.seq, ready.tab, &ready.schema) == (record.seq, tab, &schema)
            });
        let same = |ready: &Prepared| match (&ready.call, &call) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        // A call that is still running can change with every frame.
        let lines = match &before {
            Some(ready) if same(ready) || !ready.lines.is_ready() => {
                let lines = ready.lines.clone();
                self.ledger.sheet = before;
                return lines;
            }
            before => before.as_ref().map(|ready| &ready.lines),
        };
        let (source, text, shape) = (call.clone(), record.detail.clone(), schema.clone());
        let written = record.kind == Kind::Assistant;
        let build = move || match (&source, tab) {
            (Some(call), Tab::Summary) => sheet::of_call(call),
            (Some(call), Tab::Input) => Sheet::input(&call.raw),
            (Some(call), Tab::Output) if call.status == Status::Failed => Sheet::failure(call),
            (Some(call), Tab::Output) => Sheet::json_or_text(&call.output),
            (Some(_), Tab::Schema) => match &shape {
                Some(schema) => Sheet::json_or_text(schema),
                None => Sheet::plain("Schema 不可用，请加载更早的历史", Tint::Muted),
            },
            (None, _) if written => Sheet::code(&text, "markdown", None),
            (None, _) => Sheet::plain(&text, Tint::Plain),
        };
        let lines = Self::lay_out(lines, build, |_| (), cx);
        self.ledger.sheet = Some(Prepared {
            seq: record.seq,
            tab,
            call,
            schema,
            lines: lines.clone(),
        });
        lines
    }
    fn inspect_record(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let index = self.timeline.trace.position(self.ledger.selected?)?;
        let record = self.timeline.trace.records[index].clone();
        let call = record
            .call
            .as_ref()
            .and_then(|id| self.timeline.calls.get(id))
            .cloned();
        let tab = if call.is_some() {
            self.ledger.tab
        } else {
            Tab::Summary
        };
        let lines = self.prepare_record(&record, call.clone(), tab, cx);
        let waiting = lines.get().is_none();
        let sheet = lines.get().cloned().unwrap_or_default();
        let facts = self.facts(&record, call.as_ref());
        let (color, background) = record.kind.colors();
        let copy = sheet.copy.clone();
        let whole = sheet.is_cut().then(|| {
            let title = record.kind.label().to_owned();
            let (part, all) = (sheet.copy.clone(), call.clone());
            let all = all.filter(|_| tab == Tab::Summary);
            row()
                .px_3()
                .py_1()
                .flex_shrink_0()
                .child(small("有的行太长，这里没有显示完整。").flex_1())
                .child(
                    button("whole-record", "maximize-2", "查看全文")
                        .mark("whole-record")
                        .text_xs()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let text = match &all {
                                Some(call) => sheet::whole(call).into(),
                                None => part.clone(),
                            };
                            this.open_detail(title.clone(), text, cx);
                        })),
                )
        });
        let tabs = [
            ("tab-summary", "概述", Tab::Summary),
            ("tab-input", "参数", Tab::Input),
            ("tab-output", "结果", Tab::Output),
            ("tab-schema", "Schema", Tab::Schema),
        ];
        let title = call.as_ref().map(|call| call.name.clone());
        let jump = call.as_ref().map(|call| call.id.clone());
        Some(
            col()
                .w(px(400.))
                .flex_shrink_0()
                .h_full()
                .border_l_1()
                .border_color(rgb(LINE_COLOR))
                .child(
                    row()
                        .h(px(40.))
                        .px_3()
                        .flex_shrink_0()
                        .child(
                            div()
                                .px_2()
                                .rounded_sm()
                                .text_xs()
                                .bg(rgb(background))
                                .text_color(rgb(color))
                                .child(record.kind.label()),
                        )
                        .children(title.map(|title| {
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(chat::mono(cx))
                                .text_size(px(13.))
                                .child(title)
                        }))
                        .when(sheet.added + sheet.removed > 0, |x| {
                            x.child(changes(&sheet))
                        })
                        .child(fill())
                        .children(jump.map(|id| {
                            button("in-chat", "message-square", "对话")
                                .text_xs()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.panel(Panel::Chat, cx);
                                    this.reveal_call(&id, cx);
                                }))
                        }))
                        .when(!waiting, |x| {
                            x.child(
                                button("copy-record", "copy", "")
                                    .mark("copy-record")
                                    .on_click(move |_, _, cx| {
                                        let text = ClipboardItem::new_string(copy.to_string());
                                        cx.write_to_clipboard(text);
                                    }),
                            )
                        })
                        .child(button("close-record", "close", "").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.ledger.selected = None;
                                cx.notify();
                            },
                        ))),
                )
                .when(call.is_some(), |x| {
                    x.child(
                        row()
                            .h(px(32.))
                            .px_3()
                            .gap_4()
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(rgb(LINE_COLOR))
                            .children(tabs.map(|(id, label, to)| {
                                div()
                                    .id(id)
                                    .mark(id)
                                    .h_full()
                                    .text_size(px(13.))
                                    .cursor_pointer()
                                    .text_color(rgb(if tab == to { BLUE } else { MUTED }))
                                    .when(tab == to, |x| x.border_b_2().border_color(rgb(BLUE)))
                                    .child(label)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.ledger.tab = to;
                                        this.ledger.sheet_scroll = UniformListScrollHandle::new();
                                        cx.notify();
                                    }))
                            })),
                    )
                })
                .when(tab == Tab::Summary, |x| {
                    x.child(
                        col()
                            .p_3()
                            .gap_1()
                            .flex_shrink_0()
                            .border_b_1()
                            .border_color(rgb(LINE_COLOR))
                            .children(facts.into_iter().map(|(name, value)| {
                                div()
                                    .flex()
                                    .gap_3()
                                    .text_size(px(12.))
                                    .child(
                                        div()
                                            .w(px(88.))
                                            .flex_shrink_0()
                                            .text_color(rgb(MUTED))
                                            .child(name),
                                    )
                                    .child(div().flex_1().min_w_0().child(value))
                            })),
                    )
                })
                .children(whole)
                .when_some(
                    call.filter(|call| !call.pictures.is_empty() && tab != Tab::Schema),
                    |x, call| {
                        let pictures: Arc<[_]> = call.pictures.clone().into();
                        x.child(div().p_3().child(self.thumbnails(&pictures, false, cx)))
                    },
                )
                .child(if waiting {
                    small("正在整理…")
                        .mark("laying-out")
                        .p_3()
                        .into_any_element()
                } else if sheet.lines.is_empty() {
                    small("无内容").p_3().into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .p_3()
                        .child(
                            self.sheet_view("record-lines", &sheet, &self.ledger.sheet_scroll)
                                .flex_1()
                                .min_h_0(),
                        )
                        .into_any_element()
                }),
        )
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use crate::screens::{Stage, nested};
    use serde_json::json;
    /// A record can be a whole file as well.
    #[test]
    fn a_slow_record_follows_later() {
        let (mut stage, _jobs) = Stage::alone();
        stage.call("bash", json!({"command":"ls"}), Some("done"));
        stage.slow();
        stage.poke(|app, w, cx| app.show_in_trace(&"c".into(), w, cx));
        assert!(stage.shows("laying-out"));
        stage.act(|_, _, _| ());
        assert!(!stage.shows("laying-out"));
        let shown = |stage: &mut Stage| stage.act(|app, _, _| app.ledger.inspected());
        assert_eq!(shown(&mut stage), "ls\n输出\ndone\n");
        // Another change does not start a second one beside it.
        stage.poke(|app, _, _| app.ledger.sheet.as_mut().unwrap().lines = Default::default());
        stage.tell(nested());
        assert_eq!(shown(&mut stage), "");
    }
    #[test]
    fn the_input_of_a_call_shows_every_character() {
        let (mut stage, _jobs) = Stage::alone();
        stage.call("bash", json!({"command":"a\u{202e}b"}), None);
        stage.act(|app, w, cx| app.show_in_trace(&"c".into(), w, cx));
        stage.click("tab-input");
        let shown = stage.act(|app, _, _| app.ledger.inspected());
        assert!(shown.contains(r"a\u{202e}b"), "{shown}");
    }
}
