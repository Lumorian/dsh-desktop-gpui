//! In-memory drafts. The editor holds the active draft. For an inactive
//! session the front entry is the editor to restore, ahead of any retries.
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
};

#[derive(Default, PartialEq)]
pub struct Draft {
    pub text: String,
    pub file: Option<PathBuf>,
    // Only home has local choices. Existing sessions use their subscription.
    pub model: Option<(String, String)>,
    pub permission: String,
    pub mode: String,
}

impl Draft {
    pub fn empty(&self) -> bool {
        self.text.trim().is_empty() && self.file.is_none()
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
        if !current.empty() && current != next {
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
    fn failed_first_send_and_next_edit_are_independent_of_the_requested_session() {
        let mut drafts = Drafts::default();
        drafts.save(
            "",
            Draft {
                permission: "read-only".into(),
                mode: "plan".into(),
                model: Some(("local".into(), "echo".into())),
                file: Some("note.txt".into()),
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
        assert_eq!(original.file.unwrap(), PathBuf::from("note.txt"));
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
    }
}
