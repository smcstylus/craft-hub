// Craft Hub – minimal JSON/JSONC property editor.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Small, bounded JSON/JSONC editor. Only the selected property is spliced;
//! unrelated whitespace, comments, numeric spelling and keys remain untouched.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::ops::Range;

pub(super) struct Document {
    pub text: String,
    clean: Vec<u8>,
    tokens: Vec<u8>,
    pub value: Value,
}

struct Field {
    key: String,
    start: usize,
    value: Range<usize>,
    comma: Option<usize>,
}

impl Document {
    pub fn parse(text: String, comments: bool) -> Result<Self> {
        let text = if text.trim().is_empty() {
            "{}\n".into()
        } else {
            text
        };
        let mut clean = text.as_bytes().to_vec();
        let mut i = 0;
        while i < clean.len() {
            match clean[i] {
                b'"' => i = string_end(&clean, i)?,
                b'/' if comments && clean.get(i + 1) == Some(&b'/') => {
                    while i < clean.len() && clean[i] != b'\n' {
                        clean[i] = b' ';
                        i += 1;
                    }
                }
                b'/' if comments && clean.get(i + 1) == Some(&b'*') => {
                    let start = i;
                    i += 2;
                    while i + 1 < clean.len() && &clean[i..i + 2] != b"*/" {
                        i += 1;
                    }
                    ensure!(i + 1 < clean.len(), "Unterminated JSONC comment");
                    i += 2;
                    for b in &mut clean[start..i] {
                        if *b != b'\n' && *b != b'\r' {
                            *b = b' ';
                        }
                    }
                }
                _ => i += 1,
            }
        }
        let tokens = clean.clone();
        // JSONC permits trailing commas. Keep byte offsets aligned with source.
        if comments {
            i = 0;
            while i < clean.len() {
                if clean[i] == b'"' {
                    i = string_end(&clean, i)?;
                    continue;
                }
                if clean[i] == b','
                    && matches!(clean.get(skip_space(&clean, i + 1)), Some(b'}' | b']'))
                {
                    clean[i] = b' ';
                }
                i += 1;
            }
        }
        let value: Value =
            serde_json::from_slice(&clean).context("Invalid JSON settings; left unchanged")?;
        ensure!(value.is_object(), "Settings must be a JSON object");
        let doc = Self {
            text,
            clean,
            tokens,
            value,
        };
        doc.fields(skip_space(&doc.clean, 0))?;
        Ok(doc)
    }

    fn fields(&self, start: usize) -> Result<Vec<Field>> {
        ensure!(
            self.clean.get(start) == Some(&b'{'),
            "MCP settings must be an object"
        );
        let mut fields = Vec::new();
        let mut names = BTreeSet::new();
        let mut i = skip_space(&self.clean, start + 1);
        while self.clean.get(i) != Some(&b'}') {
            let key_end = string_end(&self.clean, i)?;
            let key: String = serde_json::from_slice(&self.clean[i..key_end])?;
            ensure!(
                names.insert(key.clone()),
                "Duplicate settings key; left unchanged"
            );
            let colon = skip_space(&self.clean, key_end);
            ensure!(self.clean.get(colon) == Some(&b':'), "Missing JSON colon");
            let value_start = skip_space(&self.clean, colon + 1);
            let mut stream = serde_json::Deserializer::from_slice(&self.clean[value_start..])
                .into_iter::<Value>();
            stream.next().context("Missing JSON value")??;
            let value_end = value_start + stream.byte_offset();
            let end = skip_space(&self.clean, value_end);
            let comma = (self.clean.get(end) == Some(&b',')).then_some(end);
            fields.push(Field {
                key,
                start: i,
                value: value_start..value_end,
                comma,
            });
            i = if comma.is_some() {
                skip_space(&self.clean, end + 1)
            } else {
                end
            };
            ensure!(
                comma.is_some() || self.clean.get(i) == Some(&b'}'),
                "Invalid JSON object"
            );
        }
        Ok(fields)
    }

    pub fn entry(&self, container: &str, id: &str) -> Result<Option<&Value>> {
        let root = self.fields(skip_space(&self.clean, 0))?;
        if let Some(field) = root.iter().find(|f| f.key == container) {
            let entries = self.fields(field.value.start)?;
            if let Some(entry) = entries.iter().find(|f| f.key == id) {
                self.fields(entry.value.start)?;
            }
        }
        Ok(self.value.get(container).and_then(|v| v.get(id)))
    }

    pub fn edit(&self, container: &str, id: &str, entry: Option<&Value>) -> Result<String> {
        let root = skip_space(&self.clean, 0);
        let fields = self.fields(root)?;
        let Some(group) = fields.iter().find(|f| f.key == container) else {
            let Some(entry) = entry else {
                return Ok(self.text.clone());
            };
            return self.splice(root, container, Some(&serde_json::json!({id:entry})));
        };
        self.splice(group.value.start, id, entry)
    }

    fn splice(&self, start: usize, key: &str, entry: Option<&Value>) -> Result<String> {
        let fields = self.fields(start)?;
        let mut text = self.text.clone();
        if let Some((index, field)) = fields.iter().enumerate().find(|(_, f)| f.key == key) {
            if let Some(entry) = entry {
                text.replace_range(field.value.clone(), &serde_json::to_string(entry)?);
            } else {
                let begin = if field.comma.is_none() && index > 0 {
                    fields[index - 1].comma.context("Missing separator")?
                } else {
                    field.start
                };
                // Also remove a JSONC trailing comma if this is the final field.
                let tail = skip_space(&self.tokens, field.value.end);
                let end = field.comma.map(|p| p + 1).unwrap_or_else(|| {
                    if self.tokens.get(tail) == Some(&b',') {
                        tail + 1
                    } else {
                        field.value.end
                    }
                });
                text.replace_range(begin..end, "");
            }
        } else if let Some(entry) = entry {
            // Insert first, preserving all existing property text/comments.
            let separator = if fields.is_empty() { "" } else { "," };
            text.insert_str(
                start + 1,
                &format!(
                    "\n  {}: {}{separator}\n",
                    serde_json::to_string(key)?,
                    serde_json::to_string(entry)?
                ),
            );
        }
        Ok(text)
    }
}

fn skip_space(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn string_end(bytes: &[u8], start: usize) -> Result<usize> {
    ensure!(bytes.get(start) == Some(&b'"'), "Expected JSON string");
    let mut i = start + 1;
    while let Some(b) = bytes.get(i) {
        match b {
            b'"' => return Ok(i + 1),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    anyhow::bail!("Unterminated JSON string")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_edits_preserve_comments_and_other_settings() -> Result<()> {
        let original = "{\n // user comment\n \"model\": 1e2,\n \"mcp\": {\"other\": {\"url\": \"https://example.test//path\"},},\n}\n";
        let doc = Document::parse(original.into(), true)?;
        let added = doc.edit(
            "mcp",
            "craft-hub",
            Some(&serde_json::json!({"command":["/app","mcp"]})),
        )?;
        assert!(added.contains("// user comment\n \"model\": 1e2"));
        let doc = Document::parse(added, true)?;
        let removed = doc.edit("mcp", "craft-hub", None)?;
        assert_eq!(
            Document::parse(removed, true)?.value,
            Document::parse(original.into(), true)?.value
        );
        for text in [
            r#"{"mcp":{"a":1,"a":2}}"#,
            r#"{"mcp":{},"mcp":{}}"#,
            r#"{"mcp":[]}"#,
        ] {
            assert!(
                Document::parse(text.into(), true)
                    .and_then(|d| d.edit("mcp", "a", None))
                    .is_err()
            );
        }
        Ok(())
    }
    #[test]
    fn removal_handles_first_middle_last_and_trailing_comma() -> Result<()> {
        for text in [
            r#"{"mcp":{"a":1,"b":2,"c":3}}"#,
            r#"{"mcp":{"a":1,"b":2,"c":3,}}"#,
        ] {
            for id in ["a", "b", "c"] {
                let doc = Document::parse(text.into(), true)?;
                let mut expected = doc.value.clone();
                expected["mcp"].as_object_mut().unwrap().remove(id);
                assert_eq!(
                    Document::parse(doc.edit("mcp", id, None)?, true)?.value,
                    expected
                );
            }
        }
        let doc = Document::parse(r#"{"mcp":{"a":1,}}"#.into(), true)?;
        assert!(
            Document::parse(doc.edit("mcp", "a", None)?, true)?.value["mcp"]
                .as_object()
                .unwrap()
                .is_empty()
        );
        Ok(())
    }
}
