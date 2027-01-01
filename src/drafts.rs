//! In-memory drafts. The editor holds the active draft. For an inactive
//! session the front entry is the editor to restore, ahead of any retries.
use crate::pictures::Attached;
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Default, PartialEq)]
pub struct Draft {
    pub text: String,
    pub file: Option<Attached>,
    /// Why it was not sent, or that its outcome is unknown.
    pub note: String,
    /// Whether it was sent as a command or as a message. Sent again, it does
    /// not turn into the other one.
    pub command: Option<bool>,
}

impl Draft {
    pub fn empty(&self) -> bool {
        self.text.trim().is_empty() && self.file.is_none()
    }
    /// Take over what is known about an earlier draft, as far as it holds for
    /// this one. A command is one by its text. The reason is for the same file
    /// as well, which can be chosen again.
    pub fn recall(&mut self, earlier: &Self) {
        if self.text != earlier.text {
            return;
        }
        self.command = earlier.command;
        let file = self.file.as_ref().map(Attached::version);
        if file == earlier.file.as_ref().map(Attached::version) {
            self.note = earlier.note.clone();
        }
    }
    /// Whether something is known about it, because it was here before.
    fn known(&self) -> bool {
        !self.note.is_empty() || self.command.is_some()
    }
    /// Whether nothing is lost when only the other one stays.
    fn copy_of(&self, other: &Self) -> bool {
        let unsent = Self {
            note: String::new(),
            command: None,
            ..other.clone()
        };
        *self == *other || *self == unsent
    }
    /// One line for the button that brings it back.
    pub fn hint(&self) -> String {
        let note = self.note.lines().next();
        let note = note.unwrap_or("还有未发送的草稿，切换会保留当前内容");
        note.chars().take(200).collect()
    }
    /// Give back what was sent from here. The next text may be here by now,
    /// and stays. What was sent is then returned, to be kept beside it.
    pub fn give_back(&mut self, sent: Self) -> Option<Self> {
        if self.copy_of(&sent) {
            *self = sent;
            return None;
        }
        if self.file == sent.file {
            // The file belongs to what was sent, not to the next text.
            self.file = None;
        }
        Some(sent)
    }
    /// What was sent from here is done, and leaves. By now, the next text may
    /// be here, or another file. If something is known about the text, it is
    /// from an earlier try that came back, and stays.
    pub fn take_out(&mut self, sent: &Self) -> Option<Attached> {
        if self.known() {
            return None;
        }
        if self.text == sent.text {
            self.text.clear();
        }
        self.file.take_if(|file| sent.file.as_ref() == Some(file))
    }
}

#[derive(Default)]
pub struct Drafts(HashMap<String, VecDeque<Draft>>);

impl Drafts {
    pub fn save(&mut self, session: &str, draft: Draft) {
        self.0
            .entry(session.to_owned())
            .or_default()
            .push_front(draft);
    }

    pub fn restore(&mut self, session: &str) -> Draft {
        self.0
            .get_mut(session)
            .and_then(VecDeque::pop_front)
            .unwrap_or_default()
    }

    pub fn next(&self, session: &str) -> Option<&Draft> {
        self.0.get(session)?.front()
    }

    pub fn switch(&mut self, session: &str, current: Draft) -> Option<Draft> {
        let drafts = self.0.get_mut(session)?;
        let next = drafts.pop_front()?;
        if !current.empty() && !current.copy_of(&next) {
            drafts.push_back(current);
        }
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(text: &str) -> Draft {
        Draft {
            text: text.into(),
            ..Draft::default()
        }
    }

    #[test]
    fn switching_preserves_edits_across_multiple_failures() {
        let mut drafts = Drafts::default();
        drafts.save("a", draft("first"));
        drafts.save("a", draft("second"));
        assert_eq!(drafts.switch("a", draft("third")).unwrap().text, "second");
        assert_eq!(drafts.switch("a", draft("edited")).unwrap().text, "first");
        assert_eq!(drafts.switch("a", draft("")).unwrap().text, "third");
        assert_eq!(drafts.switch("a", draft("")).unwrap().text, "edited");
        assert!(drafts.next("a").is_none());
        assert!(drafts.next("b").is_none());
    }

    fn sent(note: &str, command: bool) -> Draft {
        Draft {
            note: note.into(),
            command: Some(command),
            ..draft("sent")
        }
    }

    /// The same text can be sent more than once. Each time, something else can
    /// come out of it.
    #[test]
    fn a_copy_goes_only_if_it_says_nothing_else() {
        let first = sent("timeout", false);
        for (copy, other) in [
            (true, draft("sent")),
            (true, first.clone()),
            (false, sent("refused", false)),
            (false, sent("timeout", true)),
            (false, draft("other")),
        ] {
            let mut drafts = Drafts::default();
            drafts.save("a", first.clone());
            assert!(drafts.switch("a", other.clone()).unwrap() == first);
            assert_eq!(drafts.next("a").is_none(), copy);
            let mut editor = other.clone();
            assert_eq!(editor.give_back(first.clone()).is_none(), copy);
            assert!(editor == if copy { first.clone() } else { other });
        }
        // The one that was sent does not go for one that was not.
        let mut drafts = Drafts::default();
        drafts.save("a", draft("sent"));
        drafts.switch("a", first.clone());
        assert!(drafts.next("a") == Some(&first));
    }

    /// Any of it tells that the draft was here before.
    #[test]
    fn what_came_back_is_not_taken_out() {
        for (note, command) in [("timeout", None), ("", Some(false))] {
            let back = Draft {
                note: note.into(),
                command,
                ..draft("sent")
            };
            let mut editor = back.clone();
            editor.take_out(&draft("sent"));
            assert!(editor == back);
        }
        let mut editor = draft("sent");
        editor.take_out(&draft("sent"));
        assert!(editor.empty());
    }

    #[test]
    fn what_is_known_holds_for_the_same_text_and_file() {
        let file = |name: &str| Some(Attached::read(name.into()));
        let first = Draft {
            file: file("a.txt"),
            ..sent("timeout", true)
        };
        let recall = |text: &str, file| {
            let mut draft = Draft {
                file,
                ..draft(text)
            };
            draft.recall(&first);
            (draft.note, draft.command)
        };
        let all = ("timeout".to_owned(), first.command);
        assert_eq!(recall("sent", first.file.clone()), all);
        assert_eq!(recall("sent", file("a.txt")), all, "it was chosen again");
        for other in [file("b.txt"), None] {
            let kind = (String::new(), first.command);
            assert_eq!(recall("sent", other), kind);
        }
        let nothing = Default::default();
        assert_eq!(recall("other", first.file.clone()), nothing);
    }

    #[test]
    fn the_hint_is_one_short_line() {
        let mut draft = draft("text");
        assert!(draft.hint().contains("未发送"));
        draft.note = "first\nsecond".into();
        assert_eq!(draft.hint(), "first");
        draft.note = "长".repeat(9_000);
        assert_eq!(draft.hint().chars().count(), 200);
    }
}
