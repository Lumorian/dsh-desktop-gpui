//! Consume a bounded search page off the UI thread. The index can return a
//! partial page while catching up, then rank a different set on the next read.
use crate::timeline::s;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct Page {
    hits: HashMap<String, String>,
    more: bool,
    incomplete: bool,
    pub indexing: bool,
}

impl Page {
    pub fn push(&mut self, frame: &Value) -> Result<bool> {
        match s(&frame["type"]) {
            "matches" => {
                for item in frame["items"].as_array().into_iter().flatten() {
                    if let Some(id) = item["sessionId"].as_str() {
                        let text = s(&item["snippet"])
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        self.hits.insert(id.to_owned(), text);
                    }
                }
            }
            "done" => {
                ensure!(frame["available"] == true, "全文搜索不可用");
                self.more = frame["hasMore"] == true && !self.hits.is_empty();
                self.incomplete = frame["complete"] == false;
                self.indexing =
                    self.incomplete && matches!(s(&frame["progress"]["state"]), "indexing" | "");
                return Ok(true);
            }
            _ => (),
        }
        Ok(false)
    }
}

#[derive(Default)]
pub struct Search {
    pub revision: u64,
    pub query: String,
    pub hits: HashMap<String, String>,
    pub note: &'static str,
    pub more: bool,
    previous: HashSet<String>,
}

impl Search {
    // Polls can reorder the catalog and change running flags without affecting
    // title matches. Preserve paging and the current retry in that case.
    pub fn needs_refresh(&self, old: &[Value], new: &[Value]) -> bool {
        if self.query.is_empty() {
            return false;
        }
        if old.len() != new.len() {
            return true;
        }
        let titles: HashMap<_, _> = old
            .iter()
            .map(|row| (s(&row["sessionId"]), s(&row["title"])))
            .collect();
        new.iter()
            .any(|row| titles.get(s(&row["sessionId"])).copied() != Some(s(&row["title"])))
    }

    pub fn start(&mut self, query: &str, more: bool) -> Value {
        self.revision += 1;
        self.more = false;
        let query = query.trim();
        if !more || self.query != query {
            self.hits.clear();
            self.query = query.into();
        }
        self.previous = self.hits.keys().cloned().collect();
        if query.is_empty() {
            self.note = "";
            return Value::Null;
        }
        if query.contains('\0') || query.encode_utf16().count() > 500 {
            self.note = "仅搜索标题、目录和 ID";
            return Value::Null;
        }
        self.note = "正在搜索全文…";
        let mut request = json!({"query": query, "archived": "exclude"});
        if !self.previous.is_empty() {
            request["expanded"] = json!(true);
            request["continuation"] = json!(true);
            request["seen"] = json!(self.previous);
        }
        request
    }

    pub fn apply(&mut self, revision: u64, result: Result<Page>) -> bool {
        if revision != self.revision {
            return false;
        }
        let Ok(page) = result else {
            self.note = "全文搜索不可用，保留本地匹配";
            self.more = false;
            return true;
        };
        self.hits.retain(|id, _| self.previous.contains(id));
        self.hits.extend(page.hits);
        // A retry may replace this entire page. Do not freeze temporary
        // matches into the next page's seen list.
        self.more = page.more && !page.indexing;
        self.note = if page.indexing {
            "正在建立索引，结果将自动更新"
        } else if page.incomplete {
            "索引尚未覆盖全部会话"
        } else {
            ""
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_replaces_partial_results_and_discards_late_responses() {
        let mut search = Search::default();
        assert_eq!(
            search.start(" 中文 ", false),
            json!({"query":"中文","archived":"exclude"})
        );
        let mut first = Page::default();
        assert!(
            !first
                .push(&json!({"type":"matches","items":[{"sessionId":"a","snippet":"中文\n结果"}]}))
                .unwrap()
        );
        first
            .push(&json!({"type":"matches","items":[{"sessionId":"b"}]}))
            .unwrap();
        assert!(
            first
                .push(&json!({"type":"done","available":true,"complete":true,"hasMore":true}))
                .unwrap()
        );
        assert!(search.apply(1, Ok(first)));
        assert!(search.more);
        assert_eq!(search.hits["a"], "中文 结果");
        let next = search.start("中文", true);
        assert_eq!(next["seen"].as_array().unwrap().len(), 2);
        assert_eq!(next["expanded"], true);
        let mut partial = Page::default();
        partial
            .push(&json!({"type":"matches","items":[{"sessionId":"c"}]}))
            .unwrap();
        partial.push(&json!({"type":"done","available":true,"complete":false,"progress":{"state":"indexing"}})).unwrap();
        assert!(partial.indexing);
        search.apply(2, Ok(partial));
        assert_eq!(search.hits.len(), 3);
        search.apply(2, Ok(Page::default()));
        assert_eq!(search.hits.len(), 2);
        assert!(!search.hits.contains_key("c"));
        search.start("new", false);
        assert!(!search.apply(2, Ok(Page::default())));
        assert!(search.hits.is_empty());
    }

    #[test]
    fn search_stops_when_unavailable_or_settled() {
        let mut page = Page::default();
        assert!(
            page.push(&json!({"type":"done","available":false}))
                .is_err()
        );
        page.push(&json!({"type":"done","available":true,"complete":false,"progress":{"state":"settled"}})).unwrap();
        assert!(!page.indexing);
        let mut search = Search::default();
        assert!(search.start(&"🙂".repeat(251), false).is_null());
        assert!(search.start("  ", false).is_null());
        assert!(search.note.is_empty());
    }

    #[test]
    fn indexing_cannot_pin_an_excerpt_and_close_discards_late_results() {
        let page = |text: &str, complete| {
            let mut page = Page::default();
            page.push(&json!({"type":"matches","items":[{"sessionId":"a","snippet":text}]}))
                .unwrap();
            page.push(&json!({"type":"done","available":true,"complete":complete,
                "progress":{"state":"indexing"},"hasMore":true}))
                .unwrap();
            Ok(page)
        };
        let mut search = Search::default();
        search.start("quartz", false);
        let revision = search.revision;
        search.apply(revision, page("initial", false));
        assert!(!search.more);
        search.apply(revision, page("updated", true));
        assert_eq!(search.hits["a"], "updated");
        assert!(search.more);
        assert_eq!(search.start("quartz", true)["seen"], json!(["a"]));
        let pending = search.revision;
        assert!(search.start("", false).is_null());
        assert!(!search.apply(pending, page("late", true)));
        assert!(search.hits.is_empty() && search.query.is_empty() && search.note.is_empty());
        assert!(!search.more);
    }

    #[test]
    fn only_changes_to_the_id_title_mapping_restart_a_live_search() {
        let mut search = Search::default();
        let old = [
            json!({"sessionId":"a","title":"Alpha"}),
            json!({"sessionId":"b","title":"Beta"}),
        ];
        let mut new = old.clone();
        new.reverse();
        new[0]["running"] = json!(true);
        assert!(!search.needs_refresh(&old, &[]));
        search.start("beta", false);
        assert!(!search.needs_refresh(&old, &new));
        new[0]["title"] = json!("Gamma");
        assert!(search.needs_refresh(&old, &new));
        assert!(search.needs_refresh(&old, &new[1..]));
        new[0]["title"] = json!("Beta");
        new[0]["sessionId"] = json!("c");
        assert!(search.needs_refresh(&old, &new));
    }
}
