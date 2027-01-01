//! Configuration pages from the schema a plugin publishes. Edits are staged
//! and saved together against the revision they started from, so a change
//! made elsewhere is reported instead of overwritten.
use super::*;
use crate::view::fill;
use crate::view::*;
use gpui_component::input::{Input, Textarea};
use std::{
    cell::LazyCell,
    collections::{BTreeMap, HashSet},
};

pub type Path = Vec<String>;

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Switch,
    Number {
        min: Option<f64>,
        max: Option<f64>,
        whole: bool,
    },
    Text,
    /// Write-only. The Harness never sends the stored value.
    Secret {
        set: bool,
    },
    Choice(Vec<Value>),
    /// Lists, maps and values of any type, edited as JSON.
    Json,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Group { path: Path },
    Item { path: Path, control: Control },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Set(Value),
    /// Drop the override, so the field inherits its value again.
    Unset,
    Invalid(String),
}

fn node<'a>(schema: &'a Value, id: &Value) -> &'a Value {
    &schema["refs"][id.to_string().trim_matches('"')]
}
pub fn at<'a>(value: &'a Value, path: &[String]) -> &'a Value {
    path.iter().fold(value, |value, key| match value {
        Value::Array(items) => {
            let item = key.parse().ok().and_then(|i: usize| items.get(i));
            item.unwrap_or(&Value::Null)
        }
        value => &value[key.as_str()],
    })
}
fn has(value: &Value, path: &[String]) -> bool {
    match path.split_last() {
        Some((key, parent)) => at(value, parent)
            .as_object()
            .is_some_and(|fields| fields.contains_key(key)),
        None => !value.is_null(),
    }
}

/// The place of a secret, or of a change.
fn place(v: &Value) -> Path {
    let keys = v["path"].as_array().into_iter().flatten();
    keys.map(|key| s(key).to_owned()).collect()
}
/// Where the secrets are, and whether one is stored there. Nothing else is
/// told about them.
fn secrets(view: &Value) -> BTreeMap<Path, bool> {
    let slots = view["secrets"].as_array().into_iter().flatten();
    slots
        .map(|slot| (place(slot), slot["set"] == true))
        .collect()
}

/// What the editor of a field says while it is empty.
fn hint(control: &Control) -> &'static str {
    match control {
        Control::Secret { set: true } => "已配置，填写后替换",
        Control::Secret { set: false } => "未配置",
        _ => "使用默认值",
    }
}

/// Walk the object fields of a schema. Nested objects become groups.
pub fn fields(view: &Value) -> Vec<Field> {
    type Secrets = BTreeMap<Path, bool>;
    fn walk(schema: &Value, id: &Value, path: &Path, secrets: &Secrets, out: &mut Vec<Field>) {
        for (key, id) in node(schema, id)["dict"].as_object().into_iter().flatten() {
            let field = node(schema, id);
            let mut path = path.clone();
            path.push(key.clone());
            let meta = &field["meta"];
            let control = match s(&field["type"]) {
                "object"
                    if path.len() < 5
                        && field["dict"].as_object().is_some_and(|d| !d.is_empty()) =>
                {
                    out.push(Field::Group { path: path.clone() });
                    walk(schema, id, &path, secrets, out);
                    continue;
                }
                "boolean" => Control::Switch,
                "number" => Control::Number {
                    min: meta["min"].as_f64(),
                    max: meta["max"].as_f64(),
                    whole: meta["step"].as_f64().is_some_and(|step| step >= 1.),
                },
                "string" if meta["role"] == "secret" => Control::Secret {
                    set: secrets.get(&path) == Some(&true),
                },
                "string" => Control::Text,
                "union" => {
                    let options: Vec<_> = field["list"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|id| node(schema, id))
                        .collect();
                    let constants = options.iter().all(|option| option["type"] == "const");
                    if constants && !options.is_empty() {
                        Control::Choice(
                            options
                                .into_iter()
                                .map(|option| option["value"].clone())
                                .filter(|value| !value.is_null())
                                .collect(),
                        )
                    } else {
                        Control::Json
                    }
                }
                _ => Control::Json,
            };
            out.push(Field::Item { path, control });
        }
    }
    let mut out = Vec::new();
    let schema = &view["schema"];
    walk(
        schema,
        &schema["uid"],
        &Path::new(),
        &secrets(view),
        &mut out,
    );
    out
}

/// Places inside of a field that were changed elsewhere, while it was edited.
/// A secret comes with whether one was stored before, because nobody can see
/// what it is now.
type Lost = BTreeMap<Path, Option<bool>>;

/// Carry an edit over to values that were changed elsewhere. In a map, only
/// the entries that the user touched count as edited. `lost` collects the
/// places where the edit replaces what was written elsewhere.
fn merge(old: &Value, mine: &Value, latest: &Value, place: &[String], lost: &mut Lost) -> Value {
    let none = serde_json::Map::new();
    let (old, mine, latest) = match (old, mine, latest) {
        (Value::Object(old), Value::Object(mine), Value::Object(latest)) => (old, mine, latest),
        // Both sides can add the same entry.
        (Value::Null, Value::Object(mine), Value::Object(latest)) => (&none, mine, latest),
        _ => {
            if latest != old && latest != mine {
                lost.insert(place.to_vec(), None);
            }
            return mine.clone();
        }
    };
    let below = |key: &String| [place, std::slice::from_ref(key)].concat();
    let mut out = latest.clone();
    out.retain(|key, theirs| {
        let removed = old.contains_key(key) && !mine.contains_key(key);
        if removed && old.get(key) != Some(theirs) {
            lost.insert(below(key), None);
        }
        !removed
    });
    for (key, value) in mine {
        if old.get(key) != Some(value) {
            let part = |map: &serde_json::Map<_, _>| map.get(key).cloned().unwrap_or_default();
            let value = merge(&part(old), value, &part(latest), &below(key), lost);
            out.insert(key.clone(), value);
        }
    }
    Value::Object(out)
}

/// Text of a stored value in its input field.
pub fn text(control: &Control, value: &Value) -> String {
    match (control, value) {
        (Control::Secret { .. }, _) | (_, Value::Null) => String::new(),
        (Control::Json, value) => serde_json::to_string_pretty(value).unwrap_or_default(),
        (_, Value::String(text)) => text.clone(),
        (_, value) => value.to_string(),
    }
}

/// What typing `text` into a field means. An empty field inherits.
pub fn parse(control: &Control, text: &str) -> Edit {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Edit::Unset;
    }
    match control {
        Control::Number { min, max, whole } => {
            let Some(number) = trimmed.parse::<f64>().ok().filter(|n| n.is_finite()) else {
                return Edit::Invalid("请填数字，留空表示使用默认值。".into());
            };
            if *whole && number.fract() != 0. {
                return Edit::Invalid("请填整数。".into());
            }
            if min.is_some_and(|min| number < min) || max.is_some_and(|max| number > max) {
                return Edit::Invalid(range(*min, *max));
            }
            if number.fract() == 0. && number.abs() < 9e15 {
                Edit::Set(json!(number as i64))
            } else {
                Edit::Set(json!(number))
            }
        }
        Control::Json => match serde_json::from_str(trimmed) {
            Ok(value) => Edit::Set(value),
            Err(e) => Edit::Invalid(format!("JSON 格式有误，第 {} 行。", e.line())),
        },
        // Spaces around a single line cannot be seen, and break a path or key.
        Control::Secret { .. } => Edit::Set(json!(trimmed)),
        Control::Text if !text.contains('\n') => Edit::Set(json!(trimmed)),
        _ => Edit::Set(json!(text)),
    }
}

/// Words for the limits of a number. Schemas write "above zero" as the
/// smallest positive number and "any integer" as the largest exact one.
fn range(min: Option<f64>, max: Option<f64>) -> String {
    let max = max.filter(|max| *max < 9e15);
    match (min, max) {
        (Some(min), None) if min > 0. && min < 1e-300 => "必须大于 0。".into(),
        (Some(min), Some(max)) if min > 0. && min < 1e-300 => {
            format!("必须大于 0，且不超过 {max}。")
        }
        (Some(min), Some(max)) => format!("取值范围 {min} ~ {max}。"),
        (Some(min), None) => format!("不能小于 {min}。"),
        (None, Some(max)) => format!("不能大于 {max}。"),
        (None, None) => "数字超出范围。".into(),
    }
}

/// Names for the fields people look for. Others show their key.
fn label(ns: &str, path: &[String]) -> Option<(&'static str, &'static str)> {
    let key = path.join(".");
    Some(match (ns, key.as_str()) {
        ("bash-sandbox", "timeoutMs") => ("命令超时（毫秒）", "单条命令允许运行多久，超时即终止。"),
        ("bash-sandbox", "maxTimeoutMs") => (
            "超时上限（毫秒）",
            "命令自己要求更长的时间时，最多允许这么久。",
        ),
        ("bash-sandbox", "cwd") => ("默认目录", "没有指定目录的命令在这里运行。"),
        ("bash-sandbox", "maxSpillBytes") => (
            "单流转存上限（字节）",
            "转存文件的大小上限，超出后只保留末尾的输出。",
        ),
        ("bash-sandbox", "graceMs") => (
            "终止宽限（毫秒）",
            "先请求命令退出，超过这段时间仍未退出再强制结束。",
        ),
        ("bash-sandbox", "maxOutputBytes") => (
            "单流输出上限（字节）",
            "超出部分会转存到临时文件，而不是被丢弃。",
        ),
        ("agent-loop", "maxParallelToolCalls") => {
            ("并行工具调用数", "同一步内最多同时运行多少个可并行的调用。")
        }
        ("subagent", "maxDepth") => ("递归层级", "子智能体可以继续创建几层子智能体。"),
        ("subagent", "maxActiveSubagents") => ("同时运行数", "一个会话最多同时运行的子智能体。"),
        ("web", "searchProvider") => ("网页搜索提供方", "留空时自动选择。"),
        ("web", "fetchProvider") => ("网页获取提供方", ""),
        ("mcp-manager", "servers") => (
            "MCP 服务器",
            "以名称为键，填写 transport、command 或 url 等字段。",
        ),
        ("ui-conversation", "busyEnter") => (
            "繁忙时的发送行为",
            "queue 排队发送，steer 立即引导。只影响网页。",
        ),
        ("ui-theme", "preference") => ("外观", "只影响网页。"),
        ("ui-theme", "fontSize") => ("字号大小", "只影响网页的会话内容。"),
        ("system-prompt", "personaPrefix") => ("提示词前缀", "放在系统提示词开头。"),
        ("system-prompt", "personaSuffix") => ("提示词后缀", "放在系统提示词末尾。"),
        ("llm-pi-ai", "providers") => (
            "模型服务",
            "以名称为键，填写 api、baseURL、apiKeyEnv 和 models。",
        ),
        (_, "enabled") => ("启用", ""),
        _ => return None,
    })
}

pub struct Form {
    pub ns: String,
    pub title: String,
    pub description: String,
    view: Value,
    fields: Vec<Field>,
    staged: BTreeMap<Path, Edit>,
    /// What the edit of each field may replace.
    replaced: BTreeMap<Path, Lost>,
    lines: HashMap<Path, Entity<InputState>>,
    areas: HashMap<Path, Entity<TextareaState>>,
    saving: bool,
    /// The revision that the edits started from may be gone, because a save
    /// was refused or the connection was lost.
    stale: bool,
    pub message: String,
    failed: bool,
    scroll: ScrollHandle,
}
impl Form {
    fn items(&self) -> impl Iterator<Item = (&Path, &Control)> {
        self.fields.iter().filter_map(|field| match field {
            Field::Item { path, control } => Some((path, control)),
            Field::Group { .. } => None,
        })
    }
    /// Put a value into the editor of a field.
    fn show(&self, path: &Path, value: &Value, w: &mut Window, cx: &mut App) {
        let control = self.items().find(|(other, _)| *other == path);
        let text = control.map_or(String::new(), |(_, control)| text(control, value));
        if let Some(input) = self.lines.get(path) {
            input.update(cx, |input, cx| input.set_value(text, w, cx));
        } else if let Some(input) = self.areas.get(path) {
            input.update(cx, |input, cx| input.set_value(text, w, cx));
        }
    }
    /// Whether something below a path is hidden, because it is a secret.
    fn guarded(&self, path: &[String]) -> bool {
        let mut secrets = self.view["secrets"].as_array().into_iter().flatten();
        secrets.any(|secret| {
            let parts = secret["path"].as_array().map_or(&[][..], Vec::as_slice);
            secret["set"] == true
                && parts.len() > path.len()
                && parts.iter().zip(path).all(|(part, key)| part == key)
        })
    }
    /// The edits that turn `old` into `new`. The rest is not sent, because
    /// this client cannot see all of it: secrets are left out, and an
    /// expression only shows its result.
    fn changes(&self, path: Path, old: &Value, new: &Value, ops: &mut Vec<Value>) {
        let below = |key: &str| [path.as_slice(), &[key.to_owned()]].concat();
        match (old, new) {
            (Value::Object(old), Value::Object(new)) => {
                let gone = old.keys().filter(|key| !new.contains_key(*key));
                let gone: Vec<Path> = gone.map(|key| below(key)).collect();
                // An entry of the defaults comes back when it is unset.
                let kept = |path: &Path| has(&self.view["base"], path);
                if !self.guarded(&path) && gone.iter().any(kept) {
                    ops.push(json!({"op":"set","path":path,"value":new}));
                    return;
                }
                ops.extend(gone.iter().map(|path| json!({"op":"unset","path":path})));
                for (key, value) in new.iter().filter(|(key, new)| old.get(*key) != Some(new)) {
                    let before = old.get(key).unwrap_or(&Value::Null);
                    self.changes(below(key), before, value, ops);
                }
            }
            (Value::Array(old), Value::Array(new)) if self.guarded(&path) => {
                for (i, value) in new.iter().enumerate() {
                    if old.get(i) != Some(value) {
                        let before = old.get(i).unwrap_or(&Value::Null);
                        self.changes(below(&i.to_string()), before, value, ops);
                    }
                }
            }
            _ => ops.push(json!({"op":"set","path":path,"value":new})),
        }
    }
    /// Secrets belong to a position in a list. If its entries moved, a secret
    /// would end up in another one, and be sent to the wrong server.
    fn moves_secrets(&self, path: &[String], old: &Value, new: &Value) -> bool {
        let below = |key: &str| [path, &[key.to_owned()]].concat();
        if old == new || !self.guarded(path) {
            return false;
        }
        match (old, new) {
            (Value::Object(old), Value::Object(new)) => new.iter().any(|(key, value)| {
                old.get(key)
                    .is_some_and(|old| self.moves_secrets(&below(key), old, value))
            }),
            // Either one entry changes in place, or others follow.
            (Value::Array(old), Value::Array(new)) => {
                let pairs = old.iter().zip(new).enumerate();
                let edited: Vec<_> = pairs.filter(|(_, (old, new))| old != new).collect();
                match edited[..] {
                    [] => new.len() < old.len(),
                    [(i, (before, after))] => {
                        new.len() != old.len()
                            || self.moves_secrets(&below(&i.to_string()), before, after)
                    }
                    _ => true,
                }
            }
            _ => false,
        }
    }
    /// An entry of the defaults that an edit removes beside a secret. Unset,
    /// it would return, and writing the map would delete the secret.
    fn keeps_default(&self, path: &[String], old: &Value, new: &Value) -> Option<String> {
        if !self.guarded(path) {
            return None;
        }
        if let (Value::Array(old), Value::Array(new)) = (old, new) {
            let mut pairs = old.iter().zip(new).enumerate();
            return pairs.find_map(|(i, (before, after))| {
                self.keeps_default(&[path, &[i.to_string()]].concat(), before, after)
            });
        }
        let (Value::Object(old), Value::Object(new)) = (old, new) else {
            return None;
        };
        old.iter().find_map(|(key, before)| {
            let below = [path, std::slice::from_ref(key)].concat();
            match new.get(key) {
                Some(after) => self.keeps_default(&below, before, after),
                None => has(&self.view["base"], &below).then(|| key.clone()),
            }
        })
    }
    fn checked(&self, path: &Path, value: Value) -> Edit {
        let old = at(&self.view["value"], path);
        if self.moves_secrets(path, old, &value) {
            let why = "列表里有已保存的密钥，一次只能修改一项，或在末尾添加。\
                       删除或移动条目会让密钥错位，请直接编辑配置文件。";
            return Edit::Invalid(why.into());
        }
        if let Some(key) = self.keeps_default(path, old, &value) {
            return Edit::Invalid(format!(
                "「{key}」来自默认配置，和已保存的密钥在同一个字典里，不能在这里删除。\
                 请直接编辑配置文件。"
            ));
        }
        Edit::Set(value)
    }
    fn unreadable(&self) -> bool {
        let mut edits = self.staged.values();
        edits.any(|edit| matches!(edit, Edit::Invalid(_)))
    }
    fn say(&mut self, failed: bool, message: &str) {
        self.failed = failed;
        self.message = message.into();
    }
    /// The connection is gone, and with it the reply to a save.
    pub fn disconnected(&mut self) {
        self.stale = true;
        if std::mem::take(&mut self.saving) {
            self.say(true, "连接已断开，不确定是否已保存。");
        }
    }
    /// Take over values that were changed elsewhere, and keep the edits.
    fn rebase(&mut self, latest: Value, w: &mut Window, cx: &mut App) {
        self.stale = false;
        let old = std::mem::replace(&mut self.view, latest);
        let (stored, stores) = (secrets(&old), secrets(&self.view));
        for field in &mut self.fields {
            if let Field::Item { path, control } = field
                && let Control::Secret { set } = control
            {
                *set = stores.get(path) == Some(&true);
                let hint = hint(control);
                self.lines[path].update(cx, |input, cx| input.set_placeholder(hint, w, cx));
            }
        }
        for field in self.fields.clone() {
            let Field::Item { path, .. } = field else {
                continue;
            };
            let latest = at(&self.view["value"], &path).clone();
            let before = at(&old["value"], &path);
            let mut lost = self.replaced.remove(&path).unwrap_or_default();
            for secret in stored.keys().chain(stores.keys()) {
                if let Some(place) = secret.strip_prefix(path.as_slice()) {
                    let before = stored.get(secret) == Some(&true);
                    let known = lost.entry(place.to_vec());
                    known.or_insert(Some(before));
                }
            }
            match self.staged.remove(&path) {
                None => self.show(&path, &latest, w, cx),
                Some(Edit::Set(mine)) => {
                    let value = merge(before, &mine, &latest, &[], &mut lost);
                    if value != mine {
                        self.show(&path, &value, w, cx);
                    }
                    let edit = self.checked(&path, value);
                    self.replaced.insert(path.clone(), lost);
                    self.stage(path, edit);
                }
                Some(edit) => {
                    if latest != *before {
                        lost.insert(Path::new(), None);
                    }
                    self.replaced.insert(path.clone(), lost);
                    self.stage(path, edit);
                }
            }
        }
        if self.staged.is_empty() {
            self.say(false, "已保存");
        } else {
            self.say(
                true,
                "设置刚在别处修改过，已保留你的修改。请核对最新值后再保存。",
            );
        }
    }
    /// Text in the editor of a field, and what it says while it is empty.
    #[cfg(all(test, not(windows)))]
    pub fn editor_text(&self, field: &str, cx: &App) -> (String, String) {
        let path: Path = field.split('.').map(str::to_owned).collect();
        let (text, shown) = match self.lines.get(&path).map(|input| input.read(cx)) {
            Some(input) => (input.value(), input.presentation()),
            None => {
                let input = self.areas[&path].read(cx);
                (input.value(), input.presentation())
            }
        };
        (text.to_string(), shown.placeholder().to_string())
    }
    fn stage(&mut self, path: Path, edit: Edit) {
        self.message.clear();
        // Going back to the value in effect is not a change.
        let same = match &edit {
            Edit::Set(value) => at(&self.view["value"], &path) == value,
            Edit::Unset => !has(&self.view["user"], &path),
            Edit::Invalid(_) => false,
        };
        if same {
            self.unstage(&path);
        } else {
            self.staged.insert(path, edit);
        }
    }
    fn unstage(&mut self, path: &Path) {
        self.staged.remove(path);
        self.replaced.remove(path);
    }
    /// Where something is written or deleted when this edit is saved.
    fn touched(&self, path: &Path) -> HashSet<Path> {
        let mut ops = Vec::new();
        if let Some(Edit::Set(mine)) = self.staged.get(path) {
            let old = at(&self.view["value"], path);
            self.changes(path.clone(), old, mine, &mut ops);
        }
        ops.iter().map(place).collect()
    }
    /// What is known about a secret that is replaced when this edit is saved:
    /// whether it was stored before and is now, and whether it goes together
    /// with what it belongs to.
    fn secret_elsewhere(
        &self,
        path: &Path,
        place: &[String],
        (before, now, gone): (bool, bool, bool),
    ) -> Option<String> {
        let writes = match (self.staged.get(path)?, place.is_empty()) {
            (Edit::Set(mine), false) => !at(mine, place).is_null() || now && gone,
            (Edit::Unset, _) => now,
            // The field is the secret, or nobody knows yet what this is going
            // to be.
            (Edit::Set(_), true) | (Edit::Invalid(_), _) => true,
        };
        let news = match (before, now) {
            _ if !writes => return None,
            (false, false) => return None,
            (false, true) => "现在已设置，之前没有",
            (true, false) => "现在没有设置，之前有",
            (true, true) => "可能在别处换过，无法判断",
        };
        Some(match place.is_empty() {
            true => format!("这个密钥{news}"),
            false => format!("密钥 {} {news}", place.join(".")),
        })
    }
    /// What was written elsewhere, and is replaced when this edit is saved.
    fn elsewhere(&self, path: &Path) -> Vec<String> {
        const SHOWN: usize = 2000;
        let theirs = at(&self.view["value"], path);
        let mine = match self.staged.get(path) {
            // Nobody knows yet what this is going to be.
            Some(Edit::Invalid(_)) => None,
            _ => Some(self.shown(path)),
        };
        // The same for every secret, and there can be hundreds.
        let stored = LazyCell::new(|| secrets(&self.view));
        let touched = LazyCell::new(|| self.touched(path));
        let places = self.replaced.get(path).into_iter().flatten();
        let lines = places.filter_map(|(place, secret)| {
            if let Some(before) = secret {
                let whole = [path.as_slice(), place].concat();
                let now = stored.get(&whole) == Some(&true);
                let gone = (0..=whole.len()).any(|end| touched.contains(&whole[..end]));
                return self.secret_elsewhere(path, place, (*before, now, gone));
            }
            let theirs = at(theirs, place);
            if mine.is_some_and(|mine| at(mine, place) == theirs) {
                return None;
            }
            let name = place.join(".");
            let mut value = match theirs {
                Value::Null if name.is_empty() => return Some("别处清空了这一项".into()),
                Value::Null => return Some(format!("别处删除了 {name}")),
                Value::String(text) => text.clone(),
                value => value.to_string(),
            };
            if value.len() > SHOWN {
                value.truncate(value.floor_char_boundary(SHOWN));
                value.push('…');
            }
            Some(match name.is_empty() {
                true => format!("别处改为 {value}"),
                false => format!("别处把 {name} 改为 {value}"),
            })
        });
        lines.collect()
    }
    /// Value on screen: the staged one, or the effective one.
    fn shown(&self, path: &Path) -> &Value {
        match self.staged.get(path) {
            Some(Edit::Set(value)) => value,
            Some(Edit::Unset) => at(&self.view["base"], path),
            _ => at(&self.view["value"], path),
        }
    }
    fn overridden(&self, path: &Path) -> bool {
        match self.staged.get(path) {
            Some(edit) => *edit != Edit::Unset,
            None => has(&self.view["user"], path),
        }
    }
    /// The atomic write for all staged edits.
    pub fn request(&self) -> Option<Value> {
        let mut ops = Vec::new();
        for (path, edit) in &self.staged {
            match edit {
                Edit::Set(value) => {
                    let old = at(&self.view["value"], path);
                    self.changes(path.clone(), old, value, &mut ops);
                }
                Edit::Unset => ops.push(json!({"op":"unset","path":path})),
                Edit::Invalid(_) => return None,
            }
        }
        if ops.is_empty() {
            return None;
        }
        Some(json!({"ns":self.ns,"ops":ops,"expectedRevision":self.view["revision"]}))
    }
    fn blocked(&self) -> bool {
        self.saving || self.view["writable"] != true || self.request().is_none()
    }
}

/// Name and description of a namespace, from the plugin that owns it.
pub fn describe(plugins: &[Value], ns: &str) -> (String, String) {
    let plugin = plugins.iter().find(|plugin| {
        let id = s(&plugin["entryId"]);
        id == ns || id.rsplit(':').next() == Some(ns)
    });
    let read = |key: &str| {
        plugin
            .and_then(|plugin| localized(&plugin[key]))
            .unwrap_or_default()
            .to_owned()
    };
    let title = match read("title") {
        title if title.is_empty() => ns.to_owned(),
        title => title,
    };
    (title, read("description"))
}

impl Desktop {
    /// Show the page of a plugin, with the edits that were left there.
    pub fn open_form(&mut self, ns: &str, w: &mut Window, cx: &mut Context<Self>) {
        self.close_form();
        match self.shelf.remove(ns) {
            Some(form) => {
                // Only settings that are read now tell what became of a save.
                let stale = form.stale;
                self.form = Some(form);
                if stale {
                    self.call("settings/describe", json!({}));
                } else {
                    self.form_refreshed(w, cx);
                }
            }
            None => self.form = self.fresh_form(ns, w, cx),
        }
        cx.notify();
    }
    /// Reminds of a page that was left with unsaved edits.
    pub fn unsaved(&self, ns: &str) -> Option<Div> {
        let mark = || {
            small("有未保存的修改")
                .text_color(rgb(BLUE))
                .flex_shrink_0()
        };
        self.shelf.contains_key(ns).then(mark)
    }
    /// Leave the page. Unsaved edits wait until it is opened again.
    pub fn close_form(&mut self) {
        if let Some(form) = self.form.take()
            && (form.saving || !form.staged.is_empty())
        {
            self.shelf.insert(form.ns.clone(), form);
        }
    }
    fn fresh_form(&self, ns: &str, w: &mut Window, cx: &mut Context<Self>) -> Option<Form> {
        let view = self.settings.iter().find(|view| view["ns"] == ns)?.clone();
        let (title, description) = describe(&self.plugins, ns);
        let mut form = Form {
            ns: ns.into(),
            title,
            description,
            fields: fields(&view),
            view,
            staged: BTreeMap::new(),
            replaced: BTreeMap::new(),
            lines: HashMap::new(),
            areas: HashMap::new(),
            saving: false,
            stale: false,
            message: String::new(),
            failed: false,
            scroll: ScrollHandle::new(),
        };
        let writable = form.view["writable"] == true;
        for field in form.fields.clone() {
            let Field::Item { path, control } = field else {
                continue;
            };
            let value = text(&control, at(&form.view["value"], &path));
            let hint = hint(&control);
            let key = path.clone();
            let kind = control.clone();
            match control {
                Control::Number { .. } | Control::Secret { .. } => {
                    let secret = matches!(control, Control::Secret { .. });
                    let input = cx.new(|cx| {
                        InputState::new(w, cx)
                            .placeholder(hint)
                            .masked(secret)
                            .default_value(value)
                    });
                    cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            let value = input.read(cx).value().to_string();
                            this.typed(&key, &kind, &value, cx);
                        }
                    })
                    .detach();
                    form.lines.insert(path, input);
                }
                Control::Json | Control::Text if writable => {
                    let rows = if control == Control::Text { 1 } else { 2 };
                    let input = cx.new(|cx| {
                        TextareaState::new(w, cx)
                            .placeholder(hint)
                            .auto_grow(rows, 14)
                            .default_value(value)
                    });
                    cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            let value = input.read(cx).value().to_string();
                            this.typed(&key, &kind, &value, cx);
                        }
                    })
                    .detach();
                    form.areas.insert(path, input);
                }
                _ => (),
            }
        }
        Some(form)
    }
    fn typed(&mut self, path: &Path, control: &Control, typed: &str, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        // Text as it was is no edit, whatever spaces it has. A secret shows
        // no text, so that an empty field keeps the stored one.
        let blank = matches!(control, Control::Secret { .. }) && typed.trim().is_empty();
        if blank || typed == text(control, at(&form.view["value"], path)) {
            form.unstage(path);
            form.message.clear();
        } else {
            let edit = match parse(control, typed) {
                Edit::Set(value) => form.checked(path, value),
                edit => edit,
            };
            form.stage(path.clone(), edit);
        }
        cx.notify();
    }
    fn save_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref().filter(|form| !form.saving) else {
            return;
        };
        let Some(request) = form.request().filter(|_| form.view["writable"] == true) else {
            return;
        };
        let sent = self.start(form.ns.clone(), "settings/mutate", request, None);
        if let Some(form) = &mut self.form {
            form.saving = sent;
            form.say(
                !sent,
                if sent {
                    ""
                } else {
                    "未连接 Harness，还没有保存。"
                },
            );
        }
        cx.notify();
    }
    /// The reply to a save. By then, the page may have been left.
    pub fn form_saved(
        &mut self,
        ns: &str,
        result: anyhow::Result<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.form.as_ref().is_some_and(|form| form.ns == ns);
        match result {
            Ok(view) => {
                self.just_saved.insert(ns.to_owned());
                // A later change can be known before this reply comes.
                let mut later = false;
                if let Some(old) = self.settings.iter_mut().find(|old| old["ns"] == ns) {
                    later = old["revision"].as_u64() > view["revision"].as_u64();
                    if !later {
                        *old = view;
                    }
                }
                self.shelf.remove(ns);
                if open {
                    let scroll = self.form.take().map(|form| form.scroll);
                    self.form = self.fresh_form(ns, w, cx);
                    if let (Some(form), Some(scroll)) = (&mut self.form, scroll) {
                        let message = match later {
                            true => "已保存，之后又在别处修改过，这里显示最新值。",
                            false => "已保存",
                        };
                        form.say(false, message);
                        form.scroll = scroll;
                    }
                }
            }
            Err(error) => {
                // Without a reply, only the latest values tell.
                let unknown = error.is::<reqwest::Error>();
                let error = error.to_string();
                let conflict = error.contains("revision") || error.contains("conflict");
                let left = self.shelf.get_mut(ns);
                if let Some(form) = left.or(self.form.as_mut().filter(|_| open)) {
                    form.saving = false;
                    form.stale = unknown || conflict;
                    let reason = if unknown {
                        format!("不确定是否已保存 · {error}")
                    } else if conflict {
                        "设置刚在别处修改过，已保留你的修改。请核对最新值后再保存。".into()
                    } else {
                        format!("没有接受这些值，已保留供你修改 · {error}")
                    };
                    form.say(true, &reason);
                    if !open {
                        self.error = format!("「{}」的设置没有保存 · {reason}", form.title);
                    }
                }
                self.call("settings/describe", json!({}));
            }
        }
    }
    /// Lists are read one after another. Only the first one that arrives after
    /// a save can be older than it.
    pub fn settings_listed(
        &mut self,
        mut views: Vec<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = std::mem::take(&mut self.just_saved);
        for view in &mut views {
            let mut known = self.settings.iter();
            if saved.contains(s(&view["ns"]))
                && let Some(known) = known.find(|known| known["ns"] == view["ns"])
                && known["revision"].as_u64() > view["revision"].as_u64()
            {
                *view = known.clone();
            }
        }
        self.settings = views;
        self.form_refreshed(w, cx);
    }
    /// The latest settings arrived. Keep what is being edited.
    fn form_refreshed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut().filter(|form| !form.saving) else {
            return;
        };
        let latest = self.settings.iter().find(|view| view["ns"] == form.ns);
        match latest {
            // The plugin was switched off.
            None => self.close_form(),
            Some(view) if *view == form.view => {
                if std::mem::take(&mut form.stale) && form.failed && !form.staged.is_empty() {
                    form.say(true, "没有保存，已保留你的修改。");
                }
            }
            Some(_) if form.staged.is_empty() => {
                let ns = form.ns.clone();
                self.form = self.fresh_form(&ns, w, cx);
            }
            // Until a save is refused, keep the revision that the edits
            // started from. Then they are checked against the latest values.
            // Text that cannot be read yet stays with its old revision.
            Some(view) if form.stale && !form.unreadable() => form.rebase(view.clone(), w, cx),
            Some(_) => (),
        }
    }
    fn reset_field(&mut self, path: &Path, w: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        form.stage(path.clone(), Edit::Unset);
        form.show(path, at(&form.view["base"], path), w, cx);
        cx.notify();
    }
    pub fn form_view(&self, form: &Form, cx: &mut Context<Self>) -> Div {
        // The reply replaces the form, so nothing may be typed until then.
        let writable = form.view["writable"] == true && !form.saving;
        let blocked = form.blocked();
        let revision = form.view["revision"].clone();
        let dirty = !form.staged.is_empty();
        col()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .flex_shrink_0()
                    .child(
                        button("back-to-settings", "arrow-left", "返回")
                            .text_color(rgb(MUTED))
                            .mark("back-to-settings")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_form();
                                cx.notify();
                            })),
                    )
                    .child(fill())
                    .child(small(form.ns.clone())),
            )
            .child(
                col()
                    .id("form")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&form.scroll)
                    .px_2()
                    .pb_4()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(form.title.clone()),
                    )
                    .when(!form.description.is_empty(), |x| {
                        x.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(MUTED))
                                .child(form.description.clone()),
                        )
                    })
                    .when(form.view["writable"] != true, |x| {
                        x.child(small("本部署的设置为只读。"))
                    })
                    .when(form.fields.is_empty(), |x| {
                        x.child(small("这个插件没有可以在这里修改的配置。"))
                    })
                    .children(
                        form.fields
                            .iter()
                            .enumerate()
                            .map(|(i, field)| self.form_field(i, form, field, writable, cx)),
                    ),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .pt_2()
                    .border_t_1()
                    .border_color(rgb(LINE_COLOR))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .text_color(rgb(if form.failed { RED } else { GREEN }))
                            .child(form.message.clone()),
                    )
                    .when(dirty && !form.saving, |x| {
                        x.child(
                            button("discard-form", "x", "放弃修改").on_click(cx.listener(
                                |this, _, w, cx| {
                                    if let Some(form) = this.form.take() {
                                        this.form = this.fresh_form(&form.ns, w, cx);
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                    })
                    .child(
                        primary(
                            "apply",
                            "check",
                            if form.saving {
                                "保存中…"
                            } else {
                                "保存"
                            },
                        )
                        // Another revision can come while it is pressed, and
                        // right before the click.
                        .id(SharedString::from(format!("save-{revision}")))
                        .mark("save-form")
                        .when(blocked, |x| x.opacity(0.45))
                        .on_click(once(cx.listener(
                            move |this, _, _, cx| {
                                let now = this.form.as_ref().map(|form| &form.view["revision"]);
                                if now == Some(&revision) {
                                    this.save_form(cx);
                                }
                            },
                        ))),
                    ),
            )
    }
    fn form_field(
        &self,
        index: usize,
        form: &Form,
        field: &Field,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let (path, control) = match field {
            Field::Group { path } => {
                return div()
                    .pt_2()
                    .pl(px((path.len() - 1) as f32 * 16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(path.last().cloned().unwrap_or_default());
            }
            Field::Item { path, control } => (path, control),
        };
        let known = label(&form.ns, path);
        let key = path.last().cloned().unwrap_or_default();
        let hint = known.map(|(_, hint)| hint).unwrap_or_default();
        let error = match form.staged.get(path) {
            Some(Edit::Invalid(error)) => error.clone(),
            _ => String::new(),
        };
        let shown = form.shown(path);
        let editor = match control {
            Control::Switch => {
                let on = shown == true;
                let target = path.clone();
                toggle(("form-switch", index), on)
                    .mark(format!("field-{}", path.join(".")))
                    .when(writable, |x| {
                        x.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.form {
                                form.stage(target.clone(), Edit::Set(json!(!on)));
                                cx.notify();
                            }
                        }))
                    })
                    .into_any_element()
            }
            Control::Choice(options) => div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(options.iter().enumerate().map(|(i, option)| {
                    let current = option == shown;
                    let (target, value) = (path.clone(), option.clone());
                    row()
                        .id(SharedString::from(format!("choice-{index}-{i}")))
                        .h(px(30.))
                        .px_3()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(if current { BLUE } else { LINE_COLOR }))
                        .text_size(px(13.))
                        .when(current, |x| x.bg(rgb(0xeef3ff)).text_color(rgb(BLUE)))
                        .child(text(&Control::Text, option))
                        .when(writable, |x| {
                            x.cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(form) = &mut this.form {
                                        form.stage(target.clone(), Edit::Set(value.clone()));
                                        cx.notify();
                                    }
                                }))
                        })
                }))
                .into_any_element(),
            Control::Json => match form.areas.get(path) {
                Some(input) => div()
                    .mark(format!("field-{}", path.join(".")))
                    .font_family(chat::mono(cx))
                    .text_size(px(12.))
                    .child(Textarea::new(input).disabled(!writable))
                    .into_any_element(),
                None => small(shown.to_string()).into_any_element(),
            },
            Control::Text => match form.areas.get(path) {
                Some(input) => div()
                    .mark(format!("field-{}", path.join(".")))
                    .child(Textarea::new(input).disabled(!writable))
                    .into_any_element(),
                None => small(text(control, shown)).into_any_element(),
            },
            _ => match form.lines.get(path) {
                Some(input) => div()
                    .mark(format!("field-{}", path.join(".")))
                    .child(Input::new(input).disabled(!writable))
                    .into_any_element(),
                None => small(shown.to_string()).into_any_element(),
            },
        };
        let changed = form.overridden(path) && !matches!(control, Control::Secret { .. });
        let elsewhere = form.elsewhere(path);
        let target = path.clone();
        col()
            .pl(px((path.len() - 1) as f32 * 16.))
            .gap_1()
            .child(
                row()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(known.map_or(key.clone(), |(label, _)| label.to_owned())),
                    )
                    .when(known.is_some(), |x| x.child(small(key)))
                    .when(changed, |x| {
                        x.child(
                            div()
                                .px(px(6.))
                                .rounded_sm()
                                .bg(rgb(0xeef3ff))
                                .text_xs()
                                .text_color(rgb(BLUE))
                                .child("已覆盖"),
                        )
                    })
                    .child(fill())
                    .when(changed && writable, |x| {
                        x.child(
                            button("reset-field", "rotate-ccw", "恢复默认")
                                .id(("reset-field", index))
                                .mark(format!("reset-{}", path.join(".")))
                                .h(px(24.))
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.reset_field(&target, w, cx);
                                })),
                        )
                    }),
            )
            .child(editor)
            .when(!hint.is_empty(), |x| x.child(small(hint)))
            .when(form.guarded(path), |x| {
                x.child(small(
                    "其中已保存的密钥不显示，保存后保持不变。条目删除或改名后，它的密钥也会删除。",
                ))
            })
            .when(!error.is_empty(), |x| {
                x.child(small(error).text_color(rgb(RED)))
            })
            .when(!elsewhere.is_empty(), |x| {
                let lines = elsewhere
                    .into_iter()
                    .map(|line| div().mark(format!("text {line}")).child(line));
                x.child(
                    col()
                        .id(("elsewhere", index))
                        .mark(format!("elsewhere-{}", path.join(".")))
                        .max_h(px(120.))
                        .overflow_y_scroll()
                        .text_xs()
                        .text_color(rgb(ORANGE))
                        .children(lines)
                        .child("保存后以这里填写的为准。"),
                )
            })
    }
}

pub fn toggle(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    row()
        .id(id)
        .cursor_pointer()
        .flex_shrink_0()
        .w(px(36.))
        .h(px(20.))
        .p(px(2.))
        .gap_0()
        .rounded_full()
        .bg(rgb(if on { BLUE } else { 0xcfd3d9 }))
        .when(on, |x| x.justify_end())
        .child(div().size(px(16.)).bg(white()).rounded_full())
}

#[cfg(test)]
mod tests {
    use super::{Control, Edit, Field, Form, Path, at, describe, fields, parse, secrets, text};
    use gpui::ScrollHandle;
    use serde_json::{Value, json};
    use std::collections::{BTreeMap, HashMap};

    fn view() -> Value {
        json!({"ns":"demo","revision":4,"writable":true,
        "value":{"enabled":true,"size":14,"mode":"a","net":{"url":"x","retry":2}},
        "base":{"enabled":false,"size":14,"mode":"a","net":{"url":"x","retry":2}},
        "user":{"enabled":true},"secrets":[{"path":["token"],"set":true}],
        "schema":{"uid":1,"refs":{
            "1":{"type":"object","dict":{"enabled":2,"size":3,"mode":4,"net":7,"token":10,"tags":11,"any":13}},
            "2":{"type":"boolean","meta":{"default":false}},
            "3":{"type":"number","meta":{"min":10,"max":22,"step":1}},
            "4":{"type":"union","list":[5,6]},
            "5":{"type":"const","value":"a"},"6":{"type":"const","value":"b"},
            "7":{"type":"object","dict":{"url":8,"retry":9}},
            "8":{"type":"string","meta":{}},"9":{"type":"number","meta":{}},
            "10":{"type":"string","meta":{"role":"secret"}},
            "11":{"type":"array","inner":8},"13":{"type":"union","list":[8,11]}
        }}})
    }
    fn form() -> Form {
        let view = view();
        Form {
            ns: "demo".into(),
            title: String::new(),
            description: String::new(),
            fields: fields(&view),
            view,
            staged: BTreeMap::new(),
            replaced: BTreeMap::new(),
            lines: HashMap::new(),
            areas: HashMap::new(),
            saving: false,
            stale: false,
            message: String::new(),
            failed: false,
            scroll: ScrollHandle::new(),
        }
    }
    fn path(text: &str) -> Path {
        text.split('.').map(str::to_owned).collect()
    }
    /// What is stored, and what a save writes, is the same for every secret.
    /// To find it out for each of them stops the window for seconds.
    #[test]
    fn many_secrets_are_looked_up_once() {
        const MANY: usize = 256;
        let names: Vec<_> = (0..MANY).map(|at| format!("s{at}")).collect();
        let servers = |url: &str| -> Value {
            let server = |name: &String| (name.clone(), json!({"url":url}));
            names.iter().map(server).collect()
        };
        let place = |name: &String| vec![name.clone(), "token".to_owned()];
        let slot = |name: &String| json!({"path":["servers",name,"token"],"set":true});
        let (mut form, field) = (form(), path("servers"));
        form.view["value"]["servers"] = servers("x");
        form.view["secrets"] = names.iter().map(slot).collect();
        let lost = names.iter().map(|name| (place(name), Some(true)));
        form.replaced.insert(field.clone(), lost.collect());
        let least = |work: &dyn Fn()| {
            let time = |_| {
                let start = std::time::Instant::now();
                work();
                start.elapsed()
            };
            (0..5).map(time).min().unwrap()
        };
        // The first edit leaves the secrets alone, the other deletes them all.
        for (edit, told) in [(Edit::Set(servers("y")), 0), (Edit::Unset, MANY)] {
            form.staged.insert(field.clone(), edit);
            let once = least(&|| {
                assert_eq!(secrets(&form.view).len(), MANY);
                assert_eq!(form.touched(&field).len(), MANY - told);
            });
            let all = least(&|| assert_eq!(form.elsewhere(&field).len(), told));
            assert!(all < once * 32, "{all:?}, but {once:?} for one");
        }
    }
    #[test]
    fn every_schema_type_gets_a_control() {
        let list: Vec<_> = fields(&view())
            .into_iter()
            .map(|field| match field {
                Field::Group { path } => (path.join("."), None),
                Field::Item { path, control } => (path.join("."), Some(control)),
            })
            .collect();
        let number = |min, max, whole| Some(Control::Number { min, max, whole });
        assert_eq!(
            list,
            [
                ("enabled".into(), Some(Control::Switch)),
                ("size".into(), number(Some(10.), Some(22.), true)),
                (
                    "mode".into(),
                    Some(Control::Choice(vec![json!("a"), json!("b")]))
                ),
                ("net".into(), None),
                ("net.url".into(), Some(Control::Text)),
                ("net.retry".into(), number(None, None, false)),
                ("token".into(), Some(Control::Secret { set: true })),
                ("tags".into(), Some(Control::Json)),
                ("any".into(), Some(Control::Json)),
            ]
        );
        assert!(fields(&json!({})).is_empty());
    }
    #[test]
    fn typed_text_is_checked_before_saving() {
        let size = Control::Number {
            min: Some(10.),
            max: Some(22.),
            whole: true,
        };
        assert_eq!(parse(&size, " 16 "), Edit::Set(json!(16)));
        assert_eq!(parse(&size, ""), Edit::Unset);
        for bad in ["9", "23", "12.5", "x", "NaN", "inf"] {
            assert!(matches!(parse(&size, bad), Edit::Invalid(_)), "{bad}");
        }
        let why = |min, max, text| match parse(
            &Control::Number {
                min,
                max,
                whole: false,
            },
            text,
        ) {
            Edit::Invalid(why) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(why(Some(10.), Some(22.), "9"), "取值范围 10 ~ 22。");
        assert_eq!(why(Some(1.), Some(9007199254740991.), "0"), "不能小于 1。");
        assert_eq!(
            why(Some(5e-324), Some(2147483647.), "0"),
            "必须大于 0，且不超过 2147483647。"
        );
        let any = Control::Number {
            min: None,
            max: None,
            whole: false,
        };
        assert_eq!(parse(&any, "0.25"), Edit::Set(json!(0.25)));
        assert_eq!(parse(&Control::Json, "[\"a\"]"), Edit::Set(json!(["a"])));
        assert!(matches!(parse(&Control::Json, "[\"a\""), Edit::Invalid(_)));
        // Spaces around one line cannot be seen, other than its line ends.
        assert_eq!(parse(&Control::Text, " /tmp "), Edit::Set(json!("/tmp")));
        assert_eq!(parse(&Control::Text, "a\n"), Edit::Set(json!("a\n")));
        assert_eq!(parse(&Control::Text, " \n"), Edit::Unset);
        assert_eq!(text(&Control::Secret { set: true }, &json!("leak")), "");
        assert_eq!(text(&Control::Json, &json!([1])), "[\n  1\n]");
    }
    #[test]
    fn edits_are_saved_together_against_one_revision() {
        let mut form = form();
        assert!(form.request().is_none() && form.blocked());
        form.stage(path("size"), Edit::Set(json!(16)));
        form.stage(path("net.url"), Edit::Set(json!("y")));
        form.stage(path("enabled"), Edit::Unset);
        assert_eq!(
            form.request().unwrap(),
            json!({"ns":"demo","expectedRevision":4,"ops":[
                {"op":"unset","path":["enabled"]},
                {"op":"set","path":["net","url"],"value":"y"},
                {"op":"set","path":["size"],"value":16},
            ]})
        );
        // The base value is what the field returns to.
        assert_eq!(form.shown(&path("enabled")), &json!(false));
        assert!(!form.overridden(&path("enabled")) && form.overridden(&path("size")));
        form.stage(path("size"), Edit::Invalid("bad".into()));
        assert!(
            form.request().is_none(),
            "one bad field blocks the whole save"
        );
        form.stage(path("size"), Edit::Unset);
        form.stage(path("net.url"), Edit::Unset);
        form.stage(path("enabled"), Edit::Set(json!(true)));
        assert!(form.staged.is_empty(), "going back is not a change");
        form.view["writable"] = json!(false);
        form.stage(path("size"), Edit::Set(json!(12)));
        assert!(form.blocked());
    }
    #[test]
    fn a_list_with_secrets_keeps_its_order() {
        let mut form = form();
        let list = |urls: &[&str]| urls.iter().map(|url| json!({"url":url})).collect();
        form.view["value"]["tags"] = list(&["x", "y"]);
        form.view["secrets"] = json!([{"path":["tags","0","token"],"set":true}]);
        for (urls, fine) in [
            (&["x", "z"][..], true),
            (&["x", "y", "z"], true),
            (&["x"], false),
            (&["y"], false),
            (&["y", "x"], false),
            (&["new", "x", "y"], false),
            (&["new", "y", "x"], false),
        ] {
            let edit = form.checked(&path("tags"), list(urls));
            assert_eq!(matches!(edit, Edit::Set(_)), fine, "{urls:?}");
        }
        form.stage(path("tags"), Edit::Set(list(&["x", "z"])));
        let ops = |form: &Form| form.request().unwrap()["ops"].clone();
        assert_eq!(
            ops(&form),
            json!([{"op":"set","path":["tags","1","url"],"value":"z"}])
        );
        // Without secrets, a list is written as it is on screen.
        form.view["secrets"] = json!([]);
        assert_eq!(
            ops(&form),
            json!([{"op":"set","path":["tags"],"value":[{"url":"x"},{"url":"z"}]}])
        );
    }
    /// Unsetting it would restore it, and writing the map would delete the
    /// secret, so the form has to say no.
    #[test]
    fn a_default_entry_beside_a_secret_is_not_removed() {
        let mut form = form();
        form.view["value"]["any"] = json!({"mine":{"url":"x"},"default":{"url":"y"}});
        form.view["base"]["any"] = json!({"default":{"url":"y"}});
        form.view["secrets"] = json!([{"path":["any","mine","token"],"set":true}]);
        let check = |form: &Form, value: Value| form.checked(&path("any"), value);
        let refused = check(&form, json!({"mine":{"url":"x"}}));
        assert!(matches!(refused, Edit::Invalid(why) if why.contains("default")));
        let mine = check(&form, json!({"default":{"url":"y"}}));
        assert!(matches!(mine, Edit::Set(_)));
        form.view["secrets"] = json!([]);
        assert!(matches!(check(&form, json!({})), Edit::Set(_)));
        // The same inside of a list.
        form.view["value"]["any"] = json!([{"name":"x","url":"y"}]);
        form.view["base"]["any"] = json!([{"url":"y"}]);
        form.view["secrets"] = json!([{"path":["any","0","token"],"set":true}]);
        let refused = check(&form, json!([{"name":"x"}]));
        assert!(matches!(refused, Edit::Invalid(why) if why.contains("url")));
        assert!(matches!(check(&form, json!([{"url":"y"}])), Edit::Set(_)));
    }
    #[test]
    fn a_default_entry_can_be_removed() {
        let mut form = form();
        form.view["value"]["any"] = json!({"mine":1,"default":2});
        form.view["base"]["any"] = json!({"default":2});
        let ops = |form: &mut Form, value: Value| {
            form.stage(path("any"), Edit::Set(value));
            form.request().unwrap()["ops"].clone()
        };
        assert_eq!(
            ops(&mut form, json!({"default":2})),
            json!([{"op":"unset","path":["any","mine"]}])
        );
        assert_eq!(
            ops(&mut form, json!({"mine":1})),
            json!([{"op":"set","path":["any"],"value":{"mine":1}}]),
            "the Harness would restore it"
        );
    }
    #[test]
    fn pages_are_named_by_the_plugin_that_owns_them() {
        let plugins = [
            json!({"entryId":"include:demo","title":{"zh":"演示","en":"Demo"},"description":{"zh":"说明"}}),
        ];
        assert_eq!(describe(&plugins, "demo"), ("演示".into(), "说明".into()));
        assert_eq!(describe(&plugins, "other"), ("other".into(), String::new()));
        assert_eq!(at(&json!({"a":{"b":1}}), &path("a.b")), &json!(1));
        assert_eq!(at(&json!({}), &path("a.b")), &Value::Null);
    }
}
