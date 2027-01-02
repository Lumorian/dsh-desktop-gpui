//! What Enter and the buttons for it are for. News can change that at any
//! time, and what comes before the next frame is still meant for what the user
//! sees.
use super::*;
use crate::slash::Meaning;
use std::time::Instant;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// The draft, by how often it was exchanged, the folder of a session that
    /// it would start, and its file with whether that is still being read.
    Draft(usize, String, Option<(uuid::Uuid, bool)>),
    /// The open menu, and the entry that is highlighted.
    Menu(Option<Meaning>),
    /// A question, its step, and whether its content can be read.
    Question(String, usize, bool),
    /// A request, and whether its content can be read.
    Approval(String, bool),
    /// None of them, because a dialog is in front of all.
    Dialog,
}

/// The target in the last frame that was drawn.
pub struct Aim {
    target: Option<Target>,
    /// That frame is on screen. Until then, Enter does nothing.
    pub seen: bool,
    /// Enter was only repeated, because it is held down. The user may have
    /// pressed it for something else.
    held: bool,
    /// The system marks a repeated key. X11 only leaves out the release.
    pub marked: bool,
    /// When Enter was pressed, if that was the last thing that happened.
    pub down: Option<Instant>,
}
/// No keyboard waits that long before it repeats a key.
const LONGEST: Duration = Duration::from_secs(2);

impl Default for Aim {
    fn default() -> Self {
        Self {
            target: None,
            seen: false,
            held: false,
            marked: !cfg!(target_os = "linux"),
            down: None,
        }
    }
}
impl Aim {
    /// Whether the user has pressed Enter for what is on screen.
    pub fn meant(&self) -> bool {
        self.seen && !self.held && self.target != Some(Target::Dialog)
    }
    /// Goes in front of everything that a key does.
    pub fn pressed(&mut self, key: &str) {
        let last = self.down.take();
        if key == "enter" {
            let again = last.is_some_and(|last| last.elapsed() < LONGEST);
            self.held = again && !self.marked;
            self.down = Some(Instant::now());
        }
    }
}

impl Desktop {
    /// The draft in the composer.
    pub fn draft_shown(&self) -> Target {
        let file = self.attachment.as_ref().map(|file| (file.id, file.reading));
        Target::Draft(self.switched, self.registry.selected.clone(), file)
    }
    /// Surrounds everything. What Enter does to an input comes back later than
    /// these, and a repeated one is known by then.
    pub fn watch_enter(&self, all: Div, cx: &Context<Self>) -> Div {
        all.capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, _| {
            this.aim.held |= event.is_held;
        }))
        .capture_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
            if event.keystroke.key == "enter" {
                this.aim.down = None;
            }
        }))
        .capture_any_mouse_down(cx.listener(|this, _, _, _| this.aim.down = None))
    }
    /// Part of every frame.
    pub fn take_aim(&mut self, target: Target, w: &mut Window, cx: &mut Context<Self>) {
        let target = Some(target);
        if self.aim.target != target {
            self.aim.target = target;
            self.aim.seen = false;
            // GPUI also draws in front of each key, and presents that with the
            // next tick. This runs when it does.
            cx.on_next_frame(w, |this, _, _| this.aim.seen = true);
        }
    }
}
