use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Deserialize)]
struct RawCall {
    #[serde(alias = "tool")]
    name: String,
    #[serde(default, alias = "input", alias = "args", alias = "parameters")]
    arguments: Value,
}

const KNOWN_TOOLS: &[&str] = &[
    "list_dir",
    "list_files",
    "read_file",
    "search_text",
    "grep",
    "ripgrep",
    "search_files",
    "find_files",
    "glob",
    "write_file",
    "replace_in_file",
    "apply_patch",
    "delete_file",
    "move_file",
    "run_command",
    "git_status",
    "git_diff",
    "git_log",
    "git_commit",
    "browser_open",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_press",
    "browser_scroll",
    "browser_back",
    "browser_new_tab",
    "browser_switch_tab",
    "delegate_task",
    "use_skill",
    "web_search",
    "websearch",
];

/// Split assistant text into `(visible_prose, extracted_reasoning, tool_calls)`.
pub fn extract_reasoning_and_tool_calls(text: &str) -> (String, String, Vec<ToolCall>) {
    let (without_think, reasoning) = extract_think_blocks(text);
    let (visible, mut calls) = extract_tool_fences(&without_think);
    // A model that never closes its think block still wrote a real tool call.
    let (reasoning, extra) = extract_tool_fences(&reasoning);
    calls.extend(extra);
    (visible, reasoning, calls)
}

/// Split assistant text into the prose the user should see and any tool calls.
pub fn extract_tool_calls(text: &str) -> (String, Vec<ToolCall>) {
    let (visible, _reasoning, calls) = extract_reasoning_and_tool_calls(text);
    (visible, calls)
}

/// Extract `<think>...</think>` and `<thinking>...</thinking>` blocks from text.
pub fn extract_think_blocks(text: &str) -> (String, String) {
    let mut visible = String::new();
    let mut reasoning = String::new();
    let mut rest = text;

    while let Some((start_idx, open_len, close_tag)) = find_think_open(rest) {
        visible.push_str(&rest[..start_idx]);
        let after_open = &rest[start_idx + open_len..];
        if let Some(end_idx) = find_case_insensitive(after_open, close_tag) {
            let chunk = after_open[..end_idx].trim();
            if !chunk.is_empty() {
                if !reasoning.is_empty() {
                    reasoning.push_str("\n\n");
                }
                reasoning.push_str(chunk);
            }
            rest = &after_open[end_idx + close_tag.len()..];
            if rest.starts_with('\n') {
                rest = &rest[1..];
            }
        } else {
            // Unclosed <think> block (e.g. still streaming)
            let chunk = after_open.trim();
            if !chunk.is_empty() {
                if !reasoning.is_empty() {
                    reasoning.push_str("\n\n");
                }
                reasoning.push_str(chunk);
            }
            rest = "";
            break;
        }
    }
    visible.push_str(rest);
    (visible.trim().to_string(), reasoning.trim().to_string())
}

fn find_think_open(text: &str) -> Option<(usize, usize, &'static str)> {
    let candidates = [
        ("<|think:start|>", "<|think:end|>"),
        ("<think>", "</think>"),
        ("<thinking>", "</thinking>"),
        ("<thought>", "</thought>"),
    ];
    let mut best: Option<(usize, usize, &'static str)> = None;
    for (open, close) in candidates {
        if let Some(idx) = find_case_insensitive(text, open) {
            if best.map(|(b, _, _)| idx < b).unwrap_or(true) {
                best = Some((idx, open.len(), close));
            }
        }
    }
    best
}

fn find_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let lower = haystack.to_ascii_lowercase();
    lower.find(&needle.to_ascii_lowercase())
}

fn extract_tool_fences(text: &str) -> (String, Vec<ToolCall>) {
    let mut visible = String::new();
    let mut calls = Vec::new();
    let mut rest = text;

    while let Some((start, body_at, close_marker, is_generic_json)) = find_fence(rest) {
        let (prose, early) = peel_solar_calls(&rest[..start]);
        visible.push_str(&prose);
        calls.extend(early);
        let after = &rest[body_at..];
        if let Some(end) = after.find(close_marker) {
            let body = after[..end].trim();
            match parse_call_body(body, is_generic_json) {
                Ok(found) => calls.extend(found),
                Err(err) => {
                    if is_generic_json {
                        // A regular ```json code block for the user, not a tool call.
                        let slice_end = body_at + end + close_marker.len();
                        visible.push_str(&rest[start..slice_end]);
                    } else if let Some((found, consumed)) = take_first_tool(body) {
                        let tail = body.get(consumed..).unwrap_or("");
                        if debris_only(tail) {
                            calls.extend(found);
                        } else {
                            calls.push(invalid_tool(&err));
                        }
                    } else {
                        calls.push(invalid_tool(&err));
                    }
                }
            }
            rest = &after[end + close_marker.len()..];
            if rest.starts_with('\n') {
                rest = &rest[1..];
            }
        } else if !is_generic_json {
            if let Some((found, consumed)) = take_first_tool(after) {
                // The model opened a tool call and never closed the fence. The JSON is still there.
                calls.extend(found);
                rest = skip_debris(after.get(consumed..).unwrap_or(""));
            } else {
                visible.push_str(&rest[start..]);
                rest = "";
                break;
            }
        } else {
            visible.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    visible.push_str(rest);
    // Solar's own tokens, left in the prose after fenced calls are taken out.
    let (visible, extra) = peel_solar_calls(&visible);
    calls.extend(extra);
    (visible.trim().to_string(), calls)
}

fn find_fence(text: &str) -> Option<(usize, usize, &'static str, bool)> {
    const MARKERS: &[(&str, &str, bool)] = &[
        ("```serika-tool", "```", false),
        ("```serika_tool", "```", false),
        ("```tool_call", "```", false),
        ("```tool", "```", false),
        ("<tool_call>", "</tool_call>", false),
        ("```json", "```", true),
    ];
    let mut best: Option<(usize, usize, &'static str, bool)> = None;
    for &(marker, close, is_json) in MARKERS {
        if let Some(index) = text.find(marker) {
            // Ensure ```tool doesn't falsely match ```tool_something_else unless followed by whitespace/newline
            let after_marker = &text[index + marker.len()..];
            if marker.starts_with("```")
                && !after_marker.is_empty()
                && !after_marker.starts_with('\n')
                && !after_marker.starts_with('\r')
                && !after_marker.starts_with(' ')
            {
                continue;
            }
            let body_at = index + marker.len();
            if best.map(|(at, _, _, _)| index < at).unwrap_or(true) {
                best = Some((index, body_at, close, is_json));
            }
        }
    }
    best
}

fn parse_call_body(
    body: &str,
    require_known_tool: bool,
) -> std::result::Result<Vec<ToolCall>, String> {
    // Some models keep a tool call on one line and write the newline before the
    // closing fence as the two characters `\` and `n`. The JSON itself is done.
    let body = trim_literal_newlines(body);
    let value: Value = serde_json::from_str(body).map_err(|err| err.to_string())?;
    let parsed = if let Some(items) = value.as_array() {
        items
            .iter()
            .map(one_call)
            .collect::<std::result::Result<Vec<_>, _>>()?
    } else {
        vec![one_call(&value)?]
    };
    if require_known_tool
        && (parsed.is_empty()
            || !parsed
                .iter()
                .all(|c| KNOWN_TOOLS.contains(&c.name.as_str()) || c.name.starts_with("mcp__")))
    {
        return Err("not a known serika tool".into());
    }
    Ok(parsed)
}

/// Drop real whitespace and a literal `\n` / `\r\n` from either end of a tool body.
fn trim_literal_newlines(text: &str) -> &str {
    let mut rest = text.trim();
    loop {
        let mut changed = false;
        if let Some(next) = rest
            .strip_prefix("\\r\\n")
            .or_else(|| rest.strip_prefix("\\n"))
        {
            rest = next.trim_start();
            changed = true;
        }
        if let Some(next) = rest
            .strip_suffix("\\r\\n")
            .or_else(|| rest.strip_suffix("\\n"))
        {
            rest = next.trim_end();
            changed = true;
        }
        if !changed {
            break;
        }
    }
    rest
}

fn invalid_tool(err: &str) -> ToolCall {
    ToolCall {
        name: String::new(),
        arguments: Value::String(format!("invalid tool block: {err}")),
    }
}

/// The first JSON object after a tool marker. `consumed` is a byte index into `text`.
fn take_first_tool(text: &str) -> Option<(Vec<ToolCall>, usize)> {
    let rel = text.find(['{', '['])?;
    if rel > 80 {
        return None;
    }
    let slice = text.get(rel..)?;
    let mut stream = serde_json::Deserializer::from_str(slice).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    let calls = calls_from_value(value).ok()?;
    if calls.is_empty() || calls.iter().any(|call| !known_tool(&call.name)) {
        return None;
    }
    let consumed = rel + stream.byte_offset();
    if consumed == 0 {
        return None;
    }
    Some((calls, consumed))
}

fn calls_from_value(value: Value) -> std::result::Result<Vec<ToolCall>, String> {
    if let Some(items) = value.as_array() {
        items.iter().map(one_call).collect()
    } else {
        Ok(vec![one_call(&value)?])
    }
}

fn known_tool(name: &str) -> bool {
    KNOWN_TOOLS.contains(&name) || name.starts_with("mcp__")
}

/// Junk a small model appends after a tool JSON: a copied word, script closers, or the same object again.
fn debris_only(text: &str) -> bool {
    skip_debris(text).trim().is_empty()
}

fn skip_debris(text: &str) -> &str {
    let mut rest = text;
    loop {
        let trimmed = rest.trim_start();
        if let Some(next) = trimmed.strip_prefix("</script>") {
            rest = next;
            continue;
        }
        if let Some(next) = trimmed.strip_prefix("<|tool_call:end|>") {
            rest = next;
            continue;
        }
        if let Some(next) = trimmed.strip_prefix("message") {
            if next.starts_with(|c: char| c.is_ascii_alphanumeric()) {
                return trimmed;
            }
            rest = next;
            continue;
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            if let Some((_, consumed)) = take_first_tool(trimmed) {
                if consumed == 0 {
                    return trimmed;
                }
                rest = trimmed.get(consumed..).unwrap_or("");
                continue;
            }
        }
        return trimmed;
    }
}

fn one_call(value: &Value) -> std::result::Result<ToolCall, String> {
    let raw: RawCall = serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
    let arguments = if raw.arguments.is_null() {
        Value::Object(Default::default())
    } else {
        raw.arguments
    };
    if !arguments.is_object() {
        return Err("arguments must be a JSON object".into());
    }
    if raw.name.trim().is_empty() {
        return Err("tool name is empty".into());
    }
    Ok(ToolCall {
        name: raw.name,
        arguments,
    })
}

const TOOL_OPENS: &[(&str, &str)] = &[
    ("```serika-tool", "```"),
    ("```serika_tool", "```"),
    ("```tool_call", "```"),
    ("```tool", "```"),
    ("<|tool_call:start|>", "<|tool_call:end|>"),
    ("<tool_call>", "</tool_call>"),
];

fn find_tool_open(text: &str) -> Option<(usize, usize, &'static str)> {
    let mut best: Option<(usize, usize, &'static str)> = None;
    for &(open, close) in TOOL_OPENS {
        if let Some(idx) = text.find(open) {
            let replace = match best {
                None => true,
                Some((at, len, _)) => idx < at || (idx == at && open.len() > len),
            };
            if replace {
                best = Some((idx, open.len(), close));
            }
        }
    }
    best
}

/// A marker that has only partly arrived, held so it is not shown as chat text.
/// A single backtick is inline code, so only a full ``` fence is held, and only
/// `<|` (not a bare `<`) is held for Solar's tool tokens.
fn partial_tool_open(text: &str) -> Option<usize> {
    const MIN_HOLD: &[(&str, usize)] = &[
        ("```serika-tool", 3),
        ("```serika_tool", 3),
        ("```tool_call", 3),
        ("```tool", 3),
        ("<|tool_call:start|>", 2),
        ("<tool_call>", 5),
    ];
    let bytes = text.as_bytes();
    let mut best: Option<usize> = None;
    for &(open, min_len) in MIN_HOLD {
        let open_bytes = open.as_bytes();
        let max = open_bytes.len().saturating_sub(1).min(bytes.len());
        for len in (min_len..=max).rev() {
            if bytes.ends_with(&open_bytes[..len]) {
                let idx = text.len() - len;
                if text.is_char_boundary(idx) {
                    best = Some(best.map_or(idx, |at| at.min(idx)));
                }
                break;
            }
        }
    }
    best
}

/// What the model should see again. Tool tokens stay out of later requests.
pub fn sanitize_for_model(role: &str, content: &str) -> String {
    if role != "assistant" {
        return content.to_string();
    }
    let (visible, _, calls) = extract_reasoning_and_tool_calls(content);
    if visible.trim().is_empty() && calls.iter().any(|call| !call.name.is_empty()) {
        return called_summary(&calls);
    }
    if visible.is_empty() {
        String::new()
    } else {
        visible
    }
}

pub fn called_summary(calls: &[ToolCall]) -> String {
    let parts: Vec<String> = calls
        .iter()
        .filter(|call| !call.name.is_empty())
        .map(|call| {
            let target = ["path", "command", "query", "pattern", "url"].iter().find_map(|key| {
                call.arguments
                    .get(*key)
                    .and_then(|value| value.as_str())
                    .filter(|text| !text.is_empty())
            });
            match target {
                Some(target) => format!("{} {target}", call.name),
                None => call.name.clone(),
            }
        })
        .collect();
    format!("Called {}.", parts.join(", "))
}

/// Streaming filter that routes `<think>...</think>` content to `on_reasoning`
/// and normal content to `on_content` as tokens arrive. Tool-call markup is dropped.
#[derive(Default)]
pub struct ThinkStreamSplitter {
    pending: String,
    in_think: bool,
    hiding: Option<&'static str>,
}

impl ThinkStreamSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(
        &mut self,
        chunk: &str,
        mut on_content: impl FnMut(&str),
        mut on_reasoning: impl FnMut(&str),
    ) {
        self.pending.push_str(chunk);
        loop {
            if let Some(close) = self.hiding {
                if let Some(idx) = self.pending.find(close) {
                    let mut end = idx + close.len();
                    if self.pending[end..].starts_with('\n') {
                        end += 1;
                    }
                    self.pending.replace_range(..end, "");
                    self.hiding = None;
                    continue;
                }
                if self.pending.len() > 64 {
                    let keep = floor_char_boundary(&self.pending, self.pending.len() - 24);
                    self.pending.replace_range(..keep, "");
                }
                break;
            }
            if self.in_think {
                if let Some(close_idx) = find_think_close(&self.pending) {
                    let (idx, tag_len) = close_idx;
                    let thought = &self.pending[..idx];
                    if !thought.is_empty() {
                        on_reasoning(thought);
                    }
                    self.pending.replace_range(..idx + tag_len, "");
                    self.in_think = false;
                    continue;
                }
                // Keep a small tail in case `</think>` is split across chunks
                if self.pending.len() > 24 {
                    let safe_len = floor_char_boundary(&self.pending, self.pending.len() - 20);
                    if safe_len > 0 {
                        let emit_part = self.pending[..safe_len].to_string();
                        self.pending.replace_range(..safe_len, "");
                        on_reasoning(&emit_part);
                    }
                }
                break;
            } else {
                if let Some((idx, open_len, close)) = find_tool_open(&self.pending) {
                    if idx > 0 {
                        let emit_part = self.pending[..idx].to_string();
                        on_content(&emit_part);
                    }
                    self.pending.replace_range(..idx + open_len, "");
                    self.hiding = Some(close);
                    continue;
                }
                if let Some(idx) = partial_tool_open(&self.pending) {
                    if idx > 0 {
                        let emit_part = self.pending[..idx].to_string();
                        self.pending.replace_range(..idx, "");
                        on_content(&emit_part);
                    }
                    break;
                }
                if let Some((idx, open_len, _)) = find_think_open(&self.pending) {
                    let before = &self.pending[..idx];
                    if !before.is_empty() {
                        on_content(before);
                    }
                    self.pending.replace_range(..idx + open_len, "");
                    self.in_think = true;
                    continue;
                }
                if self.pending.contains('<') && self.pending.len() < 24 {
                    break;
                }
                if let Some(lt_idx) = self.pending.rfind('<') {
                    if self.pending.len() - lt_idx < 20 {
                        if lt_idx > 0 {
                            let emit_part = self.pending[..lt_idx].to_string();
                            self.pending.replace_range(..lt_idx, "");
                            on_content(&emit_part);
                        }
                        break;
                    }
                }
                if !self.pending.is_empty() {
                    let emit_part = std::mem::take(&mut self.pending);
                    on_content(&emit_part);
                }
                break;
            }
        }
    }

    pub fn flush(&mut self, mut on_content: impl FnMut(&str), mut on_reasoning: impl FnMut(&str)) {
        if self.pending.is_empty() {
            return;
        }
        if self.hiding.is_some() {
            self.pending.clear();
            self.hiding = None;
            return;
        }
        let rest = std::mem::take(&mut self.pending);
        if self.in_think {
            on_reasoning(&rest);
        } else {
            on_content(&rest);
        }
        self.in_think = false;
    }
}

fn find_think_close(text: &str) -> Option<(usize, usize)> {
    let tags = ["</think>", "</thinking>", "</thought>", "<|think:end|>"];
    let mut best: Option<(usize, usize)> = None;
    for tag in tags {
        if let Some(idx) = find_case_insensitive(text, tag) {
            if best.map(|(b, _)| idx < b).unwrap_or(true) {
                best = Some((idx, tag.len()));
            }
        }
    }
    best
}

fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Solar's trained tool-call tokens. Fenced JSON is parsed first, so a file body
/// that mentions these tokens is left alone.
fn peel_solar_calls(text: &str) -> (String, Vec<ToolCall>) {
    const START: &str = "<|tool_call:start|>";
    const END: &str = "<|tool_call:end|>";
    let mut visible = String::new();
    let mut calls = Vec::new();
    let mut rest = text;
    while let Some(idx) = rest.find(START) {
        visible.push_str(&rest[..idx]);
        let after = &rest[idx + START.len()..];
        if let Some(end) = after.find(END) {
            let body = after[..end].trim();
            if let Some(found) = parse_solar_body(body) {
                calls.extend(found);
            } else {
                calls.push(invalid_tool("unreadable tool call"));
            }
            rest = &after[end + END.len()..];
            if rest.starts_with('\n') {
                rest = &rest[1..];
            }
            continue;
        }
        if let Some((found, consumed)) = take_first_tool(after) {
            calls.extend(found);
            rest = skip_debris(after.get(consumed..).unwrap_or(""));
            continue;
        }
        if let Some((found, consumed)) = take_solar_args(after) {
            let tail = after.get(consumed..).unwrap_or("");
            let has_args = found.iter().any(|call| {
                call.arguments
                    .as_object()
                    .map(|object| !object.is_empty())
                    .unwrap_or(false)
            });
            // A bare tool name followed by a sentence is prose, not a call.
            if has_args || debris_only(tail) {
                calls.extend(found);
                rest = skip_debris(tail);
                continue;
            }
        }
        visible.push_str(&rest[idx..]);
        break;
    }
    visible.push_str(rest);
    (visible, calls)
}

fn parse_solar_body(body: &str) -> Option<Vec<ToolCall>> {
    if let Some((calls, consumed)) = take_first_tool(body) {
        let tail = body.get(consumed..).unwrap_or("");
        if debris_only(tail) {
            return Some(calls);
        }
    }
    let (calls, consumed) = take_solar_args(body)?;
    let tail = body.get(consumed..).unwrap_or("");
    if debris_only(tail) {
        Some(calls)
    } else {
        None
    }
}

/// `<|tool_call:start|>name` then `<|tool_arg:start|>key<|tool_arg:value|>value<|tool_arg:end|>`.
fn take_solar_args(text: &str) -> Option<(Vec<ToolCall>, usize)> {
    let name_end = text.find(['\n', '<']).unwrap_or(text.len());
    let name = text[..name_end].trim();
    if !known_tool(name) {
        return None;
    }
    let mut args = serde_json::Map::new();
    let mut cursor = name_end;
    const ARG: &str = "<|tool_arg:start|>";
    const VAL: &str = "<|tool_arg:value|>";
    const ARG_END: &str = "<|tool_arg:end|>";
    while let Some(rel) = text[cursor..].find(ARG) {
        let between = text[cursor..cursor + rel].trim();
        if !between.is_empty() {
            break;
        }
        let key_at = cursor + rel + ARG.len();
        let key_rel = text.get(key_at..)?.find(VAL)?;
        let key = text[key_at..key_at + key_rel].trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        let val_at = key_at + key_rel + VAL.len();
        let val_rel = text.get(val_at..)?.find(ARG_END)?;
        let raw = &text[val_at..val_at + val_rel];
        args.insert(key.to_string(), solar_value(raw));
        cursor = val_at + val_rel + ARG_END.len();
    }
    Some((
        vec![ToolCall {
            name: name.to_string(),
            arguments: Value::Object(args),
        }],
        cursor,
    ))
}

fn solar_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        if matches!(
            value,
            Value::Number(_) | Value::Bool(_) | Value::Null | Value::Array(_) | Value::String(_)
        ) {
            return value;
        }
    }
    Value::String(raw.to_string())
}

/// True for models that were trained to emit `<|tool_call:start|>` rather than a fence.
pub fn prefers_native_tools(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("solar") || lower.contains("upstage")
}

pub fn tool_instructions() -> &'static str {
    FENCE_INSTRUCTIONS
}

pub fn tool_instructions_for(model: &str) -> &'static str {
    if prefers_native_tools(model) {
        SOLAR_INSTRUCTIONS
    } else {
        FENCE_INSTRUCTIONS
    }
}

const FENCE_INSTRUCTIONS: &str = r#"You are Serika Code, a coding agent in the user's project. A local host runs tools for you and returns the result. You then continue until the task is done.

How to reply:
- Start with a short <think>...</think> block: what was asked, what you know, and the one next step.
- Close </think> before a tool call. A tool call inside the think block does not run.
- If work remains, call the tool in this same reply. Copy this shape. Put a real line break before the closing fence:

```serika-tool
{"name":"read_file","arguments":{"path":"src/lib.rs"}}
```

- One JSON object per fence. Escape quotes and newlines inside strings. Several fences in one reply are fine.
- A long file is a short write_file, then replace_in_file for each next piece.
- Wait for the tool result before saying a file or a command changed.
- After a result, call the next tool, or answer in Markdown with no tool fence.
- Do the step in this reply. Announcing it does not run it.

Tools:
- list_dir {"path":".","depth":2}
- read_file {"path":"src/lib.rs","offset":1,"limit":400}
- search_text {"query":"ticket","path":".","regex":false,"max_results":40}
- search_files {"pattern":"*ticket*"}
- web_search {"query":"rust async drop","limit":5}
- write_file {"path":"src/new.rs","content":"..."}
- replace_in_file {"path":"src/lib.rs","search":"exact existing text","replace":"new text","all":false}
- apply_patch {"patch":"--- a/file\n+++ b/file\n@@ ..."}
- delete_file {"path":"src/old.rs"}
- move_file {"from":"a.rs","to":"b.rs"}
- run_command {"command":"cargo test","timeout_secs":120}
- git_status {}
- git_diff {"path":"src/lib.rs"}
- git_log {"limit":10}
- git_commit {"message":"why this change","paths":["src/lib.rs"]}

run_command runs in the shell described in the paragraph after these instructions. Copy the commands there. Use read_file, list_dir, and search_text for files. Use run_command for programs, tests, and builds.

web_search uses OpenSERP. It returns titles, links, snippets, and the text of the top page. Use it for documentation, errors, and anything that changes. browser_open is for a page the user should see.

Browser (a real browser with JavaScript; the user watches it in a panel):
- browser_open {"url":"https://example.com"} (a plain phrase searches the web)
- browser_snapshot {} returns the page text and numbered interactive elements
- browser_click {"id":3} clicks element 3 from the latest snapshot
- browser_type {"id":2,"text":"hello","submit":true} types into element 2 (omit id to type into the focused field)
- browser_press {"key":"Enter"} (Enter, Tab, Escape, Backspace, ArrowDown, ArrowUp, PageDown, PageUp, Home, End)
- browser_scroll {"amount":600,"direction":"down"}
- browser_back {}
- browser_new_tab {"url":"https://example.com"} opens a tab (url optional); links that open a new window become tabs too
- browser_switch_tab {"tab":2} shows another tab by its number in the tab list
Every browser tool returns a fresh snapshot. Use it to read documentation, check a running dev server, or follow links. Element numbers change after each action, so use the latest ones.

search must be copied exactly from the file, including whitespace. Do not commit, push, reset, or delete unless the user asked. git_commit only stages the paths you list."#;

const SOLAR_INSTRUCTIONS: &str = r#"You are Serika Code, a coding agent in the user's project. A local host runs tools for you and returns the result. You then continue until the task is done.

How to reply:
- A short <think>...</think> block is optional. Close it before the tool call. A tool call inside the think block does not run.
- Call a tool with these tokens. The host runs this shape:

<|tool_call:start|>read_file
<|tool_arg:start|>path<|tool_arg:value|>src/lib.rs<|tool_arg:end|>
<|tool_call:end|>

- The line after the start token is the tool name from the list below. Each argument is one argument line. End the call with the end token.
- Send the call in this same reply. Announcing a step does not run it.
- One tool per block. Several blocks in one reply are fine.
- A long file is a short write_file, then replace_in_file for each next piece. The file text goes in the value.
- Wait for the tool result before saying a file or a command changed.
- After a result, call the next tool, or answer in Markdown with no tool call.

Tools and their argument names:
- list_dir: path, depth
- read_file: path, offset, limit
- search_text: query, path, regex, max_results
- search_files: pattern
- web_search: query, limit, extract, engine
- write_file: path, content
- replace_in_file: path, search, replace, all
- apply_patch: patch
- delete_file: path
- move_file: from, to
- run_command: command, timeout_secs
- git_status
- git_diff: path
- git_log: limit
- git_commit: message, paths

run_command runs in the shell described in the paragraph after these instructions. Copy the commands there. Use read_file, list_dir, and search_text for files.

web_search uses OpenSERP. It returns titles, links, snippets, and the text of the top page. Use it for documentation, errors, and anything that changes. browser_open is for a page the user should see.

Browser tools (a real browser; the user watches it):
- browser_open: url (a plain phrase searches the web)
- browser_snapshot (no arguments; returns numbered elements)
- browser_click: id
- browser_type: id, text, submit
- browser_press: key (Enter, Tab, Escape, Backspace, ArrowDown, ArrowUp, PageDown, PageUp, Home, End)
- browser_scroll: amount, direction
- browser_back
- browser_new_tab: url
- browser_switch_tab: tab
Every browser tool returns a fresh snapshot. Element numbers change after each action, so use the latest ones.

The search text for replace_in_file must be copied exactly from the file, including whitespace. Do not commit, push, reset, or delete unless the user asked. git_commit only stages the paths you list."#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_calls_and_keeps_prose() {
        let text = "<think>Check a.rs first.</think>\nI'll read it.\n```serika-tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.rs\"}}\n```\nThen I will edit.";
        let (visible, reasoning, calls) = extract_reasoning_and_tool_calls(text);
        assert_eq!(reasoning, "Check a.rs first.");
        assert!(visible.contains("I'll read it."));
        assert!(visible.contains("Then I will edit."));
        assert!(!visible.contains("read_file"));
        assert!(!visible.contains("<think>"));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments["path"], "a.rs");
    }

    #[test]
    fn accepts_an_array_and_rejects_garbage() {
        let text = "```serika-tool\n[{\"tool\":\"git_status\",\"input\":{}}]\n```";
        let (_, calls) = extract_tool_calls(text);
        assert_eq!(calls[0].name, "git_status");
        let (_, bad) = extract_tool_calls("```serika-tool\nnot-json\n```");
        assert!(bad[0].name.is_empty());
    }

    #[test]
    fn accepts_a_tool_call_that_ends_with_a_literal_newline() {
        let text = "```serika-tool\n{\"name\":\"write_file\",\"arguments\":{\"path\":\"index.html\",\"content\":\"<h1>fish</h1>\\n\"}}\\n\n```";
        let (visible, calls) = extract_tool_calls(text);
        assert!(visible.is_empty());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "write_file");
        assert_eq!(calls[0].arguments["path"], "index.html");
        assert_eq!(calls[0].arguments["content"], "<h1>fish</h1>\n");
        let (_, bad) = extract_tool_calls(
            "```serika-tool\n{\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}} leftover\n```",
        );
        assert!(bad[0].name.is_empty());
    }

    #[test]
    fn reads_a_tool_call_the_model_did_not_fence() {
        let text = "Let me check the file:<|tool_call:start|>serika-tool\n{\"name\":\"run_command\",\"arguments\":{\"command\":\"Get-Content index.html\"}} message\n{\"name\":\"run_command\",\"arguments\":{\"command\":\"Get-Content index.html\"}}\n</script>\n</script>";
        let (visible, calls) = extract_tool_calls(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "run_command");
        assert_eq!(calls[0].arguments["command"], "Get-Content index.html");
        assert!(!visible.contains("</script>"));
        assert!(visible.contains("Let me check the file:"));

        let open = "```serika-tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"index.html\"}}";
        let (_, calls) = extract_tool_calls(open);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
    }

    #[test]
    fn reads_solars_own_tool_call() {
        let text = "<|tool_call:start|>run_command\n<|tool_arg:start|>command<|tool_arg:value|>Get-Content -Raw index.html<|tool_arg:end|>\n<|tool_arg:start|>timeout_secs<|tool_arg:value|>30<|tool_arg:end|>\n<|tool_call:end|>";
        let (visible, calls) = extract_tool_calls(text);
        assert!(visible.is_empty(), "{visible}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "run_command");
        assert_eq!(calls[0].arguments["command"], "Get-Content -Raw index.html");
        assert_eq!(calls[0].arguments["timeout_secs"], 30);
    }

    #[test]
    fn reads_a_tool_call_inside_an_unclosed_think_block() {
        let text = "<think>next:\n```serika-tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.rs\"}}\n```";
        let (visible, reasoning, calls) = extract_reasoning_and_tool_calls(text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments["path"], "a.rs");
        assert!(!reasoning.contains("read_file"));
        assert!(visible.is_empty());
    }

    #[test]
    fn each_model_is_shown_the_format_it_emits() {
        let solar = tool_instructions_for("upstage/solar-mini4");
        assert!(solar.contains("<|tool_call:start|>read_file"));
        assert!(solar.contains("shell described in the paragraph"));
        assert!(!solar.contains("```serika-tool"));
        let other = tool_instructions_for("openai/gpt");
        assert!(other.contains("```serika-tool"));
        assert!(other.contains("shell described in the paragraph"));
        assert!(other.contains("web_search"));
        assert!(solar.contains("web_search"));
        assert!(!other.contains("<|tool_call"));
        assert!(prefers_native_tools("Upstage/Solar-Mini4"));
        assert!(!prefers_native_tools("claude-sonnet"));
    }

    #[test]
    fn tool_tokens_are_not_repeated_to_the_model() {
        let raw = "<|tool_call:start|>read_file\n<|tool_arg:start|>path<|tool_arg:value|>index.html<|tool_arg:end|>\n<|tool_call:end|>";
        let clean = sanitize_for_model("assistant", raw);
        assert!(!clean.contains("<|"));
        assert_eq!(clean, "Called read_file index.html.");
        let prose = sanitize_for_model("assistant", "The page is ready.");
        assert_eq!(prose, "The page is ready.");
    }

    #[test]
    fn the_stream_hides_a_tool_call() {
        let mut splitter = ThinkStreamSplitter::new();
        let mut content = String::new();
        let raw = "Let me read.\n<|tool_call:start|>read_file\n<|tool_arg:start|>path<|tool_arg:value|>index.html<|tool_arg:end|>\n<|tool_call:end|>\nNext.";
        for ch in raw.chars() {
            let piece = ch.to_string();
            splitter.feed(&piece, |c| content.push_str(c), |_| {});
        }
        splitter.flush(|c| content.push_str(c), |_| {});
        assert!(content.contains("Let me read."));
        assert!(content.contains("Next."));
        assert!(!content.contains("tool_call"));
        assert!(!content.contains("index.html"));
    }

    #[test]
    fn streaming_keeps_inline_code_intact() {
        let mut splitter = ThinkStreamSplitter::new();
        let mut content = String::new();
        for ch in "use `Get-Content` here".chars() {
            let piece = ch.to_string();
            splitter.feed(&piece, |c| content.push_str(c), |_| {});
        }
        splitter.flush(|c| content.push_str(c), |_| {});
        assert_eq!(content, "use `Get-Content` here");
    }

    #[test]
    fn splits_streaming_think_tags() {
        let mut splitter = ThinkStreamSplitter::new();
        let mut content = String::new();
        let mut reasoning = String::new();
        for chunk in ["<thi", "nk>Step 1: ", "search files</th", "ink>Hello ", "world!"] {
            splitter.feed(
                chunk,
                |c| content.push_str(c),
                |r| reasoning.push_str(r),
            );
        }
        splitter.flush(|c| content.push_str(c), |r| reasoning.push_str(r));
        assert_eq!(reasoning, "Step 1: search files");
        assert_eq!(content, "Hello world!");
    }
}
