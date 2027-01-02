//! Draw the real window without a display and save each screen. Needs a
//! running Harness, see tests/screens.py.
#![cfg(any(target_os = "macos", target_os = "linux"))]
use super::*;
use gpui::HeadlessAppContext;
use std::{path::PathBuf, time::Instant};

pub struct Stage {
    pub cx: HeadlessAppContext,
    pub window: AnyWindowHandle,
    pub app: Entity<Desktop>,
    out: PathBuf,
}
impl Stage {
    pub fn new(width: f32, height: f32) -> Self {
        Self::start(width, height, &[])
    }
    /// `args` are those of the command line. A demo needs no Harness.
    pub fn start(width: f32, height: f32, args: &[&str]) -> Self {
        #[cfg(target_os = "macos")]
        let text = Arc::new(gpui_platform_apple::AppleTextSystem::new());
        #[cfg(target_os = "linux")]
        let text = Arc::new(gpui_renderer_wgpu::CosmicTextSystem::new("Noto Sans"));
        let cx = HeadlessAppContext::with_platform(
            text,
            Arc::new(gpui_kit_assets::AllAssets),
            gpui_platform::current_headless_renderer,
        );
        Self::open_window(cx, width, height, args)
    }
    /// A connected window whose Harness is the test: requests arrive in the
    /// channel, and [`Self::tell`] answers. Needs neither fonts nor a GPU.
    pub fn alone() -> (Self, mpsc::Receiver<Job>) {
        Self::sized(1200., 860.)
    }
    pub fn sized(width: f32, height: f32) -> (Self, mpsc::Receiver<Job>) {
        // The real one cuts the text at the end of each style, and panics if
        // that is inside of a character.
        #[cfg(target_os = "macos")]
        let text = Arc::new(gpui_platform_apple::AppleTextSystem::new());
        #[cfg(not(target_os = "macos"))]
        let text = Arc::new(gpui::NoopTextSystem::new());
        let cx =
            HeadlessAppContext::with_platform(text, Arc::new(gpui_kit_assets::AllAssets), || {
                Ok(None)
            });
        let mut stage = Self::open_window(cx, width, height, &["--demo", "100"]);
        let (jobs, requests) = mpsc::channel();
        stage.act(|app, _, _| {
            app.demo = false;
            app.workspace_ready = true;
            app.client = "window".into();
            app.jobs = Some(jobs);
        });
        (stage, requests)
    }
    /// From now on, no frame gets what it waits for in time.
    pub fn slow(&self) {
        self.cx.background_executor.set_block_on_ticks(0..=0);
    }
    /// Deliver one message of the Harness.
    pub fn tell(&mut self, update: Update) {
        self.hear(update);
        self.cx.run_until_parked();
        self.draw();
    }
    /// The same, while nothing in the background goes on.
    pub fn hear(&mut self, update: Update) {
        self.poke(|app, w, cx| {
            if app.apply(update, w, cx) {
                app.flush_tail();
                cx.notify();
            }
        });
    }
    /// Deliver a call with the id `c`, and its output when it is done.
    pub fn call(&mut self, name: &str, args: serde_json::Value, output: Option<&str>) {
        let args = args.to_string();
        let data = serde_json::json!({"callId":"c","name":name,"arguments":args});
        self.tell(record(900_001, "tool/call", data));
        if let Some(text) = output {
            self.tell(result(text));
        }
    }
    fn open_window(mut cx: HeadlessAppContext, width: f32, height: f32, args: &[&str]) -> Self {
        let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
        // The Harness answers from real threads.
        cx.allow_parking();
        // Work that a frame waits for is always done in time.
        cx.background_executor.set_block_on_ticks(9999..=9999);
        let mut app = None;
        let window = cx
            .open_window(size(px(width), px(height)), |w, cx| {
                gpui_component::init(cx);
                shells::bind_keys(cx);
                Theme::change(ThemeMode::Light, None, cx);
                let desktop = cx.new(|cx| Desktop::new(Host::default(), None, &args, w, cx));
                app = Some(desktop.clone());
                cx.new(|cx| Root::new(desktop, w, cx))
            })
            .unwrap();
        let out = std::env::var_os("DSH_SCREENS").map_or("target/screens".into(), PathBuf::from);
        std::fs::create_dir_all(&out).unwrap();
        Self {
            cx,
            window: window.into(),
            app: app.unwrap(),
            out,
        }
    }
    pub fn pump(&mut self, millis: u64) {
        let end = Instant::now() + Duration::from_millis(millis);
        while Instant::now() < end {
            self.cx.run_until_parked();
            self.cx.advance_clock(Duration::from_millis(16));
            std::thread::sleep(Duration::from_millis(5));
        }
        self.cx.run_until_parked();
    }
    /// Wait for the Harness, with a limit that fails the test.
    pub fn until(&mut self, what: &str, check: impl Fn(&Desktop) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.cx.read_entity(&self.app, |app, _| check(app)) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            self.pump(20);
        }
    }
    /// Like [`Self::until`], for state outside of the main view.
    pub fn wait(&mut self, what: &str, check: impl Fn(&Desktop, &App) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !self.cx.read_entity(&self.app, |app, cx| check(app, cx)) {
            if Instant::now() > end {
                self.shot("timeout");
                let text = self
                    .cx
                    .read_entity(&self.app, |app, cx| app.shells.read(cx).screen_text());
                panic!("timed out waiting for {what}\n{text}");
            }
            // Layout decides the size of a terminal.
            self.draw();
            self.pump(20);
        }
    }
    pub fn act<R>(
        &mut self,
        f: impl FnOnce(&mut Desktop, &mut Window, &mut Context<Desktop>) -> R,
    ) -> R {
        let result = self.poke(f);
        self.cx.run_until_parked();
        result
    }
    /// The same, while nothing in the background goes on.
    pub fn poke<R>(
        &mut self,
        f: impl FnOnce(&mut Desktop, &mut Window, &mut Context<Desktop>) -> R,
    ) -> R {
        let app = self.app.clone();
        self.cx
            .update_window(self.window, |_, w, cx| {
                app.update(cx, |app, cx| f(app, w, cx))
            })
            .unwrap()
    }
    pub fn open(&mut self, title: &str) {
        self.until("the session list", |app| {
            app.sessions.iter().any(|v| v["title"] == title)
        });
        self.act(|app, w, cx| {
            let id = app.sessions.iter().find(|v| v["title"] == title).unwrap();
            let id = s(&id["sessionId"]).to_owned();
            app.select(id, w, cx);
        });
        self.until("the session", |app| {
            app.subscription == crate::Subscription::Ready
        });
        self.pump(200);
    }
    fn send(&mut self, event: PlatformInput) {
        self.cx
            .update_window(self.window, |_, w, cx| {
                w.dispatch_event(event, cx);
            })
            .unwrap();
        self.cx.run_until_parked();
    }
    /// Whether an element with this mark is drawn. Without its content, it
    /// takes no space.
    pub fn shows(&mut self, name: &str) -> bool {
        view::MARKS.with_borrow_mut(HashMap::clear);
        self.draw();
        let place = view::MARKS.with_borrow(|marks| marks.get(name).copied());
        place.is_some_and(|place| !place.is_empty())
    }
    pub fn size(&mut self, name: &str) -> Size<Pixels> {
        self.place(name).size
    }
    /// Where an element drawn with `mark()` is.
    pub fn place(&mut self, name: &str) -> Bounds<Pixels> {
        assert!(self.shows(name), "{name} is not on screen");
        view::MARKS.with_borrow(|marks| marks[name])
    }
    /// Fail unless each text can be read above this button.
    pub fn above(&mut self, button: &str, texts: &[&str]) {
        let button = self.place(button);
        for text in texts {
            let shown = self.place(&format!("text {text}"));
            let inside = shown.top() >= px(0.) && shown.bottom() <= button.top();
            assert!(inside && shown.size.height > px(0.), "{text}: {shown:?}");
        }
    }
    /// Click the middle of an element drawn with `mark()`.
    pub fn click(&mut self, name: &str) {
        view::MARKS.with_borrow_mut(HashMap::clear);
        self.draw();
        let bounds = view::MARKS
            .with_borrow(|marks| marks.get(name).copied())
            .unwrap_or_else(|| panic!("{name} is not on screen"));
        let view = self
            .cx
            .update_window(self.window, |_, w, _| w.viewport_size())
            .unwrap();
        let center = bounds.center();
        assert!(
            center.x < view.width && center.y < view.height,
            "{name} is outside of the window"
        );
        self.click_at(center);
    }
    pub fn click_at(&mut self, position: Point<Pixels>) {
        self.press_at(position);
        self.release_at(position);
    }
    pub fn press_at(&mut self, position: Point<Pixels>) {
        self.send(PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        }));
        self.draw();
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            position,
            click_count: 1,
            ..Default::default()
        }));
    }
    pub fn release_at(&mut self, position: Point<Pixels>) {
        self.send(PlatformInput::MouseUp(MouseUpEvent {
            position,
            click_count: 1,
            ..Default::default()
        }));
        self.draw();
    }
    /// Turn the wheel until the end of an element drawn with `mark()`.
    pub fn scroll(&mut self, name: &str) {
        let position = self.place(name).center();
        self.send(PlatformInput::Scroll(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-1e6))),
            ..Default::default()
        }));
        self.draw();
    }
    /// A click that comes right behind some news, before those are drawn.
    pub fn early_click_at(
        &mut self,
        position: Point<Pixels>,
        news: impl FnOnce(&mut Desktop, &mut Window, &mut Context<Desktop>),
    ) {
        let down = MouseDownEvent {
            position,
            click_count: 1,
            ..Default::default()
        };
        let up = MouseUpEvent {
            position,
            click_count: 1,
            ..Default::default()
        };
        self.early(
            [PlatformInput::MouseDown(down), PlatformInput::MouseUp(up)],
            news,
        );
    }
    /// The same for any input.
    pub fn early<const N: usize>(
        &mut self,
        input: [PlatformInput; N],
        news: impl FnOnce(&mut Desktop, &mut Window, &mut Context<Desktop>),
    ) {
        let app = self.app.clone();
        self.cx
            .update_window(self.window, |_, w, cx| {
                app.update(cx, |app, cx| news(app, w, cx));
                for event in input {
                    w.dispatch_event(event, cx);
                }
            })
            .unwrap();
        self.cx.run_until_parked();
    }
    /// The second half of a double click that began on another button.
    pub fn click_again(&mut self, name: &str) {
        let position = self.place(name).center();
        self.click_again_at(position);
    }
    pub fn click_again_at(&mut self, position: Point<Pixels>) {
        self.send(PlatformInput::MouseDown(MouseDownEvent {
            position,
            click_count: 2,
            ..Default::default()
        }));
        self.send(PlatformInput::MouseUp(MouseUpEvent {
            position,
            click_count: 2,
            ..Default::default()
        }));
        self.draw();
    }
    pub fn key(&mut self, key: &'static str) {
        self.draw();
        self.early_key(key);
    }
    /// The same, before the next frame is on screen.
    pub fn early_key(&mut self, key: &'static str) {
        self.key_down(key, false);
        self.key_up(key);
    }
    /// A key that stays down is pressed again and again.
    pub fn key_down(&mut self, key: &'static str, is_held: bool) {
        self.send(PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke::parse(key).unwrap(),
            is_held,
            prefer_character_input: false,
        }));
    }
    pub fn key_up(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        self.send(PlatformInput::KeyUp(KeyUpEvent { keystroke }));
    }
    pub fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.draw();
            let key = Keystroke {
                key: c.to_string(),
                key_char: Some(c.to_string()),
                ..Default::default()
            };
            self.cx
                .update_window(self.window, |_, w, cx| w.dispatch_keystroke(key, cx))
                .unwrap();
        }
        self.cx.run_until_parked();
    }
    pub fn shot(&mut self, name: &str) {
        // Images and prepared output arrive after the first frame.
        for _ in 0..4 {
            self.draw();
            self.pump(40);
        }
        self.draw();
        let image = self.cx.capture_screenshot(self.window).unwrap();
        image.save(self.out.join(format!("{name}.png"))).unwrap();
    }
    /// The next frame, which is on screen after that.
    pub fn draw(&mut self) {
        self.cx
            .update_window(self.window, |_, w, cx| {
                w.refresh();
                w.draw(cx).clear(cx);
                // There is no display to do that.
                w.simulate_next_frame(cx);
            })
            .unwrap();
    }
}

/// One record of the open session.
pub fn record(seq: u64, kind: &str, data: serde_json::Value) -> Update {
    let event = serde_json::json!({"seq":seq,"time":seq,"type":kind,"data":data});
    let batch = crate::timeline::Batch::read(&event);
    Update::Event(0, seq, kind.into(), batch, serde_json::Value::Null)
}
/// The same request, for a session that is open. It says up to where the
/// history has to be read.
pub fn placed(request: Update, position: u64) -> Update {
    let Update::Interaction(mut v) = request else {
        unreachable!()
    };
    v["position"] = serde_json::json!(position);
    Update::Interaction(v)
}
/// A call that `c` makes, which changes `c` as well.
pub fn nested() -> Update {
    let child = serde_json::json!({"parentCallId":"c","subCallId":"d","name":"read","content":[]});
    record(900_003, "tool/ptc-dispatch", child)
}
/// The output of the call `c`.
pub fn result(text: &str) -> Update {
    let content = serde_json::json!([{"type":"text","text":text}]);
    let message = serde_json::json!({"message":{"toolCallId":"c","content":content}});
    record(900_002, "tool/result", message)
}

mod tests {
    use super::Stage;
    use crate::timeline::Content;
    use std::path::PathBuf;

    /// Where tests/screens.py keeps the files of the demo.
    fn folder() -> PathBuf {
        std::env::var_os("DSH_TEST_FOLDER").unwrap().into()
    }

    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn render_screens() {
        let mut stage = Stage::new(1200., 800.);
        stage.until("the connection", |app| !app.client.is_empty());
        stage.open("修复滚动并补充测试");
        stage.shot("chat");
        let ids = stage.act(|app, _, _| {
            app.toggle_turn(1);
            app.timeline
                .rows
                .iter()
                .filter_map(|row| match &row.content {
                    Content::Call(id) => Some(id.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        stage.shot("steps");
        for id in &ids[..5] {
            stage.act(|app, _, cx| app.toggle_call(id, cx));
        }
        stage.act(|app, _, _| app.list.scroll_to_reveal_item(0));
        stage.shot("cards");
        stage.act(|app, w, cx| app.show_in_trace(&ids[3], w, cx));
        stage.shot("trace");
        stage.open("Markdown 与代码高亮");
        stage.shot("markdown");
        stage.open("看图");
        stage.act(|app, _, _| app.toggle_turn(1));
        let id = std::sync::Arc::from("i1");
        stage.act(|app, _, cx| app.toggle_call(&id, cx));
        stage.pump(400);
        stage.shot("picture");
        stage.act(|app, w, cx| app.show_picture(&id, 0, w, cx));
        stage.shot("viewer");
        stage.key("escape");
    }

    /// The work for one frame in a long session, without waiting for a
    /// display. Compare builds on the same idle machine, in release mode.
    #[test]
    #[ignore = "measures time, needs no Harness"]
    fn frame_costs() {
        use crate::harness::Update;
        use gpui::{FollowMode, px};
        use serde_json::json;
        for rows in [1000, 100_000] {
            let mut stage = Stage::start(1200., 800., &["--demo", &rows.to_string()]);
            stage.pump(100);
            for mode in ["scroll", "stream", "code", "trace"] {
                let mut times = Vec::new();
                if mode == "code" {
                    // A reply that is one long file so far.
                    let line = "let value = compute(index, \"文本\"); // 计算下一项\n";
                    let text = format!("\n\n```rust\n{}", line.repeat(1000));
                    let chunk = json!({"type":"text-delta","text":text});
                    stage.act(|app, w, cx| {
                        let frame = json!({"type":"chunk","chunk":chunk});
                        app.apply(Update::Delta(app.epoch, frame), w, cx);
                        app.flush_tail();
                    });
                }
                for frame in 0..260 {
                    let start = std::time::Instant::now();
                    stage.act(|app, w, cx| {
                        if mode == "scroll" {
                            let distance = if frame % 80 < 40 { -115. } else { 95. };
                            app.list.scroll_by(px(distance));
                        } else if mode == "trace" {
                            app.panel = crate::Panel::Trace;
                        } else {
                            app.list.set_follow_mode(FollowMode::Tail);
                            for i in 0..32 {
                                let text = if mode == "code" && i == 31 {
                                    "\n"
                                } else {
                                    "流式更新 "
                                };
                                let chunk = json!({"type":"text-delta","text":text});
                                let delta =
                                    Update::Delta(app.epoch, json!({"type":"chunk","chunk":chunk}));
                                app.apply(delta, w, cx);
                            }
                            app.flush_tail();
                        }
                    });
                    stage.draw();
                    times.push(start.elapsed().as_micros());
                }
                let times = &mut times[20..];
                times.sort_unstable();
                let at = |percent: usize| times[(percent * times.len()).div_ceil(100) - 1];
                println!(
                    "{mode} rows={rows} p50_us={} p95_us={} p99_us={}",
                    at(50),
                    at(95),
                    at(99)
                );
            }
        }
    }

    /// Change shared settings, with a second client in the way.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_settings() {
        use crate::{Panel, harness::Api};
        use serde_json::json;
        let mut stage = Stage::new(1200., 860.);
        stage.until("the connection", |app| !app.client.is_empty());
        let other = Api::login(&std::env::var("DSH_WEB_URL").unwrap(), "none").unwrap();
        let ns = "bash-sandbox";
        let user = |key: &str| {
            let all = other.rpc("settings/describe", json!({})).unwrap();
            let all = all["namespaces"].as_array().unwrap().clone();
            all.iter().find(|view| view["ns"] == ns).unwrap()["user"][key].clone()
        };
        let unset = json!([{"op":"unset","path":["timeoutMs"]},{"op":"unset","path":["graceMs"]}]);
        let clean = json!({"ns":ns,"ops":unset});
        let _ = other.rpc("settings/mutate", clean.clone());

        stage.act(|app, _, cx| app.panel(Panel::Settings, cx));
        stage.until("the settings", |app| {
            !app.settings.is_empty() && !app.plugins.is_empty()
        });
        stage.shot("settings");
        stage.act(|app, w, cx| app.open_form(ns, w, cx));
        stage.shot("form");
        let retype = |stage: &mut Stage, text: &str| {
            stage.click("field-timeoutMs");
            stage.key(if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            });
            stage.write(text);
        };
        retype(&mut stage, "abc");
        stage.click("save-form");
        stage.pump(200);
        assert!(user("timeoutMs").is_null(), "an invalid value was saved");
        stage.shot("form-invalid");
        retype(&mut stage, "90000");
        // The other client saves first. This edit must not overwrite it, and
        // where both changed the same, its value is shown.
        let ops = json!([
            {"op":"set","path":["graceMs"],"value":4000},
            {"op":"set","path":["timeoutMs"],"value":70000}
        ]);
        let mut request = json!({"ns":ns,"ops":ops});
        request["expectedRevision"] = stage.act(|app, _, _| {
            app.settings.iter().find(|view| view["ns"] == ns).unwrap()["revision"].clone()
        });
        other.rpc("settings/mutate", request).unwrap();
        stage.pump(300);
        stage.click("save-form");
        stage.until("the conflict", |app| {
            app.form.as_ref().unwrap().message.contains("别处修改过")
        });
        assert_eq!(user("timeoutMs"), 70000, "a stale edit was saved");
        stage.pump(300);
        assert!(stage.shows("text 别处改为 70000"));
        stage.shot("form-conflict");
        stage.click("save-form");
        stage.until("the save", |app| {
            app.form.as_ref().unwrap().message == "已保存"
        });
        assert_eq!(
            (user("timeoutMs"), user("graceMs")),
            (json!(90000), json!(4000))
        );
        stage.shot("form-saved");
        other.rpc("settings/mutate", clean).unwrap();
    }

    /// Enable a package, then install, use and remove one from a folder.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_plugins() {
        use crate::{Panel, timeline::s};
        let folder = folder().join("plugin").to_str().unwrap().to_owned();
        let mut stage = Stage::new(1200., 860.);
        stage.until("the connection", |app| !app.client.is_empty());
        stage.act(|app, _, cx| app.panel(Panel::Plugins, cx));
        stage.until("the plugins", |app| {
            app.bundles.loaded && !app.settings.is_empty()
        });
        stage.shot("plugins");
        let enabled = |app: &crate::Desktop, name: &str| {
            app.bundles
                .items
                .iter()
                .any(|item| item["name"] == name && item["enabled"] == true)
        };
        let timeline = "@deepseek-ai/dsh-timeline";
        let find = |stage: &mut Stage, text: &str| {
            stage.act(|app, w, cx| app.bundles.query.update(cx, |input, cx| input.focus(w, cx)));
            stage.key(if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            });
            stage.write(text);
        };
        find(&mut stage, "dsh-timeline");
        for on in [true, false] {
            stage.click("switch-@deepseek-ai/dsh-timeline");
            stage.shot("plugin-confirm");
            assert_eq!(stage.act(|app, _, _| enabled(app, timeline)), !on);
            stage.click("confirm-bundle");
            stage.until("the switch", |app| {
                enabled(app, timeline) == on && !app.bundles.is_busy()
            });
        }
        stage.click("add-bundle");
        stage.write(&folder);
        stage.click("inspect-spec");
        stage.until("the inspection", |app| !app.bundles.is_busy());
        stage.shot("plugin-inspected");
        stage.click("install-bundle");
        stage.until("the installation", |app| {
            enabled(app, "dsh-plugin-demo") && !app.bundles.is_busy()
        });
        find(&mut stage, "demo");
        stage.shot("plugin-installed");
        stage.click("bundle-dsh-plugin-demo");
        stage.pump(500);
        stage.shot("plugin-page");
        let page = stage.act(|app, _, _| {
            let bundle = app
                .bundles
                .items
                .iter()
                .find(|v| v["name"] == "dsh-plugin-demo");
            s(&bundle.unwrap()["version"]).to_owned()
        });
        assert_eq!(page, "1.2.3");
        stage.click("remove-bundle");
        stage.click("confirm-bundle");
        stage.until("the removal", |app| {
            !app.bundles
                .items
                .iter()
                .any(|v| v["name"] == "dsh-plugin-demo")
        });
        stage.shot("plugin-removed");
    }

    /// Run commands of the Harness and of this window, and send an image.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_commands() {
        use crate::pictures::Attached;
        let mut stage = Stage::new(1100., 800.);
        stage.until("the connection", |app| !app.client.is_empty());
        stage.open("Markdown 与代码高亮");
        let draft =
            |stage: &mut Stage| stage.act(|app, _, cx| app.composer.read(cx).value().to_string());
        let before = stage.act(|app, w, cx| {
            app.composer.update(cx, |input, cx| input.focus(w, cx));
            app.timeline.rows.len()
        });
        stage.write("/");
        stage.pump(500);
        stage.shot("slash");
        // Escape closes the menu and keeps the text.
        stage.key("escape");
        assert_eq!(draft(&mut stage), "/");
        stage.key("backspace");
        stage.write("/pl");
        stage.key("enter");
        assert_eq!(draft(&mut stage), "/plan ", "picking a name sent it");
        stage.write("off");
        stage.key("enter");
        stage.until("the command", |app| {
            !app.blocked() && app.timeline.rows.len() > before
        });
        assert_eq!(draft(&mut stage), "");
        assert!(
            !stage.act(|app, _, _| app.planning || app.running),
            "a command reached the model"
        );
        // One that is refused can be corrected, and says why.
        let refused = "/goal edit 先修终端";
        stage.act(|app, w, cx| {
            app.composer
                .update(cx, |input, cx| input.set_value(refused, w, cx));
            app.send(w, cx);
        });
        stage.until("the refusal", |app| {
            !app.blocked() && app.error.contains("No goal")
        });
        assert_eq!(draft(&mut stage), refused);
        stage.shot("slash-refused");
        // An alias and a wide space, without the menu. Its file is uploaded
        // first, and then the name is looked up again.
        let notes = folder().join("notes.txt");
        std::fs::write(&notes, "先看这里").unwrap();
        stage.act(|app, w, cx| {
            app.add_file(Attached::read(notes), w, cx);
            app.composer.update(cx, |input, cx| {
                input.set_value("/计划\u{3000}先看代码", w, cx)
            });
            app.send(w, cx);
        });
        stage.until("plan mode", |app| {
            app.planning && !app.running && !app.blocked()
        });
        assert_eq!(draft(&mut stage), "");
        assert!(stage.act(|app, _, _| app.attachment.is_none()));
        stage.shot("slash-plan");
        stage.click("plan-mode");
        stage.until("the end of plan mode", |app| !app.planning);

        let archive = folder().join("log.zip");
        stage.act(|app, _, cx| {
            let (session, line) = (app.session.clone(), Default::default());
            let place = crate::place::Place::choose(archive.clone());
            app.archive_chosen(session, line, place.map(Some), cx);
        });
        stage.until("the archive", |app| {
            app.slash.saved.contains_key(&app.session)
        });
        assert!(std::fs::read(&archive).unwrap().starts_with(b"PK"));

        let picture = folder().join("demo/chart.png");
        stage.act(|app, w, cx| {
            app.attachment = Some(Attached::read(picture));
            app.composer
                .update(cx, |input, cx| input.set_value("回显这张图", w, cx));
        });
        stage.shot("attached");
        stage.click("attached-image");
        stage.shot("attached-viewer");
        stage.key("escape");
        assert!(stage.act(|app, _, _| app.pictures.viewer.is_none()));
        stage.act(|app, w, cx| app.send(w, cx));
        // The scripted model answers with the number of images it was given.
        stage.until("the reply", |app| {
            !app.running
                && app
                    .timeline
                    .rows
                    .iter()
                    .any(|row| row.body.contains("收到 1 张图片"))
        });
        assert!(stage.act(|app, _, _| {
            let sent = |row: &crate::timeline::Row| matches!(row.content, Content::Pictures(_));
            app.timeline.rows.iter().any(sent) && app.attachment.is_none()
        }));
        stage.shot("attached-sent");
    }

    /// Accept one card, put another aside, and switch off what offers them.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_cards() {
        use crate::{Desktop, harness::Api};
        use serde_json::json;
        let mut stage = Stage::new(1100., 800.);
        stage.until("the connection", |app| !app.client.is_empty());
        let other = Api::login(&std::env::var("DSH_WEB_URL").unwrap(), "none").unwrap();
        let name = "@deepseek-ai/dsh-timeline";
        let enabled = || {
            let list = other.rpc("pluginManager/listBundles", json!({})).unwrap();
            let list = list.as_array().unwrap().clone();
            list.iter()
                .any(|item| item["name"] == name && item["enabled"] == true)
        };
        assert!(!enabled());
        stage.open("推荐插件");
        stage.pump(600);
        stage.shot("card-plugin");
        stage.click("card-enable");
        let settled = |app: &Desktop, phase: &str| app.cards.phases().any(|now| now == phase);
        stage.until("the plugin", |app| settled(app, "enabled"));
        assert!(enabled());
        stage.shot("card-enabled");
        let off = json!({"name":name,"enabled":false});
        other.rpc("pluginManager/setBundleEnabled", off).unwrap();

        stage.open("创建页面");
        stage.click("place-custom");
        stage.click("card-create");
        stage.shot("card-page");
        assert!(
            stage.act(|app, _, _| app.cards.phases().next().is_none()),
            "a page needs a place"
        );
        stage.click("place-sidebar-right");
        stage.click("card-create");
        stage.until("the creation", |app| app.cards.phases().next().is_some());
        // The scripted model builds nothing, so the card offers a new try.
        stage.until("its end", |app| settled(app, "failed"));
        stage.shot("card-failed");
        stage.click("card-dismiss");
        stage.until("the dismissal", |app| settled(app, "dismissed"));
        stage.shot("card-dismissed");
        // The Harness does not tell that a plugin took its state away.
        for on in [false, true] {
            let switch = json!({"id":"include:action-cards","enabled":on});
            other.rpc("pluginManager/setPluginEnabled", switch).unwrap();
            stage.until("the cards", |app| settled(app, "dismissed") == on);
        }
    }

    /// Ask for a change of a plan, then approve it.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_plan() {
        let mut stage = Stage::new(1100., 800.);
        stage.until("the connection", |app| !app.client.is_empty());
        stage.open("制定计划");
        stage.until("the plan", |app| app.waiting_for(&app.session).is_some());
        assert!(stage.act(|app, _, _| app.planning));
        stage.shot("plan");
        stage.click("approve-plan");
        stage.until("the work", |app| {
            app.waiting_for(&app.session).is_none() && !app.running
        });
        assert!(
            !stage.act(|app, _, _| app.planning),
            "an approved plan ends plan mode"
        );
        stage.shot("plan-approved");
    }

    /// Use a real shell of the Harness.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_terminal() {
        let mut stage = Stage::new(1280., 800.);
        stage.until("the connection", |app| !app.client.is_empty());
        stage.open("看图");
        stage.click("terminal");
        let ready = |stage: &mut Stage| {
            stage.wait("the shell", |app, cx| app.shells.read(cx).ready());
            stage.shot("terminal-start");
        };
        ready(&mut stage);
        let shows = |stage: &mut Stage, text: &str| {
            stage.wait(text, |app, cx| {
                app.shells.read(cx).screen_text().contains(text)
            });
        };
        let paste = if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-shift-v"
        };
        stage.write("echo 中文 $((6*7)); stty size; printf '\\033[32mgreen\\033[0m\\n'");
        stage.key("enter");
        shows(&mut stage, "中文 42");
        shows(&mut stage, "\ngreen");
        // The program sees the size that is drawn. The window has room for
        // more rows than the Harness of this test allows.
        let (text, columns) = stage.act(|app, _, cx| {
            let shells = app.shells.read(cx);
            (shells.screen_text(), shells.columns())
        });
        assert!(columns > 40 && columns != 80, "{columns}");
        assert!(
            text.contains(&format!("\n20 {columns}\n")),
            "{columns}: {text}"
        );
        // Ctrl+C interrupts, and Tab completes instead of moving the focus.
        stage.write("sleep 60");
        stage.key("enter");
        stage.pump(300);
        stage.key("ctrl-c");
        stage.write("echo after-$?");
        stage.key("enter");
        shows(&mut stage, "\nafter-130");
        stage.write("cat util.p");
        stage.key("tab");
        shows(&mut stage, "cat util.py");
        stage.key("enter");
        shows(&mut stage, "import json");
        stage.shot("terminal");
        // More output than any screen shows must neither block the window nor
        // leave a stale screen behind.
        stage.write("seq 1 5000; echo end-$?");
        stage.key("enter");
        shows(&mut stage, "\n5000\nend-0");
        // It also takes little at once, see tests/screens.py. A long text
        // still arrives as it was copied.
        let text = "中文 \"q\" \\ $(x) \u{1b}[31m\t🦀\n".repeat(500);
        let pasted = folder().join("demo/pasted");
        let command = format!("stty raw -echo; echo ready; head -c {}", text.len());
        stage.write(&(command + " > pasted; stty sane; echo got-$?"));
        stage.key("enter");
        shows(&mut stage, "\nready");
        let item = gpui::ClipboardItem::new_string(text.clone());
        stage.act(|_, _, cx| cx.write_to_clipboard(item));
        stage.key(paste);
        shows(&mut stage, "got-0");
        let received = std::fs::read_to_string(pasted).unwrap();
        assert!(received == text.replace('\n', "\r"), "{received}");
        // The process outlives the panel.
        stage.click("terminal");
        assert_eq!(stage.act(|app, _, cx| app.shells.read(cx).count()), 0);
        stage.click("terminal");
        ready(&mut stage);
        shows(&mut stage, "\nend-0");
        stage.click("new-terminal");
        stage.wait("a second shell", |app, cx| {
            app.shells.read(cx).count() == 2 && app.shells.read(cx).ready()
        });
        // Nobody has to wait for a long paste. It goes on while another
        // terminal is visible, or none.
        let text = text.repeat(4);
        let tabs = stage.act(|app, _, cx| app.shells.read(cx).all());
        for away in [tabs[0].as_str(), "terminal"] {
            let name = format!("pasted-{}", away.len());
            let command = format!("stty raw -echo; echo {name}-$?; head -c {}", text.len());
            stage.write(&format!("{command} > {name}; stty sane; echo {name}+$?"));
            stage.key("enter");
            shows(&mut stage, &format!("{name}-0"));
            let item = gpui::ClipboardItem::new_string(text.clone());
            stage.act(|_, _, cx| cx.write_to_clipboard(item));
            stage.key(paste);
            stage.click(away);
            let pasted = folder().join("demo").join(&name);
            let size = || std::fs::metadata(&pasted).map_or(0, |file| file.len());
            let early = size();
            stage.wait("the rest", |_, _| size() == text.len() as u64);
            let received = std::fs::read_to_string(&pasted).unwrap();
            assert!(received == text.replace('\n', "\r"), "{name}");
            assert!(early < text.len() as u64, "there was nothing to wait for");
            stage.click(if away == "terminal" { away } else { &tabs[1] });
            shows(&mut stage, &format!("{name}+0"));
        }
        stage.write("exit 3");
        stage.key("enter");
        stage.pump(600);
        stage.shot("terminal-exit");
        stage.act(|app, _, cx| app.shells.update(cx, |shells, cx| shells.close_all(cx)));
        stage.wait("both to close", |app, cx| app.shells.read(cx).count() == 0);
    }

    /// Answer with real clicks and check what the session received.
    #[test]
    #[ignore = "run via tests/screens.py with an isolated home"]
    fn live_decisions() {
        let mut stage = Stage::new(1100., 800.);
        stage.until("the connection", |app| !app.client.is_empty());
        stage.open("回答问题");
        stage.until("the question", |app| {
            app.waiting_for(&app.session).is_some()
        });
        stage.shot("question");
        stage.click("choice-1");
        stage.click("choice-0");
        stage.click("choice-2");
        stage.shot("question-multiple");
        stage.click("submit-answer");
        stage.act(|app, w, cx| app.ask_input.update(cx, |input, cx| input.focus(w, cx)));
        stage.write("先看 Linux");
        stage.shot("question-text");
        stage.click("submit-answer");
        stage.until("the answer", |app| {
            app.waiting_for(&app.session).is_none() && !app.running
        });
        let output = stage.act(|app, _, _| {
            let call = app.timeline.calls.get("q1").unwrap();
            assert_eq!(call.status, crate::calls::Status::Done);
            call.output.to_string()
        });
        let answer: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(
            answer["answers"],
            serde_json::json!([
                {"id":"target","selected":["macOS"]},
                {"id":"scope","selected":["终端","图片"]},
                {"id":"note","selected":[],"custom":"先看 Linux"},
            ])
        );
        stage.open("越权命令");
        stage.until("the approval", |app| {
            app.approvals
                .items
                .iter()
                .any(|v| v["agentId"] == app.session)
        });
        // The history has the same question, and with it the call.
        stage.until("the call", |app| app.desk.request.is_some());
        assert!(stage.shows("approval-lines") && !stage.shows("unread-call"));
        stage.shot("approval");
        // Typing must never approve, only the selected card reacts to Enter.
        stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
        stage.key("enter");
        stage.pump(300);
        assert!(stage.act(|app, _, _| app.waiting_for(&app.session).is_some()));
        stage.click("deny");
        stage.until("the refusal", |app| {
            !app.running && app.timeline.calls.get("e1").unwrap().decision == "rejected"
        });
        stage.shot("rejected");
    }
}
