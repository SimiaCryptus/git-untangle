use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use memchr::memchr;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::bytes::RawBytes;
use crate::error::CoreError;

pub const MCS_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_NOTES_REF: &str = "refs/notes/mcs";
pub const DEFAULT_HEREDOC_DELIMITER: &str = "__MCS_RESIDUAL_EOF__";
pub const DEFAULT_FILE_HEREDOC_DELIMITER: &str = "__MCS_FILE_EOF__";
pub const MCS_BODY_MARKER: &str = "# --- MCS BODY ---";
pub const MCS_RESIDUAL_MARKER: &str = "# --- MCS RESIDUAL ---";

/// Built-in default POSIX/Unix CLI tools whitelisted for MCS execution.
pub const DEFAULT_ALLOWED_TOOLS: &[&str] = &[
    "sh", "bash", "awk", "sed", "jq", "find", "xargs", "grep", "tr", "cut", "sort", "uniq", "head",
    "tail", "wc", "cat", "cp", "mv", "rm", "mkdir", "rmdir", "touch", "chmod", "ln", "readlink",
    "dirname", "basename", "printf", "tee", "comm", "join", "paste", "diff", "patch", "env",
    "true", "false", "test", "[",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McsShell {
    #[default]
    Bash,
    Sh,
}

impl McsShell {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Sh => "sh",
        }
    }

    pub fn shebang(self) -> &'static str {
        match self {
            Self::Bash => "#!/usr/bin/env bash",
            Self::Sh => "#!/bin/sh",
        }
    }

    pub fn preamble(self) -> &'static str {
        match self {
            Self::Bash => "set -euo pipefail",
            Self::Sh => "set -eu",
        }
    }
}

impl fmt::Display for McsShell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for McsShell {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bash" => Ok(Self::Bash),
            "sh" => Ok(Self::Sh),
            other => Err(format!(
                "unsupported MCS shell '{other}' (expected 'bash' or 'sh')"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McsMetric {
    #[default]
    Bytes,
    Lines,
}

impl McsMetric {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bytes => "bytes",
            Self::Lines => "lines",
        }
    }
}

impl fmt::Display for McsMetric {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for McsMetric {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bytes" => Ok(Self::Bytes),
            "lines" => Ok(Self::Lines),
            other => Err(format!(
                "unsupported MCS metric '{other}' (expected 'bytes' or 'lines')"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdlScore {
    pub metric: McsMetric,
    pub body_cost: usize,
    pub residual_cost: usize,
    pub total_cost: usize,
}

impl MdlScore {
    pub fn ratio_against(&self, baseline_cost: usize) -> f64 {
        if baseline_cost == 0 {
            if self.total_cost == 0 {
                0.0
            } else {
                1.0
            }
        } else {
            self.total_cost as f64 / baseline_cost as f64
        }
    }

    /// Returns `true` iff `self` strictly improves upon `incumbent` by at least `min_improvement`.
    pub fn is_strictly_better_than(&self, incumbent: &Self, min_improvement: usize) -> bool {
        let required = min_improvement.max(1);
        self.total_cost < incumbent.total_cost
            && incumbent.total_cost.saturating_sub(self.total_cost) >= required
    }
}

/// Formats purely deleted file paths as compact POSIX `rm -f -- '...'` residual lines.
pub fn format_deleted_files_script(deleted_files: &[String]) -> String {
    let mut out = String::new();
    for path in deleted_files {
        out.push_str("rm -f -- ");
        out.push_str(&posix_single_quote(path));
        out.push('\n');
    }
    out
}

fn posix_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn parse_deleted_file_line(line: &str) -> Option<String> {
    let rest = line.strip_prefix("rm -f -- ")?;
    let inner = rest.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(inner.replace("'\\''", "'"))
}

/// A whole-file replacement emitted in `# --- MCS RESIDUAL ---` when replacing the file with
/// `cat > '<path>' <<'DELIM'` is more compact than a unified diff patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplacedFile {
    pub path: String,
    pub content: String,
}

/// Formats a single whole-file replacement as POSIX shell commands (`mkdir -p` if needed + `cat >`).
pub fn format_replaced_file_script(rf: &ReplacedFile) -> String {
    let mut out = String::new();
    if let Some((parent, _)) = rf.path.rsplit_once('/') {
        if !parent.is_empty() {
            out.push_str("mkdir -p -- ");
            out.push_str(&posix_single_quote(parent));
            out.push('\n');
        }
    }
    let delim = select_heredoc_delimiter_with_default(
        rf.content.as_bytes(),
        DEFAULT_FILE_HEREDOC_DELIMITER,
        "__MCS_FILE_",
    );
    out.push_str("cat > ");
    out.push_str(&posix_single_quote(&rf.path));
    out.push_str(&format!(" <<'{delim}'\n"));
    out.push_str(&rf.content);
    if !rf.content.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&delim);
    out.push('\n');
    out
}

/// Formats all whole-file replacements in `# --- MCS RESIDUAL ---`.
pub fn format_replaced_files_script(replaced_files: &[ReplacedFile]) -> String {
    let mut out = String::new();
    for rf in replaced_files {
        out.push_str(&format_replaced_file_script(rf));
    }
    out
}

fn parse_replaced_file_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("cat > ")?;
    let (quoted_path, after_path) = rest.split_once(" <<'")?;
    let inner_path = quoted_path.strip_prefix('\'')?.strip_suffix('\'')?;
    let delim = after_path.strip_suffix('\'')?;
    if delim.is_empty() {
        return None;
    }
    Some((inner_path.replace("'\\''", "'"), delim.to_owned()))
}

/// Computes the Minimum Description Length score for a candidate script body, deleted files,
/// whole-file replacements, and non-deletion residual patch.
pub fn score_mdl_full(
    body: &str,
    deleted_files: &[String],
    replaced_files: &[ReplacedFile],
    residual: &[u8],
    metric: McsMetric,
) -> MdlScore {
    let trimmed_body = body.trim();
    let deleted_script = format_deleted_files_script(deleted_files);
    let replaced_script = format_replaced_files_script(replaced_files);
    let (body_cost, residual_cost) = match metric {
        McsMetric::Bytes => (
            trimmed_body.len(),
            deleted_script
                .len()
                .saturating_add(replaced_script.len())
                .saturating_add(residual.len()),
        ),
        McsMetric::Lines => (
            count_lines(trimmed_body.as_bytes()),
            deleted_files
                .len()
                .saturating_add(count_lines(replaced_script.as_bytes()))
                .saturating_add(count_lines(residual)),
        ),
    };
    MdlScore {
        metric,
        body_cost,
        residual_cost,
        total_cost: body_cost.saturating_add(residual_cost),
    }
}

/// Computes the Minimum Description Length score for a candidate script body, deleted files,
/// and non-deletion residual patch.
pub fn score_mdl_with_deletions(
    body: &str,
    deleted_files: &[String],
    residual: &[u8],
    metric: McsMetric,
) -> MdlScore {
    score_mdl_full(body, deleted_files, &[], residual, metric)
}

/// Computes the Minimum Description Length score for a candidate script body and residual patch.
pub fn score_mdl(body: &str, residual: &[u8], metric: McsMetric) -> MdlScore {
    score_mdl_with_deletions(body, &[], residual, metric)
}

fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    if bytes.ends_with(b"\n") {
        newlines
    } else {
        newlines + 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McsMetadata {
    pub version: u32,
    pub shell: McsShell,
    pub base: String,
    pub tip: String,
    pub base_tree: String,
    pub tip_tree: String,
    pub metric: McsMetric,
    pub baseline_cost: usize,
    pub body_cost: usize,
    pub residual_cost: usize,
    pub total_cost: usize,
    pub tools: Vec<String>,
    pub model: Option<String>,
}

impl McsMetadata {
    pub fn ratio(&self) -> f64 {
        if self.baseline_cost == 0 {
            if self.total_cost == 0 {
                0.0
            } else {
                1.0
            }
        } else {
            self.total_cost as f64 / self.baseline_cost as f64
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McsScript {
    pub metadata: McsMetadata,
    pub body: String,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub replaced_files: Vec<ReplacedFile>,
    pub residual: RawBytes,
}

impl McsScript {
    /// Returns the total byte size of the residual (deletions + whole-file replacements + binary diff patch).
    pub fn residual_byte_len(&self) -> usize {
        format_deleted_files_script(&self.deleted_files)
            .len()
            .saturating_add(format_replaced_files_script(&self.replaced_files).len())
            .saturating_add(self.residual.len())
    }
    /// Renders the MCS into a self-contained, directly executable shell script suitable for
    /// storage in Git notes (`refs/notes/mcs`).
    pub fn render(&self) -> RawBytes {
        let mut out = Vec::new();
        let meta = &self.metadata;

        out.extend_from_slice(meta.shell.shebang().as_bytes());
        out.push(b'\n');
        push_header_line(&mut out, "version", &meta.version.to_string());
        push_header_line(&mut out, "base", &meta.base);
        push_header_line(&mut out, "tip", &meta.tip);
        push_header_line(&mut out, "base-tree", &meta.base_tree);
        push_header_line(&mut out, "tip-tree", &meta.tip_tree);
        push_header_line(&mut out, "metric", meta.metric.as_str());
        push_header_line(&mut out, "baseline-cost", &meta.baseline_cost.to_string());
        push_header_line(&mut out, "body-cost", &meta.body_cost.to_string());
        push_header_line(&mut out, "residual-cost", &meta.residual_cost.to_string());
        push_header_line(&mut out, "total-cost", &meta.total_cost.to_string());
        push_header_line(&mut out, "ratio", &format!("{:.4}", meta.ratio()));
        push_header_line(&mut out, "tools", &meta.tools.join(","));
        if let Some(ref model) = meta.model {
            push_header_line(&mut out, "model", model);
        }
        out.extend_from_slice(meta.shell.preamble().as_bytes());
        out.push(b'\n');
        out.push(b'\n');

        out.extend_from_slice(MCS_BODY_MARKER.as_bytes());
        out.push(b'\n');
        let trimmed_body = self.body.trim_end_matches('\n');
        if !trimmed_body.is_empty() {
            out.extend_from_slice(trimmed_body.as_bytes());
            out.push(b'\n');
        }

        if !self.deleted_files.is_empty()
            || !self.replaced_files.is_empty()
            || !self.residual.is_empty()
        {
            out.push(b'\n');
            out.extend_from_slice(MCS_RESIDUAL_MARKER.as_bytes());
            out.push(b'\n');
            if !self.deleted_files.is_empty() {
                let del_script = format_deleted_files_script(&self.deleted_files);
                out.extend_from_slice(del_script.as_bytes());
            }
            if !self.replaced_files.is_empty() {
                let rep_script = format_replaced_files_script(&self.replaced_files);
                out.extend_from_slice(rep_script.as_bytes());
            }
            if !self.residual.is_empty() {
                let delim = select_heredoc_delimiter(self.residual.as_slice());
                out.extend_from_slice(
                    format!("git apply --unidiff-zero --binary --allow-empty - <<'{delim}'\n")
                        .as_bytes(),
                );
                out.extend_from_slice(self.residual.as_slice());
                if !self.residual.as_slice().ends_with(b"\n") {
                    out.push(b'\n');
                }
                out.extend_from_slice(delim.as_bytes());
                out.push(b'\n');
            }
        }

        RawBytes::new(out)
    }

    /// Parses a stored Git note back into structured `McsScript` (byte-preserving for `residual`).
    pub fn parse(raw: &[u8]) -> Result<Self, CoreError> {
        let mut cursor = 0usize;
        let first_line = next_line(raw, &mut cursor)
            .ok_or_else(|| CoreError::MalformedMcsNote("empty MCS note".to_owned()))?;
        let first_str = std::str::from_utf8(strip_cr(first_line))
            .map_err(|_| CoreError::MalformedMcsNote("shebang is not valid UTF-8".to_owned()))?;
        let shell = if first_str.contains("bash") {
            McsShell::Bash
        } else if first_str.contains("/sh") || first_str.ends_with(" sh") {
            McsShell::Sh
        } else {
            return Err(CoreError::MalformedMcsNote(format!(
                "unrecognized shebang line: {first_str}"
            )));
        };

        let mut version: Option<u32> = None;
        let mut base: Option<String> = None;
        let mut tip: Option<String> = None;
        let mut base_tree: Option<String> = None;
        let mut tip_tree: Option<String> = None;
        let mut metric = McsMetric::Bytes;
        let mut baseline_cost: usize = 0;
        let mut body_cost: usize = 0;
        let mut residual_cost: usize = 0;
        let mut total_cost: usize = 0;
        let mut tools: Vec<String> = Vec::new();
        let mut model: Option<String> = None;

        let mut found_body_marker = false;
        while let Some(line) = next_line(raw, &mut cursor) {
            let clean = strip_cr(line);
            if clean == MCS_BODY_MARKER.as_bytes() {
                found_body_marker = true;
                break;
            }
            if let Some(rest) = clean.strip_prefix(b"# mcs:") {
                let text = std::str::from_utf8(rest).map_err(|_| {
                    CoreError::MalformedMcsNote("header line is not valid UTF-8".to_owned())
                })?;
                let (key, val) = text.split_once(' ').unwrap_or((text, ""));
                let val = val.trim();
                match key {
                    "version" => {
                        version = Some(val.parse::<u32>().map_err(|e| {
                            CoreError::MalformedMcsNote(format!("invalid mcs:version '{val}': {e}"))
                        })?);
                    }
                    "base" => base = Some(val.to_owned()),
                    "tip" => tip = Some(val.to_owned()),
                    "base-tree" => base_tree = Some(val.to_owned()),
                    "tip-tree" => tip_tree = Some(val.to_owned()),
                    "metric" => {
                        metric = val
                            .parse::<McsMetric>()
                            .map_err(CoreError::MalformedMcsNote)?;
                    }
                    "baseline-cost" => {
                        baseline_cost = parse_usize_header("baseline-cost", val)?;
                    }
                    "body-cost" => {
                        body_cost = parse_usize_header("body-cost", val)?;
                    }
                    "residual-cost" => {
                        residual_cost = parse_usize_header("residual-cost", val)?;
                    }
                    "total-cost" => {
                        total_cost = parse_usize_header("total-cost", val)?;
                    }
                    "ratio" => {
                        // Derived display field; ignored on parse.
                    }
                    "tools" => {
                        tools = if val.is_empty() {
                            Vec::new()
                        } else {
                            val.split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .collect()
                        };
                    }
                    "model" if !val.is_empty() => {
                        model = Some(val.to_owned());
                    }
                    _ => {}
                }
            }
        }

        if !found_body_marker {
            return Err(CoreError::MalformedMcsNote(format!(
                "missing `{MCS_BODY_MARKER}` marker"
            )));
        }

        let body_start = cursor;
        let mut body_end = raw.len();
        let mut residual_section_start: Option<usize> = None;

        let mut scan = cursor;
        while let Some(line) = next_line(raw, &mut scan) {
            if strip_cr(line) == MCS_RESIDUAL_MARKER.as_bytes() {
                let marker_line_len = line.len();
                let newline_len = if scan > 0 && raw[scan - 1] == b'\n' {
                    1
                } else {
                    0
                };
                body_end = scan - marker_line_len - newline_len;
                residual_section_start = Some(scan);
                break;
            }
        }

        let body_bytes = &raw[body_start..body_end];
        let body_str = std::str::from_utf8(body_bytes)
            .map_err(|_| CoreError::MalformedMcsNote("MCS body is not valid UTF-8".to_owned()))?;
        let body = body_str.trim_end_matches('\n').to_owned();

        let mut deleted_files = Vec::new();
        let mut replaced_files = Vec::new();
        let residual = if let Some(mut res_cursor) = residual_section_start {
            let mut apply_header: Option<String> = None;
            while let Some(line) = next_line(raw, &mut res_cursor) {
                let clean = strip_cr(line);
                if clean.is_empty() {
                    continue;
                }
                let line_str = std::str::from_utf8(clean).map_err(|_| {
                    CoreError::MalformedMcsNote(
                        "residual header line is not valid UTF-8".to_owned(),
                    )
                })?;
                if let Some(del_path) = parse_deleted_file_line(line_str) {
                    deleted_files.push(del_path);
                    continue;
                }
                if line_str.starts_with("mkdir -p -- ") {
                    continue;
                }
                if let Some((rep_path, delim)) = parse_replaced_file_header(line_str) {
                    let content_start = res_cursor;
                    let mut content_end: Option<usize> = None;
                    while let Some(body_line) = next_line(raw, &mut res_cursor) {
                        if strip_cr(body_line) == delim.as_bytes() {
                            let newline_len = if res_cursor > 0 && raw[res_cursor - 1] == b'\n' {
                                1
                            } else {
                                0
                            };
                            content_end = Some(res_cursor - body_line.len() - newline_len);
                            break;
                        }
                    }
                    let end = content_end.ok_or_else(|| {
                        CoreError::MalformedMcsNote(format!(
                            "unterminated replaced-file heredoc for `{rep_path}` (missing `{delim}`)"
                        ))
                    })?;
                    let content = std::str::from_utf8(&raw[content_start..end])
                        .map_err(|_| {
                            CoreError::MalformedMcsNote(format!(
                                "replaced-file content for `{rep_path}` is not valid UTF-8"
                            ))
                        })?
                        .to_owned();
                    replaced_files.push(ReplacedFile {
                        path: rep_path,
                        content,
                    });
                    continue;
                }
                apply_header = Some(line_str.to_owned());
                break;
            }

            if let Some(apply_str) = apply_header {
                let delim = extract_heredoc_delimiter(&apply_str)?;
                let patch_start = res_cursor;
                let mut patch_end: Option<usize> = None;
                while let Some(line) = next_line(raw, &mut res_cursor) {
                    if strip_cr(line) == delim.as_bytes() {
                        let newline_len = if res_cursor > 0 && raw[res_cursor - 1] == b'\n' {
                            1
                        } else {
                            0
                        };
                        patch_end = Some(res_cursor - line.len() - newline_len);
                        break;
                    }
                }
                let end = patch_end.ok_or_else(|| {
                    CoreError::MalformedMcsNote(format!(
                        "unterminated residual heredoc (missing `{delim}`)"
                    ))
                })?;
                RawBytes::new(raw[patch_start..end].to_vec())
            } else if deleted_files.is_empty() && replaced_files.is_empty() {
                return Err(CoreError::MalformedMcsNote(
                    "missing git apply heredoc line".to_owned(),
                ));
            } else {
                RawBytes::default()
            }
        } else {
            RawBytes::default()
        };

        let metadata = McsMetadata {
            version: version.ok_or_else(|| {
                CoreError::MalformedMcsNote("missing `mcs:version` header".to_owned())
            })?,
            shell,
            base: base.ok_or_else(|| {
                CoreError::MalformedMcsNote("missing `mcs:base` header".to_owned())
            })?,
            tip: tip.ok_or_else(|| {
                CoreError::MalformedMcsNote("missing `mcs:tip` header".to_owned())
            })?,
            base_tree: base_tree.ok_or_else(|| {
                CoreError::MalformedMcsNote("missing `mcs:base-tree` header".to_owned())
            })?,
            tip_tree: tip_tree.ok_or_else(|| {
                CoreError::MalformedMcsNote("missing `mcs:tip-tree` header".to_owned())
            })?,
            metric,
            baseline_cost,
            body_cost,
            residual_cost,
            total_cost,
            tools,
            model,
        };

        Ok(Self {
            metadata,
            body,
            deleted_files,
            replaced_files,
            residual,
        })
    }
}

fn push_header_line(out: &mut Vec<u8>, key: &str, value: &str) {
    out.extend_from_slice(b"# mcs:");
    out.extend_from_slice(key.as_bytes());
    out.push(b' ');
    out.extend_from_slice(value.as_bytes());
    out.push(b'\n');
}

fn parse_usize_header(name: &str, val: &str) -> Result<usize, CoreError> {
    val.parse::<usize>()
        .map_err(|e| CoreError::MalformedMcsNote(format!("invalid mcs:{name} '{val}': {e}")))
}

fn next_line<'a>(buf: &'a [u8], cursor: &mut usize) -> Option<&'a [u8]> {
    if *cursor >= buf.len() {
        return None;
    }
    let slice = &buf[*cursor..];
    match memchr(b'\n', slice) {
        Some(rel_nl) => {
            let line = &slice[..rel_nl];
            *cursor += rel_nl + 1;
            Some(line)
        }
        None => {
            *cursor = buf.len();
            Some(slice)
        }
    }
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn extract_heredoc_delimiter(line: &str) -> Result<String, CoreError> {
    let idx = line.find("<<'").ok_or_else(|| {
        CoreError::MalformedMcsNote(format!("expected quoted heredoc `<<'DELIM'` in `{line}`"))
    })?;
    let after = &line[idx + 3..];
    let end = after.find('\'').ok_or_else(|| {
        CoreError::MalformedMcsNote(format!("unclosed heredoc delimiter quote in `{line}`"))
    })?;
    let delim = &after[..end];
    if delim.is_empty() {
        return Err(CoreError::MalformedMcsNote(
            "empty heredoc delimiter".to_owned(),
        ));
    }
    Ok(delim.to_owned())
}

/// Selects a heredoc delimiter guaranteed not to appear as a line in `residual`.
pub fn select_heredoc_delimiter(residual: &[u8]) -> String {
    select_heredoc_delimiter_with_default(residual, DEFAULT_HEREDOC_DELIMITER, "__MCS_RESIDUAL_")
}

fn select_heredoc_delimiter_with_default(
    content: &[u8],
    default_delim: &str,
    prefix: &str,
) -> String {
    if !contains_delimiter_line(content, default_delim.as_bytes()) {
        return default_delim.to_owned();
    }
    let mut salt: u32 = 0;
    loop {
        let mut hasher = Sha1::new();
        hasher.update(content);
        if salt > 0 {
            hasher.update(salt.to_le_bytes());
        }
        let digest = hex::encode(hasher.finalize());
        let candidate = format!("{prefix}{}__", &digest[..8]);
        if !contains_delimiter_line(content, candidate.as_bytes()) {
            return candidate;
        }
        salt = salt.wrapping_add(1);
    }
}

fn contains_delimiter_line(buf: &[u8], delim: &[u8]) -> bool {
    let mut cursor = 0usize;
    while let Some(line) = next_line(buf, &mut cursor) {
        if strip_cr(line) == delim {
            return true;
        }
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McsActionMode {
    Replace,
    Append,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McsProposal {
    pub mode: McsActionMode,
    #[serde(default)]
    pub script: String,
    pub hypothesis: String,
}

/// Applies an `McsProposal` to the current best script body.
/// Returns `None` when `proposal.mode == McsActionMode::Done`.
pub fn apply_proposal_body(current_body: &str, proposal: &McsProposal) -> Option<String> {
    match proposal.mode {
        McsActionMode::Done => None,
        McsActionMode::Replace => Some(proposal.script.trim().to_owned()),
        McsActionMode::Append => {
            let cur = current_body.trim();
            let add = proposal.script.trim();
            if cur.is_empty() {
                Some(add.to_owned())
            } else if add.is_empty() {
                Some(cur.to_owned())
            } else {
                Some(format!("{cur}\n{add}"))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LessonOutcome {
    Accepted {
        prev_total: usize,
        new_total: usize,
        body_cost: usize,
        residual_cost: usize,
        delta: isize,
    },
    RejectedNoImprovement {
        best_total: usize,
        candidate_total: usize,
        body_cost: usize,
        residual_cost: usize,
        note: String,
    },
    RejectedLint {
        reason: String,
    },
    RejectedRuntime {
        exit_code: Option<i32>,
        timed_out: bool,
        stderr_tail: String,
    },
    RejectedVerify {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonEntry {
    pub iteration: usize,
    pub mode: McsActionMode,
    pub hypothesis: String,
    pub outcome: LessonOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McsIterationRecord {
    pub iteration: usize,
    pub mode: McsActionMode,
    pub hypothesis: String,
    pub accepted: bool,
    pub body_cost: Option<usize>,
    pub residual_cost: Option<usize>,
    pub total_cost: Option<usize>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct McsRunReport {
    pub base: String,
    pub tip: String,
    pub base_tree: String,
    pub tip_tree: String,
    pub notes_ref: Option<String>,
    pub metric: McsMetric,
    pub baseline_cost: usize,
    pub final_body_cost: usize,
    pub final_residual_cost: usize,
    pub final_total_cost: usize,
    pub compression_ratio: f64,
    pub verified: bool,
    pub iterations: Vec<McsIterationRecord>,
}

/// Pure static pre-flight safety linter for candidate MCS bodies.
///
/// Complements the runtime restricted-`PATH` sandbox by catching obvious sandbox-escape or
/// repository-tampering patterns before spawning a subprocess.
pub fn lint_script(script: &str, _allowed_tools: &[String]) -> Result<(), String> {
    if script.trim().is_empty() {
        return Err("script body is empty".to_owned());
    }

    for (idx, raw_line) in script.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // 1. Disallow mutating PATH to bypass the restricted-PATH symlink directory.
        if contains_path_mutation(line) {
            return Err(format!(
                "line {line_no}: modifying PATH is not permitted in MCS scripts"
            ));
        }

        // 2. Disallow touching `.git` metadata directly.
        if references_dot_git(line) {
            return Err(format!(
                "line {line_no}: direct access to `.git` is not permitted"
            ));
        }

        // 3. Disallow escaping the worktree via parent traversal or `cd /`.
        if contains_parent_escape(line) {
            return Err(format!(
                "line {line_no}: parent directory traversal (`../`) or `cd /` is not permitted"
            ));
        }

        // 4. Disallow invoking binaries by absolute system path (bypasses restricted PATH).
        if let Some(bad_path) = find_absolute_system_binary(line) {
            return Err(format!(
                "line {line_no}: absolute binary path `{bad_path}` is not permitted; invoke tools by name from PATH"
            ));
        }

        // 5. Disallow repository/remote-mutating git subcommands inside the body.
        if let Some(subcmd) = find_forbidden_git_subcommand(line) {
            return Err(format!(
                "line {line_no}: `git {subcmd}` is not permitted in MCS script bodies"
            ));
        }
    }

    Ok(())
}

fn contains_path_mutation(line: &str) -> bool {
    for token in line.split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|')) {
        if token.starts_with("PATH=") || token.starts_with("PATH+=") {
            return true;
        }
    }
    false
}

fn references_dot_git(line: &str) -> bool {
    for raw_tok in line.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ')' | '('));
        if tok == ".git"
            || tok.starts_with(".git/")
            || tok.starts_with("./.git")
            || tok.contains("/.git/")
            || tok.ends_with("/.git")
        {
            return true;
        }
    }
    false
}

fn contains_parent_escape(line: &str) -> bool {
    let mut prev_was_cd = false;
    for raw_tok in line.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ')' | '('));
        if tok == ".." || tok.starts_with("../") || tok.contains("/../") || tok.ends_with("/..") {
            return true;
        }
        if prev_was_cd && tok.starts_with('/') {
            return true;
        }
        prev_was_cd = tok == "cd";
    }
    false
}

fn find_absolute_system_binary(line: &str) -> Option<&str> {
    const FORBIDDEN_PREFIXES: &[&str] = &[
        "/bin/",
        "/sbin/",
        "/usr/bin/",
        "/usr/sbin/",
        "/usr/local/bin/",
        "/usr/local/sbin/",
        "/opt/",
    ];
    for raw_tok in line.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ')' | '(' | '`'));
        for prefix in FORBIDDEN_PREFIXES {
            if tok.starts_with(prefix) {
                return Some(tok);
            }
        }
    }
    None
}

fn find_forbidden_git_subcommand(line: &str) -> Option<&'static str> {
    const FORBIDDEN: &[&str] = &[
        "push", "pull", "fetch", "remote", "config", "notes", "commit", "reset", "checkout",
        "switch", "branch", "tag", "rebase", "merge", "gc", "prune", "worktree",
    ];
    let tokens: Vec<&str> = line
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ')' | '(')))
        .collect();
    for win in tokens.windows(2) {
        if win[0] == "git" {
            for &sub in FORBIDDEN {
                if win[1] == sub {
                    return Some(sub);
                }
            }
        }
    }
    None
}

/// Strips redundant metadata from a `git diff -M -U0 --binary --full-index` patch while keeping
/// it 100% valid for `git apply --unidiff-zero --binary --allow-empty`:
///
/// - Binary sections (`GIT binary patch` / `Binary files`) are preserved verbatim.
/// - Pure text modification sections (`diff --git` + `index` + `--- a/...` + `+++ b/...`) drop
///   the `diff --git` and `index` header lines (preserving any trailing `\t` on `---`/`+++` for
///   paths with spaces) and strip trailing function-context labels after the closing `@@`.
/// - Other non-binary sections (renames, mode changes, new/deleted files) drop the `index` header
///   line and strip trailing function-context labels from `@@` hunk headers.
pub fn compact_unified_diff(raw: &[u8]) -> Vec<u8> {
    if raw.is_empty() {
        return Vec::new();
    }

    let lines = split_lines_keepends(raw);
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;

    while i < lines.len() {
        if lines[i].starts_with(b"diff --git ") {
            let mut j = i + 1;
            while j < lines.len() && !lines[j].starts_with(b"diff --git ") {
                j += 1;
            }
            let sec = &lines[i..j];
            let is_binary = sec
                .iter()
                .any(|l| l.starts_with(b"GIT binary patch") || l.starts_with(b"Binary files "));

            if is_binary {
                for l in sec {
                    out.extend_from_slice(l);
                }
            } else if sec.len() >= 4
                && sec[1].starts_with(b"index ")
                && sec[2].starts_with(b"--- a/")
                && sec[3].starts_with(b"+++ b/")
            {
                out.extend_from_slice(sec[2]);
                out.extend_from_slice(sec[3]);
                for l in &sec[4..] {
                    push_compacted_hunk_or_line(&mut out, l);
                }
            } else {
                let mut in_hunks = false;
                for l in sec {
                    if !in_hunks && l.starts_with(b"index ") {
                        continue;
                    }
                    if l.starts_with(b"@@ ") {
                        in_hunks = true;
                        push_compacted_hunk_or_line(&mut out, l);
                    } else {
                        out.extend_from_slice(l);
                    }
                }
            }
            i = j;
        } else {
            out.extend_from_slice(lines[i]);
            i += 1;
        }
    }

    out
}

fn split_lines_keepends(raw: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    while start < raw.len() {
        if let Some(rel) = memchr(b'\n', &raw[start..]) {
            let end = start + rel + 1;
            lines.push(&raw[start..end]);
            start = end;
        } else {
            lines.push(&raw[start..]);
            break;
        }
    }
    lines
}

fn push_compacted_hunk_or_line(out: &mut Vec<u8>, line: &[u8]) {
    if line.starts_with(b"@@ ") {
        if let Some(pos) = find_subslice(&line[3..], b" @@") {
            let header_end = 3 + pos + 3;
            out.extend_from_slice(&line[..header_end]);
            if line.ends_with(b"\n") {
                out.push(b'\n');
            }
            return;
        }
    }
    out.extend_from_slice(line);
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Extracts a compact per-file diffstat and deterministic mechanical pattern hints
/// (repeated token substitutions, renames, mode changes) from a unified diff residual.
pub fn summarize_residual_patterns(residual: &[u8]) -> (String, Vec<String>) {
    if residual.is_empty() {
        return (String::new(), Vec::new());
    }

    let text = String::from_utf8_lossy(residual);
    let mut current_file: Option<String> = None;
    let mut file_stats: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut subst_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut renames: usize = 0;
    let mut mode_changes: usize = 0;

    let mut pending_removed: Vec<&str> = Vec::new();
    let mut pending_added: Vec<&str> = Vec::new();

    let flush_pair = |removed: &mut Vec<&str>,
                      added: &mut Vec<&str>,
                      counts: &mut BTreeMap<(String, String), usize>| {
        if !removed.is_empty() && removed.len() == added.len() {
            for (old_l, new_l) in removed.iter().zip(added.iter()) {
                if let Some((a, b)) = single_line_substitution(old_l, new_l) {
                    *counts.entry((a, b)).or_insert(0) += 1;
                }
            }
        }
        removed.clear();
        added.clear();
    };

    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_pair(&mut pending_removed, &mut pending_added, &mut subst_counts);
            let path = rest
                .split_whitespace()
                .nth(1)
                .map(|p| p.strip_prefix("b/").unwrap_or(p))
                .unwrap_or(rest)
                .to_owned();
            file_stats.entry(path.clone()).or_insert((0, 0));
            current_file = Some(path);
            continue;
        }
        if line.starts_with("rename from ") {
            renames += 1;
            continue;
        }
        if line.starts_with("old mode ") {
            mode_changes += 1;
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("@@ ") {
            flush_pair(&mut pending_removed, &mut pending_added, &mut subst_counts);
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            flush_pair(&mut pending_removed, &mut pending_added, &mut subst_counts);
            let trimmed = rest.trim_end_matches('\t');
            if trimmed != "/dev/null" {
                let path = trimmed.strip_prefix("b/").unwrap_or(trimmed).to_owned();
                file_stats.entry(path.clone()).or_insert((0, 0));
                current_file = Some(path);
            }
            continue;
        }
        if let Some(rem) = line.strip_prefix('-') {
            if let Some(ref f) = current_file {
                file_stats.entry(f.clone()).or_insert((0, 0)).1 += 1;
            }
            if !pending_added.is_empty() {
                flush_pair(&mut pending_removed, &mut pending_added, &mut subst_counts);
            }
            pending_removed.push(rem);
        } else if let Some(add) = line.strip_prefix('+') {
            if let Some(ref f) = current_file {
                file_stats.entry(f.clone()).or_insert((0, 0)).0 += 1;
            }
            pending_added.push(add);
        } else {
            flush_pair(&mut pending_removed, &mut pending_added, &mut subst_counts);
        }
    }
    flush_pair(&mut pending_removed, &mut pending_added, &mut subst_counts);

    let mut stat_lines = Vec::new();
    for (path, (adds, dels)) in file_stats.iter().take(40) {
        stat_lines.push(format!("{path} | +{adds} -{dels}"));
    }
    if file_stats.len() > 40 {
        stat_lines.push(format!("... and {} more file(s)", file_stats.len() - 40));
    }

    let mut hints = Vec::new();
    let mut top_substs: Vec<((String, String), usize)> = subst_counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();
    top_substs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    for ((old_tok, new_tok), count) in top_substs.into_iter().take(6) {
        hints.push(format!(
            "Repeated substitution `{old_tok}` -> `{new_tok}` ({count} occurrences)"
        ));
    }
    if renames > 0 {
        hints.push(format!("{renames} file rename(s) detected in residual"));
    }
    if mode_changes > 0 {
        hints.push(format!(
            "{mode_changes} file mode change(s) detected in residual"
        ));
    }

    (stat_lines.join("\n"), hints)
}

fn single_line_substitution(old_line: &str, new_line: &str) -> Option<(String, String)> {
    if old_line == new_line {
        return None;
    }
    let o: Vec<char> = old_line.chars().collect();
    let n: Vec<char> = new_line.chars().collect();
    let mut p = 0usize;
    while p < o.len() && p < n.len() && o[p] == n[p] {
        p += 1;
    }
    let mut s = 0usize;
    while s < o.len() - p && s < n.len() - p && o[o.len() - 1 - s] == n[n.len() - 1 - s] {
        s += 1;
    }
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    while p > 0 && is_ident(o[p - 1]) {
        p -= 1;
    }
    while s > 0 && is_ident(o[o.len() - s]) {
        s -= 1;
    }
    let a: String = o[p..o.len() - s].iter().collect();
    let b: String = n[p..n.len() - s].iter().collect();
    if a.is_empty() || b.is_empty() || a == b || a.len() > 80 || b.len() > 80 {
        return None;
    }
    if old_line.replace(&a, &b) == new_line {
        Some((a, b))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_metadata() -> McsMetadata {
        McsMetadata {
            version: MCS_FORMAT_VERSION,
            shell: McsShell::Bash,
            base: "1111111111111111111111111111111111111111".to_owned(),
            tip: "2222222222222222222222222222222222222222".to_owned(),
            base_tree: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            tip_tree: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
            metric: McsMetric::Bytes,
            baseline_cost: 4000,
            body_cost: 62,
            residual_cost: 120,
            total_cost: 182,
            tools: vec!["find".to_owned(), "sed".to_owned()],
            model: Some("anthropic::claude-sonnet-4-5".to_owned()),
        }
    }

    #[test]
    fn render_and_parse_roundtrip_with_residual() {
        let residual = b"diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
        let script = McsScript {
            metadata: sample_metadata(),
            body: "find src -name '*.rs' -exec sed -i 's/foo/bar/g' {} +".to_owned(),
            deleted_files: vec!["notes.md".to_owned(), "dir/it's gone.txt".to_owned()],
            replaced_files: vec![ReplacedFile {
                path: "docs/README.md".to_owned(),
                content: "# Rewritten\nNew contents\n".to_owned(),
            }],
            residual: RawBytes::from(&residual[..]),
        };

        let rendered = script.render();
        let text = String::from_utf8(rendered.0.clone()).unwrap();
        assert!(text.contains("rm -f -- 'notes.md'\n"));
        assert!(text.contains("rm -f -- 'dir/it'\\''s gone.txt'\n"));
        assert!(text.contains("mkdir -p -- 'docs'\ncat > 'docs/README.md' <<'__MCS_FILE_EOF__'\n"));
        assert!(text.contains("git apply --unidiff-zero --binary --allow-empty - <<"));
        let parsed = McsScript::parse(rendered.as_slice()).expect("parse should succeed");
        assert_eq!(parsed, script);
    }

    #[test]
    fn render_and_parse_roundtrip_zero_residual() {
        let mut meta = sample_metadata();
        meta.shell = McsShell::Sh;
        meta.residual_cost = 0;
        meta.total_cost = meta.body_cost;
        meta.model = None;

        let script = McsScript {
            metadata: meta,
            body: "sed -i 's/a/b/g' README.md".to_owned(),
            deleted_files: Vec::new(),
            replaced_files: Vec::new(),
            residual: RawBytes::default(),
        };

        let rendered = script.render();
        let text = String::from_utf8(rendered.0.clone()).unwrap();
        assert!(text.starts_with("#!/bin/sh\n"));
        assert!(text.contains("set -eu\n"));
        assert!(!text.contains(MCS_RESIDUAL_MARKER));

        let parsed = McsScript::parse(rendered.as_slice()).expect("parse zero residual");
        assert_eq!(parsed, script);
    }

    #[test]
    fn heredoc_delimiter_avoids_collision() {
        // A literal line matching DEFAULT_HEREDOC_DELIMITER must force a salted delimiter.
        let residual = format!("diff --git a/a.txt b/a.txt\n{DEFAULT_HEREDOC_DELIMITER}\n+hello\n");
        let delim = select_heredoc_delimiter(residual.as_bytes());
        assert_ne!(delim, DEFAULT_HEREDOC_DELIMITER);
        assert!(delim.starts_with("__MCS_RESIDUAL_"));

        let script = McsScript {
            metadata: sample_metadata(),
            body: "true".to_owned(),
            deleted_files: Vec::new(),
            replaced_files: Vec::new(),
            residual: RawBytes::from(residual.as_bytes()),
        };
        let rendered = script.render();
        let parsed = McsScript::parse(rendered.as_slice()).expect("parse collided delimiter");
        assert_eq!(parsed, script);
    }

    #[test]
    fn mdl_scoring_bytes_and_lines() {
        let body = "find src -name '*.rs' -print0 | xargs -0 sed -i 's/a/b/g'\n";
        let residual = b"line1\nline2\nline3\n";

        let bytes_score = score_mdl(body, residual, McsMetric::Bytes);
        assert_eq!(bytes_score.body_cost, body.trim().len());
        assert_eq!(bytes_score.residual_cost, residual.len());
        assert_eq!(
            bytes_score.total_cost,
            bytes_score.body_cost + bytes_score.residual_cost
        );

        let lines_score = score_mdl(body, residual, McsMetric::Lines);
        assert_eq!(lines_score.body_cost, 1);
        assert_eq!(lines_score.residual_cost, 3);
        assert_eq!(lines_score.total_cost, 4);

        let worse = MdlScore {
            metric: McsMetric::Lines,
            body_cost: 2,
            residual_cost: 3,
            total_cost: 5,
        };
        assert!(lines_score.is_strictly_better_than(&worse, 1));
        assert!(!worse.is_strictly_better_than(&lines_score, 1));
        assert!(!lines_score.is_strictly_better_than(&lines_score, 1));
    }

    #[test]
    fn apply_proposal_modes() {
        let p_replace = McsProposal {
            mode: McsActionMode::Replace,
            script: "sed -i 's/x/y/g' a.txt".to_owned(),
            hypothesis: "replace x with y".to_owned(),
        };
        let body = apply_proposal_body("old", &p_replace).unwrap();
        assert_eq!(body, "sed -i 's/x/y/g' a.txt");

        let p_append = McsProposal {
            mode: McsActionMode::Append,
            script: "jq '.v = 2' b.json > b.tmp && mv b.tmp b.json".to_owned(),
            hypothesis: "bump version".to_owned(),
        };
        let body2 = apply_proposal_body(&body, &p_append).unwrap();
        assert_eq!(
            body2,
            "sed -i 's/x/y/g' a.txt\njq '.v = 2' b.json > b.tmp && mv b.tmp b.json"
        );

        let p_done = McsProposal {
            mode: McsActionMode::Done,
            script: String::new(),
            hypothesis: "minimal".to_owned(),
        };
        assert!(apply_proposal_body(&body2, &p_done).is_none());
    }

    #[test]
    fn linter_accepts_valid_and_rejects_unsafe_scripts() {
        let tools: Vec<String> = DEFAULT_ALLOWED_TOOLS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();

        assert!(lint_script(
            "# rename symbol\nfind src -name '*.rs' -print0 | xargs -0 sed -i 's/Old/New/g'\n",
            &tools
        )
        .is_ok());

        assert!(lint_script("   \n\t", &tools).is_err());
        assert!(lint_script(
            "export PATH=/usr/bin:$PATH\ncurl https://example.com",
            &tools
        )
        .is_err());
        assert!(lint_script("/usr/bin/curl https://example.com", &tools).is_err());
        assert!(lint_script("rm -rf .git/HEAD", &tools).is_err());
        assert!(lint_script("cat ../../etc/passwd", &tools).is_err());
        assert!(lint_script("cd /tmp && ls", &tools).is_err());
        assert!(lint_script("git push origin main", &tools).is_err());
    }

    #[test]
    fn summarize_residual_patterns_detects_repeated_substitutions_and_stats() {
        let diff = b"diff --git a/src/a.rs b/src/a.rs\n\
--- a/src/a.rs\n\
+++ b/src/a.rs\n\
@@ -1 +1 @@\n\
-fn a(c: &LegacyClient) {}\n\
+fn a(c: &HttpClient) {}\n\
diff --git a/src/b.rs b/src/b.rs\n\
--- a/src/b.rs\n\
+++ b/src/b.rs\n\
@@ -1 +1 @@\n\
-fn b(c: &LegacyClient) {}\n\
+fn b(c: &HttpClient) {}\n";

        let (stat, hints) = summarize_residual_patterns(diff);
        assert!(stat.contains("src/a.rs | +1 -1"));
        assert!(stat.contains("src/b.rs | +1 -1"));
        assert!(hints.iter().any(|h| h.contains("LegacyClient")
            && h.contains("HttpClient")
            && h.contains("2 occurrences")));
    }

    #[test]
    fn compact_unified_diff_strips_redundant_text_headers_and_preserves_binary() {
        let raw = concat!(
            "diff --git a/README.md b/README.md\n",
            "index 0123456789abcdef0123456789abcdef01234567..fedcba9876543210fedcba9876543210fedcba98 100644\n",
            "--- a/README.md\n",
            "+++ b/README.md\n",
            "@@ -170,0 +171,4 @@ ## Documentation\n",
            "+### Guides\n",
            "+\n",
            "+- [How `git-untangle` and `git-mcs` Work](docs/how-it-works.md) — A developer-friendly walkthrough of the commit decomposition and Minimum Change Script algorithms, why they work, and when to use each.\n",
            "+\n",
            "diff --git a/bin.dat b/bin.dat\n",
            "index eaf36c1daccfdf325514461cd1a2ffbc139b5464..cf408f3b73c016dff811028f082e3e2277146661 100644\n",
            "GIT binary patch\n",
            "literal 5\n",
            "McmZQzWMW|j000~S4FCWD\n",
            "\n"
        );
        let compact = compact_unified_diff(raw.as_bytes());
        let compact_str = std::str::from_utf8(&compact).unwrap();

        // Text section drops diff --git, index, and trailing hunk context.
        assert!(!compact_str.contains("diff --git a/README.md"));
        assert!(!compact_str.contains("0123456789abcdef"));
        assert!(!compact_str.contains("## Documentation"));
        assert!(compact_str.starts_with("--- a/README.md\n+++ b/README.md\n@@ -170,0 +171,4 @@\n"));

        // Text-only README.md insert is strictly smaller than a 321-byte awk line-number insert.
        let readme_only =
            compact_unified_diff(&raw.as_bytes()[..raw.find("diff --git a/bin.dat").unwrap()]);
        assert!(
            readme_only.len() < 321,
            "expected compacted README diff ({}B) to be smaller than 321B awk insert",
            readme_only.len()
        );

        // Binary section stays intact.
        assert!(compact_str.contains("diff --git a/bin.dat b/bin.dat\nindex eaf36c1d"));
        assert!(compact_str.contains("GIT binary patch\n"));

        // summarize_residual_patterns still recognizes files without diff --git headers.
        let (stat, _) = summarize_residual_patterns(&readme_only);
        assert!(stat.contains("README.md | +4 -0"), "stat was: {stat}");
    }
}
