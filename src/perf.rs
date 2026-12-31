//! Reproducible, offline scroll workload using the real GPUI list.
use super::*;
use std::time::Instant;
use timeline::{Role, Row};
pub struct Bench {
    stream: bool,
    last: Instant,
    times: Vec<u128>,
    pub draws: usize,
}

pub fn setup(app: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>) -> bool {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    if !matches!(mode.as_str(), "--demo" | "--bench" | "--bench-stream") {
        return false;
    }
    let count = args
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(10000)
        .clamp(100, 500000);
    app.demo = true;
    app.subscription = Subscription::Ready;

    app.session = "test".into();
    app.model = "local / offline".into();
    app.sessions
        .push(json!({"sessionId":"test","title":"长会话滚动测试","cwd":"/demo/workspace"}));
    app.selected_row = Some(0);
    app.filter(cx);
    for i in 0..count {
        let (role, label, body) = match i % 4 {
            0 => (
                Role::User,
                "你",
                format!(
                    "第 {} 轮 · 检查分页加载后，滚动位置能否保持稳定。",
                    i / 4 + 1
                ),
            ),
            1 => (Role::Tool, "调用  /  read_file", "src/timeline.rs".into()),
            2 => (
                Role::Tool,
                "工具结果",
                "Loaded 32 messages · 128 events".into(),
            ),
            _ => (
                Role::Assistant,
                "DeepSeek",
                concat!(
                    "已加载更早的消息。当前视口会保留在原先阅读的位置。\n",
                    "新回复到达后，可以点击右上方的向下箭头回到最新消息。"
                )
                .into(),
            ),
        };
        app.timeline.rows.push_back(Row {
            role,
            label: label.into(),
            body,
            detail: None,
        });
    }
    app.list.reset(count);
    app.list.scroll_to_end();
    if mode != "--demo" {
        let stream = mode == "--bench-stream";
        if stream {
            app.list.set_follow_mode(FollowMode::Tail);
        }
        app.bench = Some(Bench {
            stream,
            last: Instant::now(),
            times: vec![],
            draws: 0,
        });
        tick(w, cx);
    }
    true
}

fn tick(w: &mut Window, cx: &mut Context<Desktop>) {
    let view = cx.weak_entity();
    w.on_next_frame(move |w, cx| {
        let _ = view.update(cx, |app, cx| {
            let bench = app.bench.as_mut().unwrap();
            bench.times.push(bench.last.elapsed().as_micros());
            bench.last = Instant::now();
            let n = bench.times.len();
            if n >= 200 {
                let times = &mut bench.times[20..];
                times.sort_unstable();
                let percentile = |p: usize| times[(p * times.len()).div_ceil(100) - 1];
                let mode = if bench.stream { "stream" } else { "scroll" };
                println!(
                    "mode={mode} rows={} frames={n} rendered_items={} p50_us={} p95_us={} p99_us={} top_index={}",
                    app.list.item_count(),
                    bench.draws,
                    percentile(50),
                    percentile(95),
                    percentile(99),
                    app.list.logical_scroll_top().item_ix
                );
                cx.quit();
                return;
            }
            if bench.stream {
                // Same delta application and layout batching as a live response.
                for _ in 0..32 {
                    let chunk = json!({"type":"text-delta","text":"流式更新 "});
                    let frame = json!({"type":"chunk","chunk":chunk});
                    app.apply(Update::Delta(app.epoch,frame), w, cx);
                }
                app.flush_tail();
            } else {
                let distance = if n % 80 < 40 { -115. } else { 95. };
                app.list.scroll_by(px(distance));
            }
            cx.notify();
            tick(w, cx);
        });
    });
}
