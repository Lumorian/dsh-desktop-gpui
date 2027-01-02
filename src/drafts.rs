//! In-memory drafts. The editor holds the active draft. For an inactive
//! session the front entry is the editor to restore, ahead of any retries.
use crate::{pictures::Attached, slash};
use std::collections::{HashMap, VecDeque};
use uuid::Uuid;

#[derive(Clone, Default, PartialEq)]
pub struct Draft {
    pub text: String,
    pub file: Option<Attached>,
    // Only home has local choices. Existing sessions use their subscription.
    pub model: Option<(String, String)>,
    pub permission: String,
    pub mode: String,
    /// Why it was not sent, or that its outcome is unknown.
    pub note: String,
    /// Whether it was sent as a command or as a message. Sent again, it does
    /// not turn into the other one.
    pub command: Option<bool>,
    /// What the name after the slash stood for. Another command or skill of
    /// that name does not get this line.
    pub meant: Option<slash::Meaning>,
    /// The number that a message was sent with. It may have arrived, so a
    /// retry gets the same one, whatever else was sent in between.
    pub request: Option<Uuid>,
    /// Set for a copy of what was written for a question. It goes when the
    /// question is back.
    pub copy: Option<Uuid>,
}

impl Draft {
    pub fn empty(&self) -> bool {
        self.text.trim().is_empty() && self.file.is_none()
    }
    /// Take over what is known about an earlier draft, as far as it holds for
    /// this one. The reason and the number are for the same file as well,
    /// which can be chosen again.
    pub fn recall(&mut self, earlier: &Self) {
        if self.text != earlier.text {
            return;
        }
        // Written again, the name can stand for something else.
        if self.meant == earlier.meant {
            self.command = earlier.command;
        }
        let file = self.file.as_ref().map(Attached::version);
        if file == earlier.file.as_ref().map(Attached::version) {
            self.note = earlier.note.clone();
            self.request = earlier.request;
            self.copy = earlier.copy;
        }
    }
    /// Whether something is known about it, because it was here before.
    fn known(&self) -> bool {
        !self.note.is_empty() || self.command.is_some() || self.request.is_some()
    }
    /// Whether nothing is lost when only the other one stays. The copy of an
    /// answer may go, so it stands in for no other text.
    fn copy_of(&self, other: &Self) -> bool {
        let unsent = Self {
            note: String::new(),
            command: None,
            request: None,
            meant: self.meant.as_ref().and(other.meant.clone()),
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

    /// Where a kept draft has this file.
    pub fn attached(&mut self, file: &Attached) -> Option<&mut Attached> {
        let drafts = self.0.values_mut().flatten();
        let mut files = drafts.filter_map(|draft| draft.file.as_mut());
        files.find(|kept| *kept == file)
    }

    /// A message arrived, so it is not offered again. It may have been kept
    /// when nobody knew.
    pub fn arrived(&mut self, session: &str, request: Uuid) {
        if let Some(drafts) = self.0.get_mut(session) {
            drafts.retain(|draft| draft.request != Some(request));
        }
    }
    /// The question that a copy is from is back.
    pub fn returned(&mut self, session: &str, copy: Uuid) {
        if let Some(drafts) = self.0.get_mut(session) {
            drafts.retain(|draft| draft.copy != Some(copy));
        }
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
    fn failed_first_send_and_next_edit_are_independent_of_the_requested_session() {
        let mut drafts = Drafts::default();
        drafts.save(
            "",
            Draft {
                permission: "read-only".into(),
                mode: "plan".into(),
                model: Some(("local".into(), "echo".into())),
                file: Some(Attached::read("note.txt".into())),
                ..draft("original")
            },
        );
        drafts.save("", draft("next"));
        assert!(drafts.restore("b").empty());
        assert!(drafts.next("b").is_none());
        let edit = drafts.restore("");
        assert_eq!(edit.text, "next");
        let original = drafts.switch("", edit).unwrap();
        assert_eq!(original.text, "original");
        assert_eq!(original.permission, "read-only");
        assert_eq!(original.mode, "plan");
        assert_eq!(original.model.unwrap().1, "echo");
        assert_eq!(
            original.file.unwrap().path,
            std::path::PathBuf::from("note.txt")
        );
        // Creating a session takes only the active home draft.
        drafts.save("", draft("original"));
        assert_eq!(drafts.restore("").text, "original");
        assert_eq!(drafts.restore("").text, "next");
        assert!(drafts.next("").is_none());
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

    fn sent(note: &str, command: bool, number: u128) -> Draft {
        Draft {
            note: note.into(),
            command: Some(command),
            request: Some(Uuid::from_u128(number)),
            ..draft("sent")
        }
    }

    /// The same text can be sent more than once. Each time, something else can
    /// come out of it.
    #[test]
    fn a_copy_goes_only_if_it_says_nothing_else() {
        let first = sent("timeout", false, 1);
        for (copy, other) in [
            (true, draft("sent")),
            (true, first.clone()),
            (false, sent("refused", false, 1)),
            (false, sent("timeout", true, 1)),
            (false, sent("timeout", false, 2)),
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

    /// Without what its name stands for, a line can go to something else.
    #[test]
    fn a_line_goes_only_for_one_that_means_the_same() {
        let first = sent("timeout", false, 1);
        let to = |id: &str, draft| Draft {
            meant: Some(slash::Meaning {
                name: "sent".into(),
                what: slash::What::Skill(id.into()),
            }),
            ..draft
        };
        for (copy, mut editor, back) in [
            (true, draft("sent"), to("a", first.clone())),
            (true, to("a", draft("sent")), to("a", first.clone())),
            (false, to("a", draft("sent")), to("b", first.clone())),
            (false, to("a", draft("sent")), first),
        ] {
            let before = editor.clone();
            assert_eq!(editor.give_back(back.clone()).is_none(), copy);
            assert!(editor == if copy { back } else { before });
        }
    }

    /// Any of it tells that the draft was here before.
    #[test]
    fn what_came_back_is_not_taken_out() {
        for (note, command, request) in [
            ("timeout", None, None),
            ("", Some(false), None),
            ("", None, Some(Uuid::nil())),
        ] {
            let back = Draft {
                note: note.into(),
                command,
                request,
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
            ..sent("timeout", true, 1)
        };
        let recall = |text: &str, file| {
            let mut draft = Draft {
                file,
                ..draft(text)
            };
            draft.recall(&first);
            (draft.note, draft.command, draft.request)
        };
        let all = ("timeout".to_owned(), first.command, first.request);
        assert_eq!(recall("sent", first.file.clone()), all);
        assert_eq!(recall("sent", file("a.txt")), all, "it was chosen again");
        for other in [file("b.txt"), None] {
            let kind = (String::new(), first.command, None);
            assert_eq!(recall("sent", other), kind);
        }
        let nothing = Default::default();
        assert_eq!(recall("other", first.file.clone()), nothing);
    }

    #[test]
    fn a_message_that_arrived_is_not_offered_again() {
        let mut drafts = Drafts::default();
        drafts.save("b", sent("timeout", false, 1));
        for number in [1, 2, 1] {
            drafts.save("a", sent("timeout", false, number));
        }
        drafts.arrived("a", Uuid::from_u128(1));
        assert!(drafts.restore("a").request == Some(Uuid::from_u128(2)));
        assert!(drafts.next("a").is_none() && drafts.next("b").is_some());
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
