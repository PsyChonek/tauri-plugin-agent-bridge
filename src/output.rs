//! Helpers that keep tool responses small.
//!
//! Every response passes through a global byte cap (see
//! [`crate::Builder::max_response_bytes`]). Design tools to return a summary
//! first and details on request, and page long lists with [`Page`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::tool::{ToolError, ToolResult};

/// The text a tool sends back to the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    text: String,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }

    /// Compact (not pretty-printed) JSON, which costs the model fewer tokens.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self, ToolError> {
        serde_json::to_string(value)
            .map(Self::text)
            .map_err(|error| ToolError::new(format!("Failed to encode the result: {error}")))
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn into_string(self) -> String {
        self.text
    }
}

/// Return plain text from a handler: `text(format!("{count} jobs failed"))`.
pub fn text(text: impl Into<String>) -> ToolResult {
    Ok(ToolOutput::text(text))
}

/// Return compact JSON from a handler: `json(&summary)`.
pub fn json<T: Serialize + ?Sized>(value: &T) -> ToolResult {
    ToolOutput::json(value)
}

/// Paging arguments. Embed them in a tool's args with `#[serde(flatten)]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageArgs {
    /// Cursor from the previous response's next_cursor. Omit it for the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Maximum number of items to return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl PageArgs {
    /// The item offset encoded in the cursor, or 0 without a cursor.
    pub fn offset(&self) -> Result<usize, ToolError> {
        match self.cursor.as_deref() {
            None | Some("") => Ok(0),
            Some(cursor) => cursor.parse().map_err(|_| {
                ToolError::new(format!(
                    "Invalid cursor {cursor:?}. Pass next_cursor from the previous response unchanged, or omit it to start over."
                ))
            }),
        }
    }

    /// The requested limit, defaulting to `default` and clamped to `1..=max`.
    pub fn limit_or(&self, default: usize, max: usize) -> usize {
        self.limit.unwrap_or(default).clamp(1, max.max(1))
    }
}

/// One page of a longer list.
///
/// `next_cursor` is `null` on the last page. The agent passes it back as
/// `cursor` to get the next page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub next_cursor: Option<String>,
}

impl<T> Page<T> {
    pub fn new(items: Vec<T>, total: usize, next_cursor: Option<String>) -> Self {
        Self {
            items,
            total,
            next_cursor,
        }
    }

    /// Cut one page out of the full list.
    pub fn from_vec(all: Vec<T>, offset: usize, limit: usize) -> Self {
        let total = all.len();
        let items: Vec<T> = all.into_iter().skip(offset).take(limit).collect();
        Self::from_window(items, offset, total)
    }

    /// Wrap a page that was already fetched with `offset` (for example by a SQL query).
    pub fn from_window(items: Vec<T>, offset: usize, total: usize) -> Self {
        let end = offset + items.len();
        let next_cursor = (end < total && !items.is_empty()).then(|| end.to_string());
        Self {
            items,
            total,
            next_cursor,
        }
    }
}

/// Cut `text` so the result, including the notice, is at most `cap` bytes.
pub(crate) fn apply_byte_cap(text: String, cap: usize) -> String {
    if text.len() <= cap {
        return text;
    }
    let notice = format!(
        "\n\n[Output truncated: the full result was {} bytes and the limit is {cap} bytes. \
         Narrow the request (filters, a shorter time range, fewer fields) or request a smaller page with limit and cursor.]",
        text.len()
    );
    let mut keep = cap.saturating_sub(notice.len());
    while !text.is_char_boundary(keep) {
        keep -= 1;
    }
    let mut truncated = text;
    truncated.truncate(keep);
    truncated.push_str(&notice);
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_from_vec_slices_and_sets_the_cursor() {
        let page = Page::from_vec((0..10).collect(), 0, 4);
        assert_eq!(page.items, vec![0, 1, 2, 3]);
        assert_eq!(page.total, 10);
        assert_eq!(page.next_cursor.as_deref(), Some("4"));

        let last = Page::from_vec((0..10).collect(), 8, 4);
        assert_eq!(last.items, vec![8, 9]);
        assert_eq!(last.next_cursor, None);

        let past_end = Page::from_vec((0..10).collect::<Vec<i32>>(), 20, 4);
        assert!(past_end.items.is_empty());
        assert_eq!(past_end.next_cursor, None);
    }

    #[test]
    fn page_serializes_with_explicit_null_cursor() {
        let page = Page::from_window(vec!["a"], 0, 1);
        assert_eq!(
            serde_json::to_value(&page).unwrap(),
            json!({"items": ["a"], "total": 1, "next_cursor": null})
        );
    }

    #[test]
    fn page_args_round_trip_the_cursor() {
        let first = PageArgs::default();
        assert_eq!(first.offset(), Ok(0));
        assert_eq!(first.limit_or(50, 200), 50);

        let page = Page::from_vec((0..100).collect::<Vec<_>>(), 0, 50);
        let next = PageArgs {
            cursor: page.next_cursor,
            limit: Some(1000),
        };
        assert_eq!(next.offset(), Ok(50));
        assert_eq!(next.limit_or(50, 200), 200);

        let zero = PageArgs {
            cursor: None,
            limit: Some(0),
        };
        assert_eq!(zero.limit_or(50, 200), 1);

        let bad = PageArgs {
            cursor: Some("abc".into()),
            limit: None,
        };
        assert!(bad
            .offset()
            .unwrap_err()
            .message()
            .contains("Invalid cursor"));
    }

    #[test]
    fn byte_cap_leaves_small_output_alone() {
        assert_eq!(apply_byte_cap("short".into(), 100), "short");
    }

    #[test]
    fn byte_cap_truncates_with_a_notice() {
        let capped = apply_byte_cap("x".repeat(5000), 1000);
        assert!(capped.len() <= 1000);
        assert!(capped.starts_with("xxx"));
        assert!(capped.contains("Output truncated"));
        assert!(capped.contains("5000 bytes"));
    }

    #[test]
    fn byte_cap_respects_char_boundaries() {
        let capped = apply_byte_cap("\u{17e}".repeat(1000), 501);
        assert!(capped.len() <= 501);
        assert!(capped.contains("Output truncated"));
    }

    #[test]
    fn json_output_is_compact() {
        let output = ToolOutput::json(&json!({"a": [1, 2]})).unwrap();
        assert_eq!(output.as_str(), r#"{"a":[1,2]}"#);
    }
}
