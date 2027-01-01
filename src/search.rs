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
        self.more = page.more;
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
}
