//! A small Markdown → Atlassian Document Format converter for comment and worklog bodies, and
//! an ADF → plain text reader for issue descriptions (research `jira-cloud-api.md` §4).
//!
//! Supported Markdown: paragraphs (blank-line separated, single newlines become `hardBreak`),
//! fenced code blocks, `-` / `*` bullet lists, inline `` `code` ``, `**bold**`, `*emphasis*`
//! and `[label](https://url)` links. Everything else is kept as literal text, so the output is
//! always a valid ADF document: every node has a `type`, block nodes carry `content`, text
//! nodes are non-empty and only the root has `version`.

use serde_json::{Value, json};

/// Convert Markdown-lite text into an ADF `doc`.
#[must_use]
pub fn markdown_to_adf(text: &str) -> Value {
    let mut blocks = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut list: Vec<String> = Vec::new();
    let mut code: Option<(Option<String>, Vec<String>)> = None;

    let flush_para = |para: &mut Vec<String>, blocks: &mut Vec<Value>| {
        if !para.is_empty() {
            blocks.push(paragraph(&para.join("\n")));
            para.clear();
        }
    };
    let flush_list = |list: &mut Vec<String>, blocks: &mut Vec<Value>| {
        if !list.is_empty() {
            let items: Vec<Value> = list
                .iter()
                .map(|i| json!({"type": "listItem", "content": [paragraph(i)]}))
                .collect();
            blocks.push(json!({"type": "bulletList", "content": items}));
            list.clear();
        }
    };

    for line in text.lines() {
        if let Some((lang, body)) = code.as_mut() {
            if line.trim_start().starts_with("```") {
                let text = body.join("\n");
                let content = if text.is_empty() {
                    json!([])
                } else {
                    json!([{"type": "text", "text": text}])
                };
                let mut node = json!({"type": "codeBlock", "content": content});
                if let Some(l) = lang.take() {
                    node["attrs"] = json!({"language": l});
                }
                blocks.push(node);
                code = None;
            } else {
                body.push(line.to_owned());
            }
            continue;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("```") {
            flush_para(&mut para, &mut blocks);
            flush_list(&mut list, &mut blocks);
            let lang = rest.trim();
            code = Some(((!lang.is_empty()).then(|| lang.to_owned()), Vec::new()));
            continue;
        }
        if trimmed.is_empty() {
            flush_para(&mut para, &mut blocks);
            flush_list(&mut list, &mut blocks);
            continue;
        }
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_para(&mut para, &mut blocks);
            list.push(item.trim().to_owned());
            continue;
        }
        flush_list(&mut list, &mut blocks);
        para.push(trimmed.to_owned());
    }
    if let Some((lang, body)) = code {
        // Unterminated fence: keep it as a code block.
        let text = body.join("\n");
        let mut node = json!({"type": "codeBlock", "content": if text.is_empty() { json!([]) } else { json!([{"type": "text", "text": text}]) }});
        if let Some(l) = lang {
            node["attrs"] = json!({"language": l});
        }
        blocks.push(node);
    }
    flush_para(&mut para, &mut blocks);
    flush_list(&mut list, &mut blocks);
    if blocks.is_empty() {
        blocks.push(json!({"type": "paragraph", "content": []}));
    }
    json!({"type": "doc", "version": 1, "content": blocks})
}

fn paragraph(text: &str) -> Value {
    let mut content = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            content.push(json!({"type": "hardBreak"}));
        }
        content.extend(inline(line));
    }
    json!({"type": "paragraph", "content": content})
}

fn text_node(text: &str, marks: &[Value]) -> Option<Value> {
    if text.is_empty() {
        return None;
    }
    let mut node = json!({"type": "text", "text": text});
    if !marks.is_empty() {
        node["marks"] = Value::Array(marks.to_vec());
    }
    Some(node)
}

/// Inline Markdown: `code`, **strong**, *em*, [label](url).
fn inline(line: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = line;
    let flush = |plain: &mut String, out: &mut Vec<Value>| {
        out.extend(text_node(plain, &[]));
        plain.clear();
    };
    while let Some(c) = rest.chars().next() {
        if c == '`'
            && let Some(end) = rest[1..].find('`')
            && end > 0
        {
            flush(&mut plain, &mut out);
            out.extend(text_node(&rest[1..=end], &[json!({"type": "code"})]));
            rest = &rest[end + 2..];
            continue;
        }
        if rest.starts_with("**")
            && let Some(end) = rest[2..].find("**")
            && end > 0
        {
            flush(&mut plain, &mut out);
            out.extend(text_node(&rest[2..2 + end], &[json!({"type": "strong"})]));
            rest = &rest[end + 4..];
            continue;
        }
        if c == '*'
            && let Some(end) = rest[1..].find('*')
            && end > 0
            && !rest[1..].starts_with(' ')
        {
            flush(&mut plain, &mut out);
            out.extend(text_node(&rest[1..=end], &[json!({"type": "em"})]));
            rest = &rest[end + 2..];
            continue;
        }
        if c == '['
            && let Some(close) = rest.find("](")
            && let Some(end) = rest[close + 2..].find(')')
        {
            let label = &rest[1..close];
            let href = &rest[close + 2..close + 2 + end];
            if !label.is_empty() && (href.starts_with("https://") || href.starts_with("http://")) {
                flush(&mut plain, &mut out);
                out.extend(text_node(
                    label,
                    &[json!({"type": "link", "attrs": {"href": href}})],
                ));
                rest = &rest[close + 3 + end..];
                continue;
            }
        }
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut plain, &mut out);
    out
}

/// Plain text of an ADF document (descriptions); `null` / non-ADF values give `""`.
#[must_use]
pub fn adf_to_text(doc: &Value) -> String {
    let mut out = String::new();
    walk(doc, &mut out, false);
    out.trim().to_owned()
}

fn walk(node: &Value, out: &mut String, in_list: bool) {
    match node {
        Value::String(s) => out.push_str(s),
        Value::Object(o) => {
            let kind = o.get("type").and_then(Value::as_str).unwrap_or_default();
            match kind {
                "text" => out.push_str(o.get("text").and_then(Value::as_str).unwrap_or_default()),
                "hardBreak" => out.push('\n'),
                "mention" | "emoji" => out.push_str(
                    o.get("attrs")
                        .and_then(|a| a.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                ),
                _ => {}
            }
            if let Some(children) = o.get("content").and_then(Value::as_array) {
                if kind == "listItem" {
                    out.push_str("- ");
                }
                let nested = in_list || kind == "listItem";
                for child in children {
                    walk(child, out, nested);
                }
            }
            if (in_list && kind == "paragraph") || kind == "bulletList" || kind == "orderedList" {
                out.push('\n');
            } else if matches!(
                kind,
                "paragraph" | "heading" | "codeBlock" | "blockquote" | "rule"
            ) {
                out.push_str("\n\n");
            } else if kind == "listItem" && !out.ends_with('\n') {
                out.push('\n');
            }
        }
        _ => {}
    }
}

/// Structural ADF check used by tests: `doc` root with `version: 1`, a `type` on every node,
/// `content` arrays on block nodes, non-empty text and no `version` below the root.
pub fn validate_adf(doc: &Value) -> Result<(), String> {
    if doc["type"] != "doc" || doc["version"] != 1 {
        return Err("root must be {type: doc, version: 1}".into());
    }
    let content = doc["content"].as_array().ok_or("doc needs content")?;
    for n in content {
        check(n, 1)?;
    }
    Ok(())
}

fn check(node: &Value, depth: usize) -> Result<(), String> {
    let kind = node["type"]
        .as_str()
        .ok_or_else(|| format!("node without type at depth {depth}"))?;
    if node.get("version").is_some() {
        return Err(format!("`version` on non-root node {kind}"));
    }
    match kind {
        "text" => {
            if node["text"].as_str().is_none_or(str::is_empty) {
                return Err("empty text node".into());
            }
            if let Some(marks) = node.get("marks") {
                for m in marks.as_array().ok_or("marks must be an array")? {
                    m["type"].as_str().ok_or("mark without type")?;
                }
            }
        }
        "hardBreak" => {}
        "paragraph" | "codeBlock" | "bulletList" | "listItem" => {
            let content = node["content"]
                .as_array()
                .ok_or_else(|| format!("{kind} needs content"))?;
            for c in content {
                check(c, depth + 1)?;
            }
        }
        other => return Err(format!("unexpected node type {other}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_markdown_lite_into_valid_adf() {
        let md = "Done in **Muster**, see [the PR](https://example.com/pr/1).\nNext line with `code`.\n\n- one\n- *two*\n\n```rust\nfn main() {}\n```";
        let doc = markdown_to_adf(md);
        validate_adf(&doc).unwrap();
        let blocks = doc["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "paragraph");
        let p = blocks[0]["content"].as_array().unwrap();
        assert!(p.iter().any(|n| n["marks"][0]["type"] == "strong"));
        assert!(
            p.iter()
                .any(|n| n["marks"][0]["attrs"]["href"] == "https://example.com/pr/1")
        );
        assert!(p.iter().any(|n| n["type"] == "hardBreak"));
        assert!(p.iter().any(|n| n["marks"][0]["type"] == "code"));
        assert_eq!(blocks[1]["type"], "bulletList");
        assert_eq!(blocks[2]["type"], "codeBlock");
        assert_eq!(blocks[2]["attrs"]["language"], "rust");
        assert_eq!(blocks[2]["content"][0]["text"], "fn main() {}");
    }

    #[test]
    fn minimal_and_edge_inputs_stay_valid() {
        for md in [
            "",
            "plain",
            "**",
            "a ` b",
            "[x](javascript:alert)",
            "```",
            "* ",
            "日本語 *強調*",
        ] {
            let doc = markdown_to_adf(md);
            validate_adf(&doc).unwrap_or_else(|e| panic!("{md:?}: {e}"));
        }
        assert_eq!(
            markdown_to_adf("Done in Muster"),
            json!({"type":"doc","version":1,"content":[{"type":"paragraph","content":[{"type":"text","text":"Done in Muster"}]}]})
        );
    }

    #[test]
    fn reads_description_text() {
        let doc = markdown_to_adf("Hello **world**\n\n- a\n- b");
        assert_eq!(adf_to_text(&doc), "Hello world\n\n- a\n- b");
        assert_eq!(adf_to_text(&Value::Null), "");
    }
}
