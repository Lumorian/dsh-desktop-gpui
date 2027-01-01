//! What Enter and the buttons for it are for. News can change that at any
//! time, and what comes before the next frame is still meant for what the user
//! sees.
use super::*;
use crate::slash::Meaning;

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
}

/// The target in the last frame that was drawn.
#[derive(Default)]
pub struct Aim {
    target: Option<Target>,
    /// That frame is on screen. Until then, Enter does nothing.
    pub seen: bool,
}

impl Desktop {
    /// The draft in the composer.
    pub fn draft_shown(&self) -> Target {
        let file = self.attachment.as_ref().map(|file| (file.id, file.reading));
        Target::Draft(self.switched, self.registry.selected.clone(), file)
    }
    /// Part of every frame.
    pub fn take_aim(&mut self, target: Target, w: &mut Window, cx: &mut Context<Self>) {
        let target = Some(target);
        if self.aim.target != target {
            self.aim = Aim {
                target,
                seen: false,
            };
            // GPUI also draws in front of each key, and presents that with the
            // next tick. This runs when it does.
            cx.on_next_frame(w, |this, _, _| this.aim.seen = true);
        }
    }
}
