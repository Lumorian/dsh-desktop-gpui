//! Rows of the conversation: turn headings, replies, tool cards and images.
use super::*;
use crate::view::fill;
use crate::{
    calls::{Call, Status},
    highlight::Tone,
    markdown::{Alignment, Block, Code, Kind, Marker, Rich, Table},
    sheet::{Line, Sheet, Tint},
    timeline::{Content, Role, Row},
    view::*,
};
use std::{cell::OnceCell, ops::Range, rc::Rc, sync::Arc};

/// Lines of a tool card before it links to the complete output.
const PREVIEW: usize = 16;
/// Nested calls that a card lists. A script can make thousands.
const CHILDREN: usize = 100;
/// How long a frame waits for lines before it is drawn without them.
const PATIENCE: Duration = Duration::from_millis(5);
pub const MONO: f32 = 12.;
pub const LINE: f32 = 19.;

/// An unfolded tool card. `call` tells whether the sheet is still current.
pub struct Opened {
    pub call: Arc<Call>,
    pub lines: Laid<Sheet>,
}

/// Something for the screen that is laid out off the UI thread.
pub struct Laid<T> {
    ready: Rc<OnceCell<Arc<T>>>,
    /// What stays on screen until then.
    before: Option<Arc<T>>,
    /// Nobody waits for it any more when this is dropped.
    _job: Option<Rc<Task<()>>>,
}
impl<T> Laid<T> {
    pub fn is_ready(&self) -> bool {
        self.ready.get().is_some()
    }
    pub fn get(&self) -> Option<&Arc<T>> {
        self.ready.get().or(self.before.as_ref())
    }
}
impl<T> Default for Laid<T> {
    fn default() -> Self {
        Self {
            ready: Rc::default(),
            before: None,
            _job: None,
        }
    }
}
impl<T> Clone for Laid<T> {
    fn clone(&self) -> Self {
        Self {
            ready: self.ready.clone(),
            before: self.before.clone(),
            _job: self._job.clone(),
        }
    }
}

fn styles(rich: &Rich) -> Vec<(Range<usize>, HighlightStyle)> {
    rich.marks
        .iter()
        .map(|(range, mark)| {
            let mut style = HighlightStyle::default();
            if mark.bold {
                style.font_weight = Some(FontWeight::SEMIBOLD);
            }
            if mark.italic || mark.math {
                style.font_style = Some(FontStyle::Italic);
            }
            if mark.strike {
                style.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                });
            }
            if mark.code {
                style.background_color = Some(rgb(0xf0f1f3).into());
            }
            if mark.link {
                style.color = Some(rgb(BLUE).into());
            }
            (range.clone(), style)
        })
        .collect()
}

/// The styles that can be drawn. GPUI cuts the text where they say, and panics
/// if one ends inside of a character or starts before the end of the last one.
fn drawable(
    text: &str,
    styles: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut done = 0;
    let fits = |(range, _): &(Range<usize>, _)| {
        let fits = (done..range.end).contains(&range.start)
            && text.is_char_boundary(range.start)
            && text.is_char_boundary(range.end);
        if fits {
            done = range.end;
        }
        fits
    };
    styles.into_iter().filter(fits).collect()
}
fn styled(
    text: SharedString,
    styles: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> StyledText {
    let styles = drawable(&text, styles);
    StyledText::new(text).with_highlights(styles)
}

/// Inline text. Only web and mail links open, a reply cannot launch files.
pub fn rich(id: impl Into<ElementId>, text: &Rich, cx: &App) -> AnyElement {
    let mono = mono(cx);
    let code: Vec<_> = text
        .marks
        .iter()
        .filter(|(_, mark)| mark.code || mark.math)
        .map(|(range, _)| (range.clone(), mono.clone()))
        .collect();
    let styled = styled(text.text.clone(), styles(text)).with_font_family_overrides(code);
    let links: Vec<_> = text
        .links
        .iter()
        .filter(|(_, url)| {
            ["https://", "http://", "mailto:"]
                .iter()
                .any(|scheme| url.starts_with(scheme))
        })
        .cloned()
        .collect();
    if links.is_empty() {
        return styled.into_any_element();
    }
    let (ranges, urls): (Vec<_>, Vec<_>) = links.into_iter().unzip();
    InteractiveText::new(id, styled)
        .on_click(ranges, move |index, _, cx| cx.open_url(&urls[index]))
        .into_any_element()
}

pub fn mono(cx: &App) -> SharedString {
    Theme::global(cx).mono_font_family.clone()
}

pub fn sheet_line(line: &Line, digits: usize, cx: &App) -> Div {
    let (start, text) = parts(line, digits, cx);
    start.h(px(LINE)).whitespace_nowrap().child(text)
}
/// The same, but what has no room goes on below.
pub fn whole_line(line: &Line, digits: usize, cx: &App) -> Div {
    let (start, text) = parts(line, digits, cx);
    start.min_h(px(LINE)).child(fill().child(text))
}
fn parts(line: &Line, digits: usize, cx: &App) -> (Div, StyledText) {
    let (background, color) = match line.tint {
        Tint::Added => (Some(0xe6f4ea), INK),
        Tint::Removed => (Some(0xfbe9e7), INK),
        Tint::Muted => (None, MUTED),
        Tint::Error => (None, RED),
        Tint::Title => (None, INK),
        Tint::Plain => (None, 0x30343a),
    };
    let sign = match line.tint {
        Tint::Added => "+",
        Tint::Removed => "−",
        _ => "",
    };
    let highlights = line.inks.iter().map(|(range, ink)| {
        let style = HighlightStyle {
            color: ink.color.map(|color| rgb(color).into()),
            background_color: ink.back.map(|color| rgb(color).into()),
            font_weight: ink.bold.then_some(FontWeight::BOLD),
            font_style: ink.italic.then_some(FontStyle::Italic),
            underline: ink.underline.then(|| UnderlineStyle {
                thickness: px(1.),
                ..UnderlineStyle::default()
            }),
            ..HighlightStyle::default()
        };
        (range.clone(), style)
    });
    let start = div()
        .flex()
        .min_w_full()
        .line_height(px(LINE))
        .font_family(mono(cx))
        .text_size(px(MONO))
        .text_color(rgb(color))
        .when_some(background, |x, color| x.bg(rgb(color)))
        .when(line.tint == Tint::Title, |x| {
            x.font_weight(FontWeight::SEMIBOLD)
        })
        .when(digits > 0, |x| {
            x.child(
                div()
                    .w(px(digits as f32 * 7.5 + 10.))
                    .flex_shrink_0()
                    .pr_2()
                    .text_right()
                    .text_color(rgb(0xa3a8b0))
                    .children(line.number.map(|number| number.to_string())),
            )
            .child(div().w(px(12.)).flex_shrink_0().child(sign))
        });
    (start, styled(line.text.clone(), highlights))
}
/// Width of the number column, or zero when no line has a number.
pub fn digits(sheet: &Sheet) -> usize {
    let last = sheet.lines.iter().filter_map(|line| line.number).max();
    match last {
        Some(last) => last.to_string().len().max(2),
        None if sheet.added + sheet.removed > 0 => 1,
        None => 0,
    }
}

fn code_rows(code: &Code, cx: &App) -> Div {
    let diff = matches!(code.lang.as_ref(), "diff" | "patch");
    let body = if diff {
        let sheet = Sheet::code(&code.text, "", None);
        col().children(sheet.lines.iter().map(|line| {
            let mut line = line.clone();
            line.tint = match line.text.as_bytes().first() {
                Some(b'+') => Tint::Added,
                Some(b'-') => Tint::Removed,
                Some(b'@') => Tint::Muted,
                _ => Tint::Plain,
            };
            sheet_line(&line, 0, cx).px_4()
        }))
    } else {
        let highlights = code.spans.iter().map(|(range, tone): &(_, Tone)| {
            let style = HighlightStyle::color(rgb(tone.color()).into());
            (range.clone(), style)
        });
        // Split rows end with the newline that starts the next one.
        let text = code.text.strip_suffix('\n').unwrap_or(&code.text);
        let text = SharedString::from(text.to_owned());
        let end = text.len();
        let highlights = highlights.map(|(range, style)| (range.start..range.end.min(end), style));
        let body = col().px_4().mark(text.clone());
        body.child(styled(text, highlights))
    };
    body.w_full()
        .bg(rgb(PAPER))
        .font_family(mono(cx))
        .text_size(px(MONO))
        .line_height(px(LINE))
        .when(code.last, |x| x.rounded_b(px(12.)).pb_3())
}

fn table(index: usize, table: &Table, cx: &App) -> Div {
    let total: f32 = table.widths.iter().sum();
    let line = |row: &[Rich], head: bool, last: bool, at: usize| {
        div()
            .flex()
            .when(!last, |x| x.border_b_1().border_color(rgb(LINE_COLOR)))
            .when(head, |x| x.bg(rgb(PAPER)).font_weight(FontWeight::MEDIUM))
            .children(table.widths.iter().enumerate().map(|(i, width)| {
                div()
                    .w(relative(width / total))
                    .min_w_0()
                    .px_3()
                    .py(px(6.))
                    .when(matches!(table.align.get(i), Some(Alignment::Right)), |x| {
                        x.text_right()
                    })
                    .when(matches!(table.align.get(i), Some(Alignment::Center)), |x| {
                        x.text_center()
                    })
                    .children(row.get(i).map(|cell| {
                        rich(
                            SharedString::from(format!("cell-{index}-{at}-{i}")),
                            cell,
                            cx,
                        )
                    }))
            }))
    };
    let count = table.rows.len();
    col()
        .w_full()
        .text_size(px(13.))
        .line_height(px(20.))
        .border_l_1()
        .border_r_1()
        .border_color(rgb(LINE_COLOR))
        .when(table.first, |x| x.border_t_1().rounded_t(px(8.)))
        .when(table.last, |x| x.border_b_1().rounded_b(px(8.)))
        .when(!table.head.is_empty(), |x| {
            x.child(line(&table.head, true, table.last && count == 0, 0))
        })
        .children(
            table
                .rows
                .iter()
                .enumerate()
                .map(|(i, row)| line(row, false, table.last && i + 1 == count, i + 1)),
        )
}

/// One Markdown block. `index` only has to be unique among visible rows.
pub fn block(index: usize, block: &Block, cx: &App) -> Div {
    let source = match &block.kind {
        Kind::Code(code) => code.source.clone(),
        _ => "".into(),
    };
    block_with(index, block, move |_| source.to_string(), cx)
}
/// `code` returns the complete code that a header copies.
fn block_with(
    index: usize,
    block: &Block,
    code: impl Fn(&App) -> String + 'static,
    cx: &App,
) -> Div {
    let whole = code;
    let text = |rich_text: &Rich| rich(("text", index), rich_text, cx);
    let body = match &block.kind {
        Kind::Text(part) => div().line_height(px(24.)).child(text(part)),
        Kind::Heading(level, part) => {
            let size = match level {
                1 => 21.,
                2 => 18.,
                3 => 16.,
                _ => 14.,
            };
            div()
                .pt(px(10.))
                .pb(px(2.))
                .text_size(px(size))
                .line_height(px(size * 1.5))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text(part))
        }
        Kind::Rule => div().my_3().h(px(1.)).bg(rgb(LINE_COLOR)),
        Kind::Table(part) => div().py_1().child(table(index, part, cx)),
        Kind::Code(code) => col()
            .when(code.first, |x| x.pt_1())
            .when(code.first, |x| {
                x.child(
                    row()
                        .h(px(38.))
                        .pl_4()
                        .pr_2()
                        .bg(rgb(PAPER))
                        .rounded_t(px(12.))
                        .child(small(code.lang.clone()))
                        .child(fill())
                        .child(
                            button("copy-code", "copy", "")
                                .id(("copy-code", index))
                                .size(px(26.))
                                .mark("copy-code")
                                .on_click(move |_, _, cx| {
                                    let text = ClipboardItem::new_string(whole(cx));
                                    cx.write_to_clipboard(text);
                                }),
                        ),
                )
            })
            .child(code_rows(code, cx)),
    };
    let marker = block.marker.map(|marker| {
        let slot = div()
            .absolute()
            .left(px(-22.))
            .w(px(18.))
            .h(px(24.))
            .line_height(px(24.))
            .text_right()
            .text_color(rgb(MUTED));
        match marker {
            Marker::Bullet => slot.child("•"),
            // Three digits do not fit the gutter and may use the margin.
            Marker::Number(number) => slot.left(px(-34.)).w(px(30.)).child(format!("{number}.")),
            Marker::Task(done) => slot.flex().items_center().justify_end().child(
                div()
                    .size(px(14.))
                    .rounded_sm()
                    .border_1()
                    .border_color(rgb(if done { BLUE } else { 0xb8bdc5 }))
                    .when(done, |x| {
                        x.bg(rgb(BLUE))
                            .child(icon("check").size(px(12.)).text_color(white()))
                    }),
            ),
        }
    });
    let mut body = div()
        .relative()
        .w_full()
        .min_w_0()
        .children(marker)
        .child(body);
    if block.indent > 0 {
        body = div().w_full().pl(px(24. * block.indent as f32)).child(body);
    }
    for _ in 0..block.quote.min(8) {
        body = div()
            .w_full()
            .pl_3()
            .border_l_2()
            .border_color(rgb(0xd5dae1))
            .text_color(rgb(0x5a616b))
            .child(body);
    }
    body.w_full()
        .py(px(if block.indent > 0 { 2. } else { 5. }))
        .when(matches!(block.kind, Kind::Code(_) | Kind::Table(_)), |x| {
            x.py_0()
        })
}

impl Desktop {
    fn turn_heading(&self, number: u64, cx: &mut Context<Self>) -> Div {
        let turn = self
            .timeline
            .turns
            .get(&number)
            .cloned()
            .unwrap_or_default();
        let running = turn.ended.is_none() && self.running;
        let text = match (turn.ended.is_some() || !running, turn.failed) {
            (false, _) => "深度求索中…".to_owned(),
            (true, true) => "处理失败".into(),
            (true, false) => match turn.millis() {
                Some(time) => format!("已完成，用时 {}", trace::millis(time)),
                None => "已完成".into(),
            },
        };
        let color = if running {
            BLUE
        } else if turn.failed {
            RED
        } else {
            MUTED
        };
        let toggle = turn.steps > 0;
        div().w_full().pt(px(16.)).pb(px(10.)).child(
            row()
                .id(("turn", number as usize))
                .gap_1()
                .pb(px(8.))
                .border_b_1()
                .border_color(rgb(LINE_COLOR))
                .text_color(rgb(color))
                .child(text)
                .when(toggle, |x| {
                    x.cursor_pointer()
                        .child(
                            icon(if turn.is_open() {
                                "chevron-up"
                            } else {
                                "chevron-down"
                            })
                            .size(px(12.))
                            .text_color(rgb(MUTED)),
                        )
                        .child(fill())
                        .child(small(format!("{} 个步骤", turn.steps)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_turn(number);
                            cx.notify();
                        }))
                }),
        )
    }
    pub fn toggle_turn(&mut self, number: u64) {
        let Some(turn) = self.timeline.turns.get_mut(&number) else {
            return;
        };
        turn.open = Some(!turn.is_open());
        let rows = &self.timeline.rows;
        let first = rows.iter().position(|row| row.turn == number);
        let last = rows.iter().rposition(|row| row.turn == number);
        if let (Some(first), Some(last)) = (first, last) {
            self.list.pause_following_tail();
            self.list.remeasure_items(first..last + 1);
        }
    }
    /// Unfold a call, and the turn around it.
    pub fn reveal_call(&mut self, id: &Arc<str>, cx: &mut Context<Self>) {
        let root = self.timeline.calls.root(id);
        let Some(index) = self.timeline.row_of_call(&root) else {
            return;
        };
        let turn = self.timeline.rows[index].turn;
        if self.timeline.hidden(&self.timeline.rows[index]) {
            self.toggle_turn(turn);
        }
        if !self.opened.contains_key(&root) {
            self.toggle_call(&root, cx);
        }
        self.wheel.clear();
        self.list.pause_following_tail();
        self.list.scroll_to_reveal_item(index);
    }
    pub fn toggle_call(&mut self, id: &Arc<str>, cx: &mut Context<Self>) {
        if self.opened.remove(id).is_none()
            && let Some(call) = self.timeline.calls.get(id).cloned()
        {
            self.prepare(call, cx);
        }
        if let Some(index) = self.timeline.row_of_call(id) {
            self.list.remeasure_items(index..index + 1);
        }
        cx.notify();
    }
    /// Lay something out off the UI thread. Coloring takes milliseconds for
    /// each KiB, and how many depends on the language. Most of it is ready at
    /// once, for the rest `done` is called later.
    pub fn lay_out<T: Send + Sync + 'static>(
        before: Option<&Laid<T>>,
        build: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self) + 'static,
        cx: &mut Context<Self>,
    ) -> Laid<T> {
        let mut laid = Laid {
            before: before.and_then(Laid::get).cloned(),
            ..Laid::default()
        };
        let task = cx.background_spawn(async move { Arc::new(build()) });
        let task = match cx.foreground_executor().block_with_timeout(PATIENCE, task) {
            Ok(value) => {
                let _ = laid.ready.set(value);
                return laid;
            }
            Err(task) => task,
        };
        let ready = laid.ready.clone();
        laid._job = Some(Rc::new(cx.spawn(async move |view, cx| {
            let _ = ready.set(task.await);
            let _ = view.update(cx, |this, cx| {
                done(this);
                cx.notify();
            });
        })));
        laid
    }
    fn prepare(&mut self, call: Arc<Call>, cx: &mut Context<Self>) {
        let (source, id) = (call.clone(), call.id.clone());
        let lines = Self::lay_out(
            self.opened.get(&call.id).map(|opened| &opened.lines),
            move || sheet::of_call(&source),
            move |this| {
                if let Some(index) = this.timeline.row_of_call(&id) {
                    this.list.remeasure_items(index..index + 1);
                }
            },
            cx,
        );
        self.opened.insert(call.id.clone(), Opened { call, lines });
    }
    fn call_status(&self, call: &Call) -> Div {
        let mut status = row().gap_2().flex_shrink_0().text_xs();
        if !call.decision.is_empty() {
            let (text, color) = match call.decision.as_str() {
                "asked" => ("等待审批", ORANGE),
                "allowed-once" => ("已允许", MUTED),
                "rejected" => ("已拒绝", RED),
                _ => ("审批未完成", MUTED),
            };
            status = status.child(div().text_color(rgb(color)).child(text));
        }
        if let Some(code) = call.exit_code().filter(|code| *code != 0) {
            status = status.child(
                div()
                    .text_color(rgb(ORANGE))
                    .child(format!("退出码 {code}")),
            );
        }
        match call.status {
            Status::Running if self.running => {
                status.child(div().size(px(7.)).rounded_full().bg(rgb(BLUE)))
            }
            Status::Running => status,
            Status::Failed => status.child(div().text_color(rgb(RED)).child("失败")),
            Status::Interrupted => status.child(div().text_color(rgb(RED)).child("已中断")),
            Status::Done => status.children(
                call.millis()
                    .filter(|time| *time >= 100)
                    .map(|time| div().text_color(rgb(MUTED)).child(trace::millis(time))),
            ),
        }
    }
    fn call_card(&mut self, id: &Arc<str>, cx: &mut Context<Self>) -> AnyElement {
        let Some(call) = self.timeline.calls.get(id).cloned() else {
            return div().into_any_element();
        };
        // A call that is still running can change with every frame.
        if self
            .opened
            .get(id)
            .is_some_and(|opened| opened.lines.is_ready() && !Arc::ptr_eq(&opened.call, &call))
        {
            self.prepare(call.clone(), cx);
        }
        let opened = self.opened.get(id);
        let (pic, verb) = call.verb();
        let toggle = id.clone();
        let failed = matches!(call.status, Status::Failed | Status::Interrupted);
        // A path is easier to recognize by its end.
        let target = match call.target.rsplit_once('/') {
            Some((_, name)) if call.target.starts_with('/') && !name.is_empty() => name,
            _ => &call.target,
        };
        let head = row()
            .id(SharedString::from(format!("call-{id}")))
            .h(px(28.))
            .gap_2()
            .rounded_md()
            .cursor_pointer()
            .hover(|x| x.bg(rgb(PAPER)))
            .child(
                icon(pic)
                    .size(px(14.))
                    .text_color(rgb(if failed { RED } else { MUTED })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .text_color(rgb(MUTED))
                    .child(verb.to_owned()),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .text_color(rgb(0x4a5059))
                    .child(target.to_owned()),
            )
            .when_some(opened.and_then(|opened| opened.lines.get()), |x, sheet| {
                x.when(sheet.added + sheet.removed > 0, |x| x.child(changes(sheet)))
            })
            .child(fill())
            .child(self.call_status(&call))
            .child(
                icon(if opened.is_some() {
                    "chevron-down"
                } else {
                    "chevron-right"
                })
                .size(px(12.))
                .text_color(rgb(MUTED)),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_call(&toggle, cx)));
        let body = opened.map(|opened| match opened.lines.get() {
            None => small("正在整理输出…").pl_6(),
            Some(sheet) => self.call_body(&call, sheet, cx),
        });
        col()
            .w_full()
            .py(px(1.))
            .child(head)
            .children(body)
            .into_any_element()
    }
    fn call_body(&self, call: &Call, sheet: &Arc<Sheet>, cx: &mut Context<Self>) -> Div {
        let width = digits(sheet);
        let count = sheet.lines.len();
        let shown = if count <= PREVIEW + 4 { count } else { PREVIEW };
        let copy = sheet.copy.clone();
        let (full, open) = (call.id.clone(), call.id.clone());
        let all = if sheet.is_cut() {
            Some("查看全文".to_owned())
        } else {
            (shown < count).then(|| format!("查看全部 {count} 行"))
        };
        let key = |name: &str| SharedString::from(format!("{name}-{}", call.id));
        col()
            .mark("call-body")
            .mt_1()
            .mb_2()
            .ml_6()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(LINE_COLOR))
            .overflow_hidden()
            .child(
                col()
                    .id(key("lines"))
                    .overflow_x_scroll()
                    .py_2()
                    .px_3()
                    .children(
                        sheet.lines[..shown]
                            .iter()
                            .map(|line| sheet_line(line, width, cx)),
                    ),
            )
            .when(!call.pictures.is_empty(), |x| {
                let pictures: Arc<[_]> = call.pictures.clone().into();
                x.child(
                    div()
                        .px_3()
                        .pb_2()
                        .child(self.thumbnails(&pictures, false, cx)),
                )
            })
            .children(call.children.iter().take(CHILDREN).filter_map(|id| {
                let child = self.timeline.calls.get(id)?;
                let (pic, verb) = child.verb();
                Some(
                    row()
                        .px_3()
                        .h(px(26.))
                        .border_t_1()
                        .border_color(rgb(LINE_COLOR))
                        .child(icon(pic).size(px(13.)).text_color(rgb(MUTED)))
                        .child(small(verb.to_owned()).flex_shrink_0())
                        .child(small(child.target.clone()).min_w_0().flex_1())
                        .child(self.call_status(child))
                        .mark("child-call"),
                )
            }))
            .when(call.children.len() > CHILDREN, |x| {
                let more = call.children.len() - CHILDREN;
                let more = format!("还有 {more} 个子调用，可在轨迹中查看");
                x.child(small(more).mark("more-children").px_3().py_1())
            })
            .child(
                row()
                    .gap_1()
                    .px_2()
                    .h(px(32.))
                    .bg(rgb(PAPER))
                    .text_xs()
                    .when_some(all, |x, all| {
                        x.child(
                            button("all", "maximize-2", &all)
                                .id(key("all"))
                                .mark(format!("all-{}", call.id))
                                .text_xs()
                                .h(px(24.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_sheet(&full, cx);
                                })),
                        )
                    })
                    .child(fill())
                    .child(
                        button("in-trace", "chart-gantt", "轨迹")
                            .id(key("trace"))
                            .text_xs()
                            .h(px(24.))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.show_in_trace(&open, w, cx);
                            })),
                    )
                    .child(
                        button("copy-call", "copy", "复制")
                            .id(key("copy"))
                            .text_xs()
                            .h(px(24.))
                            .on_click(move |_, _, cx| {
                                let text = ClipboardItem::new_string(copy.to_string());
                                cx.write_to_clipboard(text);
                            }),
                    ),
            )
    }
    /// The complete output of one call.
    pub fn open_sheet(&mut self, id: &Arc<str>, cx: &mut Context<Self>) {
        if let Some(sheet) = self
            .opened
            .get(id)
            .and_then(|opened| opened.lines.get().cloned())
            && let Some(call) = self.timeline.calls.get(id)
        {
            let title = format!("{} · {}", call.verb().1, call.target);
            // Lines of any length can be read there.
            if sheet.is_cut() {
                let text = sheet::whole(call).into();
                self.open_detail(title, text, cx);
                return;
            }
            self.renaming = false;
            self.detail = None;
            self.full = Some((title, sheet));
            self.full_scroll = UniformListScrollHandle::new();
            self.panel = Panel::Detail;
            cx.notify();
        }
    }
    pub fn sheet_view(
        &self,
        id: &'static str,
        sheet: &Arc<Sheet>,
        scroll: &UniformListScrollHandle,
    ) -> UniformList {
        let width = digits(sheet);
        let lines = sheet.clone();
        // The widest line decides how far the view scrolls sideways.
        let widest = sheet
            .lines
            .iter()
            .enumerate()
            .max_by_key(|(_, line)| line.text.len())
            .map(|(i, _)| i);
        uniform_list(id, sheet.lines.len(), move |range, _, cx| {
            range
                .map(|i| sheet_line(&lines.lines[i], width, cx))
                .collect::<Vec<_>>()
        })
        .with_width_from_item(widest)
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(scroll)
    }
    pub(crate) fn message(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        if let Some(b) = &mut self.bench {
            b.draws += 1;
        }
        let Some(item) = self.timeline.rows.get(index) else {
            return div().into_any_element();
        };
        if self.timeline.hidden(item) {
            return div().into_any_element();
        }
        let role = item.role;
        let number = item.turn;
        let last = self.timeline.ends_message(index);
        let copy = button("copy", "copy", "")
            .size(px(26.))
            .opacity(0.6)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(this.timeline.copy_text(index)));
            }));
        let content = item.content.clone();
        let mut column = col().w_full().max_w(px(680.));
        column = match (&content, role) {
            (_, Role::Turn) => column.child(self.turn_heading(number, cx)),
            (Content::Call(id), _) => column.child(self.call_card(id, cx)),
            (Content::Offer(id), _) => {
                let turn = self.timeline.turns.get(&number);
                let done = turn.is_none_or(|turn| turn.ended.is_some());
                column.child(self.offer(id, done, cx))
            }
            (Content::Markdown(part), _) => column
                // A card takes its place, also while it is written.
                .when(!part.is_card(), |x| {
                    // The rows of an open reply only know a part of its code.
                    let view = cx.entity();
                    let code = move |cx: &App| view.read(cx).timeline.code(index);
                    x.child(block_with(index, part, code, cx))
                })
                .when(last && index < self.timeline.live_start(), |x| {
                    x.child(row().mt(px(4.)).child(copy))
                }),
            (Content::Pictures(pictures), _) => {
                // The text of the same message ends here as well.
                let text = item.label.is_empty() && last;
                column
                    .pt_2()
                    .when(role == Role::User, |x| x.items_end())
                    .child(self.thumbnails(pictures, role == Role::User, cx))
                    .when(text, |x| {
                        x.child(row().mt(px(6.)).child(copy.mark("copy-message")))
                    })
            }
            (Content::Plain, Role::User | Role::Assistant) => {
                let text = self.visible_text.get(index, &item.body);
                column
                    .when(!item.label.is_empty(), |x| x.pt(px(16.)))
                    .items_end()
                    .child(
                        div()
                            .min_w_0()
                            .line_height(px(22.))
                            .whitespace_normal()
                            .bg(rgb(0xedf3fd))
                            .px_4()
                            .py(px(10.))
                            .rounded(px(16.))
                            .max_w(relative(0.92))
                            .child(text),
                    )
                    .when(last, |x| x.child(row().mt(px(6.)).child(copy)))
            }
            (Content::Plain, _) => {
                let Row {
                    label,
                    body,
                    detail,
                    ..
                } = item;
                let expandable = detail.is_some();
                let error = role == Role::Error;
                let text = self.visible_text.get(index, body);
                column.child(
                    row()
                        .id(("step", index))
                        .h(px(28.))
                        .gap_2()
                        .rounded_md()
                        .when(error, |x| x.bg(rgb(0xffeeee)).px_2().h(px(34.)))
                        .child(
                            icon(match role {
                                Role::Thinking => "brain",
                                Role::Error => "triangle-alert",
                                Role::Tool => "wrench",
                                _ => "info",
                            })
                            .size(px(14.))
                            .text_color(rgb(if error {
                                RED
                            } else {
                                MUTED
                            })),
                        )
                        .child(
                            small(label.clone())
                                .text_size(px(13.))
                                .flex_shrink_0()
                                .max_w(px(190.)),
                        )
                        .child(small(text).text_size(px(13.)).flex_1().min_w_0())
                        .when(expandable, |x| {
                            x.cursor_pointer()
                                .hover(|x| x.bg(rgb(PAPER)))
                                .child(icon("chevron-right").size(px(12.)).text_color(rgb(MUTED)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.expand(index, cx);
                                }))
                        }),
                )
            }
        };
        div()
            .id(("msg", index))
            .flex()
            .justify_center()
            .w_full()
            .px_5()
            .child(column)
            .into_any_element()
    }
}

pub fn changes(sheet: &Sheet) -> Div {
    row()
        .gap_1()
        .flex_shrink_0()
        .text_xs()
        .child(
            div()
                .text_color(rgb(0x1a7f37))
                .child(format!("+{}", sheet.added)),
        )
        .child(
            div()
                .text_color(rgb(RED))
                .child(format!("−{}", sheet.removed)),
        )
}

#[cfg(test)]
mod tests {
    use super::drawable;
    use gpui::HighlightStyle;
    #[test]
    fn a_wrong_style_does_not_stop_the_program() {
        let text = "中文 ok";
        let ranges = [
            (0, 3),
            (0, 3),
            (2, 6),
            (3, 6),
            (6, 5),
            (6, 6),
            (6, 7),
            (7, 99),
        ];
        let styles = ranges.map(|(start, end)| (start..end, HighlightStyle::default()));
        let left = drawable(text, styles).into_iter();
        let left: Vec<_> = left.map(|(range, _)| (range.start, range.end)).collect();
        assert_eq!(left, [(0, 3), (3, 6), (6, 7)]);
    }
    /// A row of the conversation has a limited size.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_card_lists_some_of_its_calls() {
        use crate::screens::{Stage, record};
        use serde_json::json;
        let (mut stage, _jobs) = Stage::alone();
        stage.call("run_code", json!({"code":"x"}), None);
        stage.act(|app, _, cx| app.reveal_call(&"c".into(), cx));
        let mut heights = Vec::new();
        for i in 0..super::CHILDREN + 2 {
            let child = json!({"parentCallId":"c","subCallId":format!("s{i}"),"name":"read",
                "arguments":{"file_path":"a"},"content":[]});
            stage.hear(record(900_002 + i as u64, "tool/ptc-dispatch", child));
            if i + 1 >= super::CHILDREN {
                stage.act(|app, _, _| app.list.scroll_to_end());
                assert_eq!(stage.shows("more-children"), i >= super::CHILDREN);
                heights.push(stage.size("call-body").height);
            }
        }
        assert!(heights[0] < heights[1]);
        assert_eq!(heights[1], heights[2]);
    }
    /// A card stays as it was while its next state is laid out, one at a time.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_slow_card_follows_later() {
        use super::Laid;
        use crate::{
            Desktop,
            screens::{Stage, nested, result},
        };
        let (mut stage, _jobs) = Stage::alone();
        let text = |app: &Desktop| {
            let lines = app.opened["c"].lines.get().map(|sheet| &sheet.lines);
            let lines = lines.into_iter().flatten().map(|line| line.text.as_ref());
            lines.collect::<Vec<_>>().join(" ")
        };
        stage.call("bash", serde_json::json!({"command":"ls"}), None);
        stage.poke(|app, _, cx| {
            app.reveal_call(&"c".into(), cx);
            assert_eq!(text(app), "ls", "a few lines are there at once");
        });
        stage.act(|app, _, _| app.list.scroll_to_end());
        stage.slow();
        stage.hear(result("done"));
        assert_eq!(stage.poke(|app, _, _| text(app)), "ls");
        stage.act(|_, _, _| ());
        assert_eq!(stage.poke(|app, _, _| text(app)), "ls 输出 done");
        // Another change does not start a second one beside it.
        let pending = |app: &mut Desktop| {
            app.opened.get_mut("c").unwrap().lines = Laid::default();
        };
        stage.poke(|app, _, _| pending(app));
        stage.tell(nested());
        assert_eq!(stage.act(|app, _, _| text(app)), "");
    }
}
