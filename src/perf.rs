//! Reproducible, offline scroll workload using the real GPUI list.
use super::*;
use std::time::Instant;
use timeline::Batch;
pub struct Bench {
    stream: bool,
    last: Instant,
    times: Vec<u128>,
    pub draws: usize,
}

/// Records of one turn: a question, a tool call and a formatted reply. They
/// take the same path as those of a real session.
fn turn(number: usize) -> Vec<Value> {
    let question = format!("第 {number} 轮 · 检查分页加载后，滚动位置能否保持稳定。");
    let reply = concat!(
        "已加载更早的消息。**当前视口**会保留在原先阅读的位置。\n",
        "新回复到达后，可以点击右上方的向下箭头回到 `最新消息`。\n\n",
        "```rust\nlet end = list.item_count(); // measured\n```\n"
    );
    let text = |text: &str| json!([{"type":"text","text":text}]);
    let call = format!("call-{number}");
    [
        ("turn/start", json!({})),
        ("user/message", json!({"source":{"kind":"user"},"content":text(&question)})),
        (
            "tool/call",
            json!({"callId":call,"name":"read","arguments":"{\"file_path\":\"/demo/src/timeline.rs\"}"}),
        ),
        (
            "tool/result",
            json!({"message":{"toolCallId":call,"content":text("Loaded 32 messages · 128 events")}}),
        ),
        (
            "assistant/message",
            json!({"message":{"id":format!("reply-{number}"),"content":text(reply)}}),
        ),
        ("turn/end", json!({"reason":{"kind":"completed"}})),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (kind, mut data))| {
        data["turn"] = json!(number);
        json!({"seq":number * 6 + i,"time":number * 6000 + i * 900,"type":kind,"data":data})
    })
    .collect()
}

pub fn setup(
    app: &mut Desktop,
    args: &[String],
    w: &mut Window,
    cx: &mut Context<Desktop>,
) -> bool {
    let mut args = args.iter();
    let mode = args.next().cloned().unwrap_or_default();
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
    for number in 1.. {
        if app.timeline.rows.len() >= count {
            break;
        }
        for record in turn(number) {
            app.timeline.commit(Batch::read(&record));
        }
    }
    app.list.reset(app.timeline.rows.len());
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
