use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Git notes ref prefix for named code review sessions.
pub const REVIEW_NOTES_REF_PREFIX: &str = "refs/notes/review/";
/// Git notes ref suffix for named code review sessions.
pub const REVIEW_NOTES_REF_SUFFIX: &str = ".json";
/// Current review note payload schema version.
pub const REVIEW_NOTE_VERSION: u32 = 1;
/// Maximum character length of `selectedText` stored on write.
pub const MAX_SELECTED_TEXT_CHARS: usize = 400;
/// Fallback author name when neither CLI flag nor git `user.name` is set.
pub const DEFAULT_REVIEW_AUTHOR: &str = "GitScope User";

/// Diff pane side to which a review comment applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewCommentSide {
    Original,
    #[default]
    Modified,
}

impl ReviewCommentSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Modified => "modified",
        }
    }
}

impl fmt::Display for ReviewCommentSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewCommentSide {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "original" | "orig" | "left" | "before" => Ok(Self::Original),
            "modified" | "mod" | "right" | "after" => Ok(Self::Modified),
            other => Err(format!(
                "invalid side '{other}' (expected 'original' or 'modified')"
            )),
        }
    }
}

/// A single code review comment conforming to `code-review.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    /// Unique identifier (UUID v4) for this comment within the session.
    pub id: String,
    /// Normalized review session name (matches `<name>` in `refs/notes/review/<name>.json`).
    pub session: String,
    /// Full 40-character commit OID to which this review note is attached.
    #[serde(rename = "commitOid")]
    pub commit_oid: String,
    /// Repository-relative POSIX file path (e.g. `src/engine.ts`).
    pub path: String,
    /// 1-based inclusive starting line number.
    #[serde(rename = "startLine")]
    pub start_line: u32,
    /// 1-based inclusive starting column number.
    #[serde(rename = "startColumn")]
    pub start_column: u32,
    /// 1-based inclusive ending line number (`>= start_line`).
    #[serde(rename = "endLine")]
    pub end_line: u32,
    /// 1-based inclusive ending column number.
    #[serde(rename = "endColumn")]
    pub end_column: u32,
    /// Diff pane side (`"original"` = before/left, `"modified"` = after/right or single-pane source).
    pub side: ReviewCommentSide,
    /// Optional excerpt of the selected code span (truncated to 400 characters when saved).
    #[serde(rename = "selectedText", skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    /// Non-empty reviewer comment body.
    pub body: String,
    /// Author display name recorded when the comment was created.
    pub author: String,
    /// Creation timestamp in Unix epoch milliseconds.
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    /// Optional last-edit timestamp in Unix epoch milliseconds.
    #[serde(rename = "updatedAt", skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

/// JSON note blob stored at `refs/notes/review/<name>.json` for a given commit OID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSessionNotePayload {
    /// Schema version; currently always 1.
    pub version: u32,
    /// Normalized review session name.
    pub session: String,
    /// Full 40-character commit OID targeted by this note blob.
    #[serde(rename = "commitOid")]
    pub commit_oid: String,
    /// Ordered list of review comments attached to `commit_oid` in this session.
    pub comments: Vec<ReviewComment>,
}

impl ReviewSessionNotePayload {
    pub fn empty(session: impl Into<String>, commit_oid: impl Into<String>) -> Self {
        Self {
            version: REVIEW_NOTE_VERSION,
            session: session.into(),
            commit_oid: commit_oid.into(),
            comments: Vec::new(),
        }
    }
}

/// Summary metadata for a discovered review session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewSessionSummary {
    pub session: String,
    #[serde(rename = "refName")]
    pub ref_name: String,
    #[serde(rename = "commitCount")]
    pub commit_count: usize,
    #[serde(rename = "commentCount")]
    pub comment_count: usize,
}

/// Aggregated review data returned by `list --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewData {
    pub sessions: Vec<ReviewSessionSummary>,
    pub comments: Vec<ReviewComment>,
}

/// 1-based inclusive code span within a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeSpan {
    pub start_line: u32,
    pub start_column: u32,
    pub end_line: u32,
    pub end_column: u32,
    /// Whether `end_column` was explicitly supplied by the user (vs defaulted from a line-only span).
    pub end_col_explicit: bool,
}

impl CodeSpan {
    pub fn format_badge(&self) -> String {
        format_span(
            self.start_line,
            self.start_column,
            self.end_line,
            self.end_column,
        )
    }
}

/// Formats a 1-based inclusive span as `L12:5–L14:22`.
pub fn format_span(start_line: u32, start_column: u32, end_line: u32, end_column: u32) -> String {
    format!("L{start_line}:{start_column}–L{end_line}:{end_column}")
}

/// Normalizes and validates a review session name per `code-review.md`:
/// - Strips optional `refs/notes/review/` or `review/` prefix and `.json` suffix.
/// - Allows ASCII letters, digits, `-`, `_`, and `.`.
/// - Disallows empty names, leading/trailing `.`, `..`, and `.lock` suffix.
pub fn normalize_review_session_name(raw: &str) -> Result<String, String> {
    let mut name = raw.trim();
    if let Some(stripped) = name.strip_prefix(REVIEW_NOTES_REF_PREFIX) {
        name = stripped;
    } else if let Some(stripped) = name.strip_prefix("review/") {
        name = stripped;
    }
    if let Some(stripped) = name.strip_suffix(REVIEW_NOTES_REF_SUFFIX) {
        name = stripped;
    }

    validate_normalized_session_name(name)?;
    Ok(name.to_owned())
}

fn validate_normalized_session_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("review session name cannot be empty".to_owned());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!(
            "invalid review session name '{name}': only ASCII letters, digits, '-', '_', and '.' are allowed"
        ));
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Err(format!(
            "invalid review session name '{name}': cannot start or end with '.'"
        ));
    }
    if name.contains("..") {
        return Err(format!(
            "invalid review session name '{name}': cannot contain '..'"
        ));
    }
    if name.ends_with(".lock") {
        return Err(format!(
            "invalid review session name '{name}': cannot end with '.lock'"
        ));
    }
    Ok(())
}

/// Maps a raw or normalized session name to its canonical Git notes ref `refs/notes/review/<name>.json`.
pub fn review_session_ref(name: &str) -> Result<String, String> {
    let normalized = normalize_review_session_name(name)?;
    Ok(format!(
        "{REVIEW_NOTES_REF_PREFIX}{normalized}{REVIEW_NOTES_REF_SUFFIX}"
    ))
}

/// Extracts and validates the session name from a full Git notes ref (`refs/notes/review/<name>.json`).
pub fn session_name_from_ref(ref_name: &str) -> Option<String> {
    let inner = ref_name
        .strip_prefix(REVIEW_NOTES_REF_PREFIX)?
        .strip_suffix(REVIEW_NOTES_REF_SUFFIX)?;
    validate_normalized_session_name(inner).ok()?;
    Some(inner.to_owned())
}

/// Normalizes a repository-relative POSIX file path.
pub fn normalize_repo_path(raw: &str) -> Result<String, String> {
    let replaced = raw.trim().replace('\\', "/");
    let mut path = replaced.as_str();
    while let Some(stripped) = path.strip_prefix("./") {
        path = stripped;
    }
    path = path.trim_start_matches('/');
    if path.is_empty() {
        return Err("file path cannot be empty".to_owned());
    }
    Ok(path.to_owned())
}

/// Truncates `selectedText` to at most `MAX_SELECTED_TEXT_CHARS` (400) characters.
pub fn truncate_selected_text(text: &str) -> String {
    text.chars().take(MAX_SELECTED_TEXT_CHARS).collect()
}

/// Parses a flexible CLI span specification:
/// - `12` or `L12` -> line 12 (start_col=1, end_col_explicit=false)
/// - `12-14`, `12..14`, `12–14`, `L12-L14`, `L12–L14` -> lines 12..=14
/// - `12:5` or `L12:5` -> line 12 col 5..5
/// - `12:5-14:22`, `L12:5–L14:22`, `12:5..14:22` -> exact start and end line:col
pub fn parse_span(raw: &str) -> Result<CodeSpan, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("span cannot be empty".to_owned());
    }

    let (start_part, end_part) = split_span_range(trimmed);
    let (start_line, start_col_opt) = parse_line_col(start_part)?;
    let start_column = start_col_opt.unwrap_or(1);

    let (end_line, end_column, end_col_explicit) = match end_part {
        Some(ep) => {
            let (el, ec_opt) = parse_line_col(ep)?;
            match ec_opt {
                Some(ec) => (el, ec, true),
                None => (el, 1, false),
            }
        }
        None => match start_col_opt {
            Some(sc) => (start_line, sc, true),
            None => (start_line, 1, false),
        },
    };

    if start_line < 1 {
        return Err("start line must be >= 1".to_owned());
    }
    if start_column < 1 {
        return Err("start column must be >= 1".to_owned());
    }
    if end_line < start_line {
        return Err(format!(
            "end line ({end_line}) must be >= start line ({start_line})"
        ));
    }
    if end_column < 1 {
        return Err("end column must be >= 1".to_owned());
    }

    Ok(CodeSpan {
        start_line,
        start_column,
        end_line,
        end_column,
        end_col_explicit,
    })
}

fn split_span_range(s: &str) -> (&str, Option<&str>) {
    if let Some((a, b)) = s.split_once("..") {
        return (a.trim(), Some(b.trim()));
    }
    if let Some((a, b)) = s.split_once('–') {
        return (a.trim(), Some(b.trim()));
    }
    if let Some((a, b)) = s.split_once('-') {
        return (a.trim(), Some(b.trim()));
    }
    (s, None)
}

fn parse_line_col(part: &str) -> Result<(u32, Option<u32>), String> {
    let s = part
        .trim()
        .strip_prefix('L')
        .or_else(|| part.trim().strip_prefix('l'))
        .unwrap_or(part.trim());
    if s.is_empty() {
        return Err(format!("invalid span endpoint '{part}'"));
    }
    if let Some((line_s, col_s)) = s.split_once(':') {
        let line: u32 = line_s
            .trim()
            .parse()
            .map_err(|_| format!("invalid line number '{line_s}' in '{part}'"))?;
        let col: u32 = col_s
            .trim()
            .parse()
            .map_err(|_| format!("invalid column number '{col_s}' in '{part}'"))?;
        if line < 1 || col < 1 {
            return Err(format!("line and column numbers must be >= 1 in '{part}'"));
        }
        Ok((line, Some(col)))
    } else {
        let line: u32 = s
            .parse()
            .map_err(|_| format!("invalid line number '{part}'"))?;
        if line < 1 {
            return Err(format!("line number must be >= 1 in '{part}'"));
        }
        Ok((line, None))
    }
}

/// Resolves an implicit end column (e.g. from `--span 10-12`) against `file_content`,
/// setting `end_column` to the end of `end_line` (1-based inclusive, at least 1).
pub fn resolve_span_with_file(mut span: CodeSpan, file_content: Option<&str>) -> CodeSpan {
    if span.end_col_explicit {
        return span;
    }
    if let Some(content) = file_content {
        let lines: Vec<&str> = split_source_lines(content);
        if let Some(line) = lines.get((span.end_line as usize).saturating_sub(1)) {
            let char_len = line.chars().count();
            span.end_column = (char_len + 1).max(1) as u32;
            span.end_col_explicit = true;
        }
    }
    span
}

/// Extracts the text covered by `span` from `file_content`, truncated to 400 characters.
/// Returns `None` if `span.start_line` is out of bounds or the extracted excerpt is empty.
pub fn extract_selected_text(file_content: &str, span: &CodeSpan) -> Option<String> {
    let lines = split_source_lines(file_content);
    if lines.is_empty() {
        return None;
    }
    let start_idx = (span.start_line as usize).checked_sub(1)?;
    if start_idx >= lines.len() {
        return None;
    }
    let end_idx = ((span.end_line as usize).saturating_sub(1)).min(lines.len() - 1);

    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate().take(end_idx + 1).skip(start_idx) {
        if idx > start_idx {
            out.push('\n');
        }
        let chars: Vec<char> = line.chars().collect();
        let col_start = if idx == start_idx {
            (span.start_column as usize)
                .saturating_sub(1)
                .min(chars.len())
        } else {
            0
        };
        let col_end = if idx == end_idx {
            if span.end_col_explicit {
                // Monaco / editor endColumn is 1-based exclusive (or at least 1 char when equal).
                let raw_end = (span.end_column as usize).saturating_sub(1);
                let adjusted = if idx == start_idx && raw_end <= col_start {
                    (col_start + 1).min(chars.len())
                } else {
                    raw_end.min(chars.len())
                };
                adjusted.max(col_start)
            } else {
                chars.len()
            }
        } else {
            chars.len()
        };
        for ch in &chars[col_start..col_end] {
            out.push(*ch);
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(truncate_selected_text(&out))
    }
}

fn split_source_lines(content: &str) -> Vec<&str> {
    content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

/// Serializes a `ReviewSessionNotePayload` as UTF-8 pretty-printed JSON with a trailing newline.
pub fn serialize_review_note_payload(payload: &ReviewSessionNotePayload) -> Result<String, String> {
    let mut rendered = serde_json::to_string_pretty(payload)
        .map_err(|e| format!("failed to serialize review note payload: {e}"))?;
    rendered.push('\n');
    Ok(rendered)
}

/// Leniently parses a `ReviewSessionNotePayload` from raw UTF-8 JSON per `code-review.md`.
///
/// - Falls back to `fallback_session` and `fallback_commit_oid` when omitted.
/// - Generates synthetic fallback `id`s if omitted in hand-edited notes.
/// - Skips comment entries missing a valid `path` or non-empty `body`.
/// - Clamps line/column values to valid ranges (`>= 1`, `endLine >= startLine`).
/// - Defaults missing/unrecognized `side` to `"modified"` and missing `author` to `"GitScope User"`.
pub fn parse_review_note_payload(
    raw_json: &str,
    fallback_session: &str,
    fallback_commit_oid: &str,
) -> Result<ReviewSessionNotePayload, String> {
    let val: Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid review note JSON: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "review note JSON root must be an object".to_owned())?;

    let session = obj
        .get("session")
        .and_then(Value::as_str)
        .and_then(|s| normalize_review_session_name(s).ok())
        .unwrap_or_else(|| fallback_session.to_owned());

    let commit_oid = obj
        .get("commitOid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| fallback_commit_oid.to_owned());

    let mut comments = Vec::new();
    if let Some(arr) = obj.get("comments").and_then(Value::as_array) {
        for (idx, item) in arr.iter().enumerate() {
            let Some(cobj) = item.as_object() else {
                continue;
            };
            let Some(raw_path) = cobj.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Ok(path) = normalize_repo_path(raw_path) else {
                continue;
            };
            let Some(raw_body) = cobj.get("body").and_then(Value::as_str) else {
                continue;
            };
            let body = raw_body.trim();
            if body.is_empty() {
                continue;
            }

            let comment_session = cobj
                .get("session")
                .and_then(Value::as_str)
                .and_then(|s| normalize_review_session_name(s).ok())
                .unwrap_or_else(|| session.clone());

            let comment_oid = cobj
                .get("commitOid")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| commit_oid.clone());

            let id = cobj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("{comment_session}:{comment_oid}:{idx}"));

            let start_line = parse_pos_u32(cobj.get("startLine")).unwrap_or(1);
            let start_column = parse_pos_u32(cobj.get("startColumn")).unwrap_or(1);
            let end_line = parse_pos_u32(cobj.get("endLine"))
                .unwrap_or(start_line)
                .max(start_line);
            let end_column = parse_pos_u32(cobj.get("endColumn")).unwrap_or(1);

            let side = match cobj.get("side").and_then(Value::as_str) {
                Some("original") => ReviewCommentSide::Original,
                _ => ReviewCommentSide::Modified,
            };

            let selected_text = cobj
                .get("selectedText")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);

            let author = cobj
                .get("author")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| DEFAULT_REVIEW_AUTHOR.to_owned());

            let created_at = cobj.get("createdAt").and_then(Value::as_i64).unwrap_or(0);

            let updated_at = cobj.get("updatedAt").and_then(Value::as_i64);

            comments.push(ReviewComment {
                id,
                session: comment_session,
                commit_oid: comment_oid,
                path,
                start_line,
                start_column,
                end_line,
                end_column,
                side,
                selected_text,
                body: body.to_owned(),
                author,
                created_at,
                updated_at,
            });
        }
    }

    Ok(ReviewSessionNotePayload {
        version: REVIEW_NOTE_VERSION,
        session,
        commit_oid,
        comments,
    })
}

fn parse_pos_u32(v: Option<&Value>) -> Option<u32> {
    let n = v?.as_i64()?;
    if n < 1 {
        Some(1)
    } else if n > u32::MAX as i64 {
        Some(u32::MAX)
    } else {
        Some(n as u32)
    }
}

/// Strictly validates a raw review note JSON blob against the `code-review.md` schema.
/// Returns a list of validation error messages (empty means valid).
pub fn validate_review_note_payload(
    raw_json: &str,
    expected_session: &str,
    expected_commit_oid: &str,
) -> Vec<String> {
    let mut errors = Vec::new();
    let val: Value = match serde_json::from_str(raw_json) {
        Ok(v) => v,
        Err(e) => {
            errors.push(format!("invalid JSON: {e}"));
            return errors;
        }
    };

    let Some(obj) = val.as_object() else {
        errors.push("root value must be a JSON object".to_owned());
        return errors;
    };

    match obj.get("version").and_then(Value::as_u64) {
        Some(v) if v == REVIEW_NOTE_VERSION as u64 => {}
        Some(other) => errors.push(format!(
            "unsupported schema version {other} (expected {REVIEW_NOTE_VERSION})"
        )),
        None => errors.push("missing or non-integer 'version' field".to_owned()),
    }

    match obj.get("session").and_then(Value::as_str) {
        Some(s) if s == expected_session => {}
        Some(other) => errors.push(format!(
            "payload session '{other}' does not match ref session '{expected_session}'"
        )),
        None => errors.push("missing or non-string 'session' field".to_owned()),
    }

    match obj.get("commitOid").and_then(Value::as_str) {
        Some(oid) if oid == expected_commit_oid => {}
        Some(other) => errors.push(format!(
            "payload commitOid '{other}' does not match target commit '{expected_commit_oid}'"
        )),
        None => errors.push("missing or non-string 'commitOid' field".to_owned()),
    }

    let Some(comments) = obj.get("comments").and_then(Value::as_array) else {
        errors.push("missing or non-array 'comments' field".to_owned());
        return errors;
    };

    let mut seen_ids = std::collections::HashSet::new();
    for (idx, item) in comments.iter().enumerate() {
        let prefix = format!("comments[{idx}]");
        let Some(cobj) = item.as_object() else {
            errors.push(format!("{prefix}: must be an object"));
            continue;
        };

        match cobj.get("id").and_then(Value::as_str).map(str::trim) {
            Some(id) if !id.is_empty() => {
                if !seen_ids.insert(id.to_owned()) {
                    errors.push(format!("{prefix}: duplicate comment id '{id}'"));
                }
            }
            _ => errors.push(format!("{prefix}: missing or empty 'id'")),
        }

        match cobj.get("session").and_then(Value::as_str) {
            Some(s) if s == expected_session => {}
            Some(other) => errors.push(format!(
                "{prefix}: session '{other}' does not match '{expected_session}'"
            )),
            None => errors.push(format!("{prefix}: missing or non-string 'session'")),
        }

        match cobj.get("commitOid").and_then(Value::as_str) {
            Some(oid) if oid == expected_commit_oid => {}
            Some(other) => errors.push(format!(
                "{prefix}: commitOid '{other}' does not match '{expected_commit_oid}'"
            )),
            None => errors.push(format!("{prefix}: missing or non-string 'commitOid'")),
        }

        match cobj.get("path").and_then(Value::as_str).map(str::trim) {
            Some(p) if !p.is_empty() => {}
            _ => errors.push(format!("{prefix}: missing or empty 'path'")),
        }

        let start_line = cobj.get("startLine").and_then(Value::as_i64);
        let start_col = cobj.get("startColumn").and_then(Value::as_i64);
        let end_line = cobj.get("endLine").and_then(Value::as_i64);
        let end_col = cobj.get("endColumn").and_then(Value::as_i64);

        if !matches!(start_line, Some(n) if n >= 1) {
            errors.push(format!("{prefix}: 'startLine' must be an integer >= 1"));
        }
        if !matches!(start_col, Some(n) if n >= 1) {
            errors.push(format!("{prefix}: 'startColumn' must be an integer >= 1"));
        }
        match (start_line, end_line) {
            (Some(sl), Some(el)) if el >= sl && el >= 1 => {}
            _ => errors.push(format!(
                "{prefix}: 'endLine' must be an integer >= startLine"
            )),
        }
        if !matches!(end_col, Some(n) if n >= 1) {
            errors.push(format!("{prefix}: 'endColumn' must be an integer >= 1"));
        }

        match cobj.get("side").and_then(Value::as_str) {
            Some("original" | "modified") => {}
            _ => errors.push(format!(
                "{prefix}: 'side' must be \"original\" or \"modified\""
            )),
        }

        if let Some(st) = cobj.get("selectedText") {
            match st.as_str() {
                Some(s) if s.chars().count() > MAX_SELECTED_TEXT_CHARS => {
                    errors.push(format!(
                        "{prefix}: 'selectedText' exceeds {MAX_SELECTED_TEXT_CHARS} characters"
                    ));
                }
                Some(_) => {}
                None => errors.push(format!("{prefix}: 'selectedText' must be a string")),
            }
        }

        match cobj.get("body").and_then(Value::as_str).map(str::trim) {
            Some(b) if !b.is_empty() => {}
            _ => errors.push(format!("{prefix}: missing or empty 'body'")),
        }

        match cobj.get("author").and_then(Value::as_str).map(str::trim) {
            Some(a) if !a.is_empty() => {}
            _ => errors.push(format!("{prefix}: missing or empty 'author'")),
        }

        if cobj.get("createdAt").and_then(Value::as_i64).is_none() {
            errors.push(format!(
                "{prefix}: missing or non-integer 'createdAt' timestamp"
            ));
        }

        if let Some(u) = cobj.get("updatedAt") {
            if u.as_i64().is_none() {
                errors.push(format!("{prefix}: 'updatedAt' must be an integer"));
            }
        }
    }

    errors
}

/// Generates an RFC 4122 UUID v4 string.
pub fn generate_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

/// Outcome status for an individual review comment screened during recollection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecollectCommentStatus {
    Unchanged,
    Relocated,
    Dropped,
}

/// Detailed outcome for a single comment during review recollection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecollectCommentOutcome {
    pub comment_id: String,
    pub path: String,
    pub old_commit_oid: String,
    pub old_span: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_span: Option<String>,
    pub status: RecollectCommentStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub body_preview: String,
}

/// Summary report returned after recollecting (consolidating or forking) a review onto a target commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecollectReviewReport {
    pub source_session: String,
    pub target_session: String,
    pub target_commit_oid: String,
    pub forked: bool,
    pub dry_run: bool,
    pub total_comments: usize,
    pub kept_count: usize,
    pub unchanged_count: usize,
    pub relocated_count: usize,
    pub dropped_count: usize,
    pub removed_note_commits: Vec<String>,
    pub outcomes: Vec<RecollectCommentOutcome>,
}

/// Normalizes CRLF to LF for deterministic span matching.
fn normalize_lf(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Converts a byte offset in an LF-normalized string to 1-based `(line, column)` (in chars).
fn byte_offset_to_line_col(text: &str, byte_offset: usize) -> (u32, u32) {
    let prefix = &text[..byte_offset.min(text.len())];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32 + 1;
    let line_start = prefix.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = prefix[line_start..].chars().count() as u32 + 1;
    (line, col)
}

/// Finds all exact occurrences of `needle` in `haystack` (LF-normalized) and returns the
/// 1-based `(start_line, start_col, end_line, end_col)` closest to `preferred_start_line`.
fn find_closest_exact_span(
    haystack: &str,
    needle: &str,
    preferred_start_line: u32,
) -> Option<(u32, u32, u32, u32)> {
    if needle.is_empty() {
        return None;
    }
    let mut best: Option<(u32, (u32, u32, u32, u32))> = None;
    let mut search_from = 0usize;
    while let Some(rel_idx) = haystack[search_from..].find(needle) {
        let abs_start = search_from + rel_idx;
        let abs_end = abs_start + needle.len();
        let (sl, sc) = byte_offset_to_line_col(haystack, abs_start);
        let (el, ec) = byte_offset_to_line_col(haystack, abs_end);
        let dist = sl.abs_diff(preferred_start_line);
        if best.map(|(bd, _)| dist < bd).unwrap_or(true) {
            best = Some((dist, (sl, sc, el, ec)));
        }
        // Advance by at least one char to find overlapping or subsequent matches.
        let step = haystack[abs_start..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        search_from = abs_start + step;
        if search_from >= haystack.len() {
            break;
        }
    }
    best.map(|(_, span)| span)
}

/// Fallback matcher: searches for trimmed lines of `needle` consecutively in `haystack` lines,
/// picking the match closest to `preferred_start_line`.
fn find_closest_trimmed_lines_span(
    haystack: &str,
    needle: &str,
    preferred_start_line: u32,
) -> Option<(u32, u32, u32, u32)> {
    let needle_lines: Vec<&str> = needle.split('\n').map(str::trim).collect();
    if needle_lines.is_empty() || needle_lines.iter().all(|l| l.is_empty()) {
        return None;
    }
    let hay_lines: Vec<&str> = haystack.split('\n').collect();
    if needle_lines.len() > hay_lines.len() {
        return None;
    }
    let mut best: Option<(u32, (u32, u32, u32, u32))> = None;
    for start_idx in 0..=(hay_lines.len() - needle_lines.len()) {
        let mut all_match = true;
        for (offset, nl) in needle_lines.iter().enumerate() {
            let hl = hay_lines[start_idx + offset].trim();
            if needle_lines.len() == 1 {
                if !hl.contains(nl) {
                    all_match = false;
                    break;
                }
            } else if hl != *nl {
                all_match = false;
                break;
            }
        }
        if all_match {
            let sl = (start_idx + 1) as u32;
            let el = (start_idx + needle_lines.len()) as u32;
            let first_line = hay_lines[start_idx];
            let last_line = hay_lines[start_idx + needle_lines.len() - 1];
            let (sc, ec) = if needle_lines.len() == 1 {
                if let Some(pos) = first_line.find(needle_lines[0]) {
                    let sc = first_line[..pos].chars().count() as u32 + 1;
                    let ec = sc + needle_lines[0].chars().count() as u32;
                    (sc, ec)
                } else {
                    (1, (first_line.chars().count() + 1) as u32)
                }
            } else {
                let lead_ws = first_line.len() - first_line.trim_start().len();
                let sc = first_line[..lead_ws].chars().count() as u32 + 1;
                let ec = (last_line.trim_end().chars().count() + 1).max(1) as u32;
                (sc, ec)
            };
            let dist = sl.abs_diff(preferred_start_line);
            if best.map(|(bd, _)| dist < bd).unwrap_or(true) {
                best = Some((dist, (sl, sc, el, ec)));
            }
        }
    }
    best.map(|(_, span)| span)
}

/// Screens a review comment for applicability to `target_commit_oid` given the target file's
/// content (`None` if the file does not exist in the target commit/side).
///
/// - If `selected_text` is present, verifies whether it still matches at the original span;
///   if moved, relocates the span to the closest matching location; if absent, drops the comment.
/// - If `selected_text` is absent, verifies that `start_line..=end_line` are within the file's
///   line bounds.
pub fn screen_comment_for_target(
    comment: &ReviewComment,
    target_commit_oid: &str,
    target_session: &str,
    target_file_content: Option<&str>,
) -> (Option<ReviewComment>, RecollectCommentOutcome) {
    let old_span = format_span(
        comment.start_line,
        comment.start_column,
        comment.end_line,
        comment.end_column,
    );
    let body_preview: String = comment.body.chars().take(120).collect();

    let Some(raw_content) = target_file_content else {
        return (
            None,
            RecollectCommentOutcome {
                comment_id: comment.id.clone(),
                path: comment.path.clone(),
                old_commit_oid: comment.commit_oid.clone(),
                old_span,
                new_span: None,
                status: RecollectCommentStatus::Dropped,
                reason: Some("File does not exist in target commit.".to_owned()),
                body_preview,
            },
        );
    };

    let content = normalize_lf(raw_content);
    let lines: Vec<&str> = content.split('\n').collect();
    let line_count = lines.len() as u32;

    if let Some(raw_sel) = comment
        .selected_text
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        let sel = normalize_lf(raw_sel);
        let orig_span = CodeSpan {
            start_line: comment.start_line,
            start_column: comment.start_column,
            end_line: comment.end_line,
            end_column: comment.end_column,
            end_col_explicit: true,
        };
        let at_orig = extract_selected_text(&content, &orig_span);
        let matches_orig = at_orig
            .as_deref()
            .map(|extracted| extracted == sel || extracted.trim() == sel.trim())
            .unwrap_or(false);

        if matches_orig {
            let mut updated = comment.clone();
            updated.session = target_session.to_owned();
            updated.commit_oid = target_commit_oid.to_owned();
            return (
                Some(updated),
                RecollectCommentOutcome {
                    comment_id: comment.id.clone(),
                    path: comment.path.clone(),
                    old_commit_oid: comment.commit_oid.clone(),
                    old_span: old_span.clone(),
                    new_span: Some(old_span),
                    status: RecollectCommentStatus::Unchanged,
                    reason: None,
                    body_preview,
                },
            );
        }

        if let Some((sl, sc, el, ec)) = find_closest_exact_span(&content, &sel, comment.start_line)
            .or_else(|| find_closest_trimmed_lines_span(&content, &sel, comment.start_line))
        {
            let mut updated = comment.clone();
            updated.session = target_session.to_owned();
            updated.commit_oid = target_commit_oid.to_owned();
            updated.start_line = sl;
            updated.start_column = sc;
            updated.end_line = el;
            updated.end_column = ec;
            let new_span = format_span(sl, sc, el, ec);
            let status = if (sl, sc, el, ec)
                == (
                    comment.start_line,
                    comment.start_column,
                    comment.end_line,
                    comment.end_column,
                ) {
                RecollectCommentStatus::Unchanged
            } else {
                RecollectCommentStatus::Relocated
            };
            return (
                Some(updated),
                RecollectCommentOutcome {
                    comment_id: comment.id.clone(),
                    path: comment.path.clone(),
                    old_commit_oid: comment.commit_oid.clone(),
                    old_span,
                    new_span: Some(new_span),
                    status,
                    reason: if status == RecollectCommentStatus::Relocated {
                        Some(
                            "Code span moved in target commit; relocated automatically.".to_owned(),
                        )
                    } else {
                        None
                    },
                    body_preview,
                },
            );
        }

        return (
            None,
            RecollectCommentOutcome {
                comment_id: comment.id.clone(),
                path: comment.path.clone(),
                old_commit_oid: comment.commit_oid.clone(),
                old_span,
                new_span: None,
                status: RecollectCommentStatus::Dropped,
                reason: Some("Selected code excerpt no longer exists in target commit.".to_owned()),
                body_preview,
            },
        );
    }

    // No selected_text: check line bounds
    if comment.start_line >= 1 && comment.end_line <= line_count {
        let mut updated = comment.clone();
        updated.session = target_session.to_owned();
        updated.commit_oid = target_commit_oid.to_owned();
        let start_max_col =
            (lines[(comment.start_line - 1) as usize].chars().count() + 1).max(1) as u32;
        let end_max_col =
            (lines[(comment.end_line - 1) as usize].chars().count() + 1).max(1) as u32;
        updated.start_column = updated.start_column.min(start_max_col).max(1);
        updated.end_column = updated.end_column.min(end_max_col).max(1);
        let new_span = format_span(
            updated.start_line,
            updated.start_column,
            updated.end_line,
            updated.end_column,
        );
        return (
            Some(updated),
            RecollectCommentOutcome {
                comment_id: comment.id.clone(),
                path: comment.path.clone(),
                old_commit_oid: comment.commit_oid.clone(),
                old_span,
                new_span: Some(new_span),
                status: RecollectCommentStatus::Unchanged,
                reason: None,
                body_preview,
            },
        );
    }

    (
        None,
        RecollectCommentOutcome {
            comment_id: comment.id.clone(),
            path: comment.path.clone(),
            old_commit_oid: comment.commit_oid.clone(),
            old_span,
            new_span: None,
            status: RecollectCommentStatus::Dropped,
            reason: Some(format!(
                "Line span exceeds target file length ({line_count} lines)."
            )),
            body_preview,
        },
    )
}

/// Returns the current Unix epoch timestamp in milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_name_normalization_and_validation() {
        assert_eq!(
            normalize_review_session_name("security-audit").unwrap(),
            "security-audit"
        );
        assert_eq!(
            normalize_review_session_name("refs/notes/review/security-audit.json").unwrap(),
            "security-audit"
        );
        assert_eq!(
            normalize_review_session_name("review/v1.2_audit.json").unwrap(),
            "v1.2_audit"
        );
        assert_eq!(
            review_session_ref("security-audit").unwrap(),
            "refs/notes/review/security-audit.json"
        );
        assert_eq!(
            session_name_from_ref("refs/notes/review/security-audit.json"),
            Some("security-audit".to_owned())
        );
        assert_eq!(session_name_from_ref("refs/notes/mcs"), None);
        assert_eq!(
            session_name_from_ref("refs/notes/review/bad.lock.json"),
            None
        );

        assert!(normalize_review_session_name("").is_err());
        assert!(normalize_review_session_name(".hidden").is_err());
        assert!(normalize_review_session_name("trailing.").is_err());
        assert!(normalize_review_session_name("a..b").is_err());
        assert!(normalize_review_session_name("foo.lock").is_err());
        assert!(normalize_review_session_name("has space").is_err());
        assert!(normalize_review_session_name("a/b").is_err());
    }

    #[test]
    fn span_parsing_and_formatting() {
        let s1 = parse_span("12").unwrap();
        assert_eq!(
            (
                s1.start_line,
                s1.start_column,
                s1.end_line,
                s1.end_col_explicit
            ),
            (12, 1, 12, false)
        );

        let s2 = parse_span("L12-L14").unwrap();
        assert_eq!(
            (
                s2.start_line,
                s2.start_column,
                s2.end_line,
                s2.end_col_explicit
            ),
            (12, 1, 14, false)
        );

        let s3 = parse_span("L12:5–L14:22").unwrap();
        assert_eq!(
            (
                s3.start_line,
                s3.start_column,
                s3.end_line,
                s3.end_column,
                s3.end_col_explicit
            ),
            (12, 5, 14, 22, true)
        );
        assert_eq!(s3.format_badge(), "L12:5–L14:22");

        assert!(parse_span("14-12").is_err());
        assert!(parse_span("0-5").is_err());
    }

    #[test]
    fn selected_text_extraction_and_truncation() {
        let src = "export const config = {\n  theme: \"light\",\n};\n";
        let span = parse_span("1:1-3:3").unwrap();
        let extracted = extract_selected_text(src, &span).unwrap();
        assert_eq!(
            extracted,
            "export const config = {\n  theme: \"light\",\n};"
        );

        let long = "x".repeat(500);
        assert_eq!(truncate_selected_text(&long).chars().count(), 400);
    }

    #[test]
    fn payload_roundtrip_and_lenient_parse() {
        let oid = "80a12a2f4b8c1d0e9a7b6c5d4e3f2a1b0c9d8e7f";
        let payload = ReviewSessionNotePayload {
            version: 1,
            session: "security-audit".to_owned(),
            commit_oid: oid.to_owned(),
            comments: vec![ReviewComment {
                id: generate_uuid_v4(),
                session: "security-audit".to_owned(),
                commit_oid: oid.to_owned(),
                path: "src/config.ts".to_owned(),
                start_line: 1,
                start_column: 1,
                end_line: 3,
                end_column: 2,
                side: ReviewCommentSide::Modified,
                selected_text: Some("export const config = {\n  theme: \"light\",\n};".to_owned()),
                body: "Verify default theme fallback.".to_owned(),
                author: "GitScope User".to_owned(),
                created_at: 1795911571000,
                updated_at: None,
            }],
        };

        let json = serialize_review_note_payload(&payload).unwrap();
        assert!(validate_review_note_payload(&json, "security-audit", oid).is_empty());

        let parsed = parse_review_note_payload(&json, "security-audit", oid).unwrap();
        assert_eq!(parsed, payload);

        // Hand-edited note with omitted optional/fallback fields + one invalid entry
        let hand_edited = r#"{
            "version": 1,
            "comments": [
                { "path": "src/a.rs", "body": "check me", "startLine": 5, "endLine": 3 },
                { "path": "", "body": "missing path" },
                { "path": "src/b.rs", "body": "   " }
            ]
        }"#;
        let lenient = parse_review_note_payload(hand_edited, "audit", oid).unwrap();
        assert_eq!(lenient.session, "audit");
        assert_eq!(lenient.commit_oid, oid);
        assert_eq!(lenient.comments.len(), 1);
        assert_eq!(lenient.comments[0].id, format!("audit:{oid}:0"));
        assert_eq!(lenient.comments[0].end_line, 5);
        assert_eq!(lenient.comments[0].side, ReviewCommentSide::Modified);
        assert_eq!(lenient.comments[0].author, DEFAULT_REVIEW_AUTHOR);
    }

    #[test]
    fn uuid_v4_format() {
        let u = generate_uuid_v4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn screen_comment_unchanged_relocated_and_dropped() {
        let old_oid = "1111111111111111111111111111111111111111";
        let new_oid = "2222222222222222222222222222222222222222";
        let base_comment = ReviewComment {
            id: "c-1".to_owned(),
            session: "audit".to_owned(),
            commit_oid: old_oid.to_owned(),
            path: "src/lib.rs".to_owned(),
            start_line: 2,
            start_column: 1,
            end_line: 2,
            end_column: 18,
            side: ReviewCommentSide::Modified,
            selected_text: Some("let answer = 42;".to_owned()),
            body: "Use a named constant.".to_owned(),
            author: "Tester".to_owned(),
            created_at: 1000,
            updated_at: None,
        };

        // 1. Unchanged at exact span
        let file_same = "fn main() {\nlet answer = 42;\n}\n";
        let (kept, outcome) =
            screen_comment_for_target(&base_comment, new_oid, "audit-v2", Some(file_same));
        let kept = kept.expect("should keep unchanged");
        assert_eq!(outcome.status, RecollectCommentStatus::Unchanged);
        assert_eq!(kept.commit_oid, new_oid);
        assert_eq!(kept.session, "audit-v2");
        assert_eq!(kept.start_line, 2);

        // 2. Relocated after lines inserted above
        let file_shifted = "// header\n// another\nfn main() {\n    let answer = 42;\n}\n";
        let (kept, outcome) =
            screen_comment_for_target(&base_comment, new_oid, "audit", Some(file_shifted));
        let kept = kept.expect("should relocate");
        assert_eq!(outcome.status, RecollectCommentStatus::Relocated);
        assert_eq!(kept.start_line, 4);
        assert_eq!(kept.start_column, 5);
        assert_eq!(kept.end_line, 4);
        assert_eq!(kept.end_column, 21);

        // 3. Dropped when text removed
        let file_rewritten = "fn main() {\n    println!(\"hi\");\n}\n";
        let (kept, outcome) =
            screen_comment_for_target(&base_comment, new_oid, "audit", Some(file_rewritten));
        assert!(kept.is_none());
        assert_eq!(outcome.status, RecollectCommentStatus::Dropped);

        // 4. Dropped when file missing
        let (kept, outcome) = screen_comment_for_target(&base_comment, new_oid, "audit", None);
        assert!(kept.is_none());
        assert_eq!(outcome.status, RecollectCommentStatus::Dropped);
        assert!(outcome.reason.unwrap().contains("does not exist"));

        // 5. No selected_text: line bounds check
        let mut no_sel = base_comment.clone();
        no_sel.selected_text = None;
        let (kept_ok, outcome_ok) =
            screen_comment_for_target(&no_sel, new_oid, "audit", Some("a\nb\nc\n"));
        assert!(kept_ok.is_some());
        assert_eq!(outcome_ok.status, RecollectCommentStatus::Unchanged);

        let (kept_oob, outcome_oob) =
            screen_comment_for_target(&no_sel, new_oid, "audit", Some("only-one-line"));
        assert!(kept_oob.is_none());
        assert_eq!(outcome_oob.status, RecollectCommentStatus::Dropped);
    }
}
