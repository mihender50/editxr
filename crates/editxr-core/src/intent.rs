//! Natural language intent classification and deterministic structural autoformatting (spec §10, §19A).
//!
//! Integrates `TypeSafe` Jev System One judgments to route natural language editor
//! instructions into typed operations (`table_convert`, `format_code`,
//! `create_callout`, `heading_structure`, `other`) and executes safe,
//! deterministic `CommonMark` structural transformations.

use core::fmt;

/// Minimum confidence threshold required to execute intent without user confirmation.
pub const INTENT_CONFIDENCE_THRESHOLD: f64 = 0.70;

/// Target editor operation classified from natural language instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetOperation {
    /// Convert bullet list or plain text into a structured Markdown table.
    TableConvert,
    /// Format or wrap text into a fenced code block with optional syntax highlighting.
    FormatCode,
    /// Wrap text into a CommonMark/GitHub Flavored Markdown admonition or callout block.
    CreateCallout,
    /// Change heading levels, restructure outline hierarchy, or adjust fold structure.
    HeadingStructure,
    /// Command cannot be mapped to a standard bounded editor transformation.
    Other,
}

impl TargetOperation {
    /// Canonical wire string representation matching `TypeSafe` Jev criteria keys.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::TableConvert => "table_convert",
            Self::FormatCode => "format_code",
            Self::CreateCallout => "create_callout",
            Self::HeadingStructure => "heading_structure",
            Self::Other => "other",
        }
    }

    /// Parses a string into a [`TargetOperation`]. Case-insensitive.
    #[must_use]
    pub fn from_wire(s: &str) -> Self {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("table_convert") || trimmed.eq_ignore_ascii_case("table") {
            Self::TableConvert
        } else if trimmed.eq_ignore_ascii_case("format_code")
            || trimmed.eq_ignore_ascii_case("code")
            || trimmed.eq_ignore_ascii_case("code_fence")
        {
            Self::FormatCode
        } else if trimmed.eq_ignore_ascii_case("create_callout")
            || trimmed.eq_ignore_ascii_case("callout")
            || trimmed.eq_ignore_ascii_case("admonition")
        {
            Self::CreateCallout
        } else if trimmed.eq_ignore_ascii_case("heading_structure")
            || trimmed.eq_ignore_ascii_case("heading")
            || trimmed.eq_ignore_ascii_case("outline")
        {
            Self::HeadingStructure
        } else {
            Self::Other
        }
    }

    /// Human-readable display label.
    #[must_use]
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::TableConvert => "Convert to Table",
            Self::FormatCode => "Format as Code Fence",
            Self::CreateCallout => "Create Callout Block",
            Self::HeadingStructure => "Restructure Heading Outline",
            Self::Other => "Other / Unmapped Operation",
        }
    }
}

impl fmt::Display for TargetOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Request payload describing user intent and selected text context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentRequest {
    /// Natural language user instruction or prompt.
    pub user_prompt: String,
    /// Currently selected text in the document editor.
    pub selected_text: String,
    /// Requested evaluation model (e.g. `"jev-latest"` or `"jev-1.13.0"`).
    pub model: String,
}

impl IntentRequest {
    /// Creates a new intent request with default model `"jev-latest"`.
    #[must_use]
    pub fn new(user_prompt: impl Into<String>, selected_text: impl Into<String>) -> Self {
        Self {
            user_prompt: user_prompt.into(),
            selected_text: selected_text.into(),
            model: "jev-latest".to_string(),
        }
    }

    /// Overrides the evaluation model identifier.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }
}

/// Classification outcome from intent evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct IntentClassification {
    /// The classified target editor operation.
    pub target_operation: TargetOperation,
    /// Confidence score in range 0.0..=1.0.
    pub confidence: f64,
    /// Diagnostic explanation or criteria rationale.
    pub rationale: Option<String>,
}

impl IntentClassification {
    /// Returns true if the classification exceeds the actionability threshold.
    #[must_use]
    pub fn is_actionable(&self) -> bool {
        self.target_operation != TargetOperation::Other
            && self.confidence >= INTENT_CONFIDENCE_THRESHOLD
    }
}

/// Errors that can occur during intent evaluation or transformation.
#[derive(Debug, Clone, PartialEq)]
pub enum IntentError {
    /// Evaluation failed or model service returned an error.
    EvaluationFailed(String),
    /// Request payload was malformed or missing required content.
    InvalidPayload(String),
    /// Transformation could not be deterministically applied to the selected text.
    TransformationFailed(String),
    /// User prompt was ambiguous and confidence fell below the safe execution bar.
    AmbiguousIntent {
        /// The original user prompt.
        prompt: String,
        /// The computed confidence score.
        confidence: f64,
    },
}

impl fmt::Display for IntentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EvaluationFailed(msg) => write!(f, "intent evaluation failed: {msg}"),
            Self::InvalidPayload(msg) => write!(f, "invalid intent payload: {msg}"),
            Self::TransformationFailed(msg) => write!(f, "intent transformation failed: {msg}"),
            Self::AmbiguousIntent { prompt, confidence } => {
                write!(
                    f,
                    "ambiguous intent (confidence {confidence:.2} < {INTENT_CONFIDENCE_THRESHOLD:.2}) for prompt: {prompt:?}"
                )
            }
        }
    }
}

impl std::error::Error for IntentError {}

/// Contract for evaluating natural language intent against `TypeSafe` Jev or fallback rules.
pub trait JevIntentEvaluator: Send + Sync {
    /// Classifies user prompt into a typed [`IntentClassification`].
    ///
    /// # Errors
    ///
    /// Returns [`IntentError`] if evaluation fails.
    fn evaluate_intent(&self, request: &IntentRequest)
        -> Result<IntentClassification, IntentError>;
}

/// Deterministic, offline rule-based intent evaluator.
///
/// Implements fast keyword, pattern, and token density heuristics when running
/// offline or prior to network dispatch.
#[derive(Debug, Default, Clone, Copy)]
pub struct RuleBasedIntentEvaluator;

impl RuleBasedIntentEvaluator {
    /// Creates a new rule-based evaluator.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl JevIntentEvaluator for RuleBasedIntentEvaluator {
    fn evaluate_intent(
        &self,
        request: &IntentRequest,
    ) -> Result<IntentClassification, IntentError> {
        let prompt_lower = request.user_prompt.to_lowercase();
        let prompt = prompt_lower.trim();

        if prompt.is_empty() {
            return Err(IntentError::InvalidPayload("user_prompt is empty".into()));
        }

        let has_selection = !request.selected_text.trim().is_empty();

        // 1. Table conversion heuristics
        let is_table = prompt.contains("table")
            || prompt.contains("tabular")
            || prompt.contains("column")
            || prompt.contains("columns")
            || prompt.contains("csv")
            || prompt.contains("tsv")
            || prompt.contains("grid");

        // 2. Code fence formatting heuristics
        let is_code = prompt.contains("code")
            || prompt.contains("fence")
            || prompt.contains("syntax")
            || prompt.contains("format as code")
            || prompt.contains("wrap in code")
            || prompt.contains("codeblock")
            || prompt.contains("code block")
            || prompt.contains("backticks")
            || prompt.starts_with("rust")
            || prompt.starts_with("python")
            || prompt.starts_with("json")
            || prompt.starts_with("bash")
            || prompt.starts_with("sh");

        // 3. Callout / admonition block heuristics
        let is_callout = prompt.contains("callout")
            || prompt.contains("admonition")
            || prompt.contains("note")
            || prompt.contains("warning")
            || prompt.contains("tip")
            || prompt.contains("important")
            || prompt.contains("caution")
            || prompt.contains("alert")
            || prompt.contains("blockquote");

        // 4. Heading structure heuristics
        let is_heading = prompt.contains("heading")
            || prompt.contains("title")
            || prompt.contains("subheading")
            || prompt.contains("outline")
            || prompt.contains("h1")
            || prompt.contains("h2")
            || prompt.contains("h3")
            || prompt.contains("h4")
            || prompt.contains("promote")
            || prompt.contains("demote")
            || prompt.contains("fold structure");

        let (operation, confidence, rationale) = if is_table {
            let conf = if has_selection && (prompt.contains("convert") || prompt.contains("list")) {
                0.95
            } else if has_selection {
                0.85
            } else {
                0.55
            };
            (
                TargetOperation::TableConvert,
                conf,
                "Clear intent to transform structured text into a Markdown table",
            )
        } else if is_code {
            let conf = if has_selection { 0.92 } else { 0.50 };
            (
                TargetOperation::FormatCode,
                conf,
                "Clear intent to format text as a fenced code block",
            )
        } else if is_callout {
            let conf = if has_selection { 0.90 } else { 0.50 };
            (
                TargetOperation::CreateCallout,
                conf,
                "Clear intent to construct an admonition or callout block",
            )
        } else if is_heading {
            let conf = if has_selection { 0.88 } else { 0.50 };
            (
                TargetOperation::HeadingStructure,
                conf,
                "Clear intent to alter heading outline level or hierarchy",
            )
        } else {
            (
                TargetOperation::Other,
                0.20,
                "Command cannot be mapped to a standard bounded editor transformation",
            )
        };

        Ok(IntentClassification {
            target_operation: operation,
            confidence,
            rationale: Some(rationale.to_string()),
        })
    }
}

/// Executes a deterministic `CommonMark` structural transformation for a classified operation.
///
/// # Errors
///
/// Returns [`IntentError::TransformationFailed`] if the operation is unsupported or cannot
/// be formatted from the selected text.
pub fn execute_intent_transform(
    operation: TargetOperation,
    prompt: &str,
    selected_text: &str,
) -> Result<String, IntentError> {
    match operation {
        TargetOperation::TableConvert => transform_to_table(prompt, selected_text),
        TargetOperation::FormatCode => Ok(transform_to_code_fence(prompt, selected_text)),
        TargetOperation::CreateCallout => Ok(transform_to_callout(prompt, selected_text)),
        TargetOperation::HeadingStructure => Ok(transform_heading_structure(prompt, selected_text)),
        TargetOperation::Other => Err(IntentError::TransformationFailed(
            "cannot transform text for unmapped 'other' operation".to_string(),
        )),
    }
}

/// Parses a single line into cell values using common delimiters.
fn parse_table_row(line: &str, custom_col_count: usize) -> Vec<String> {
    let stripped = line.trim_start_matches(['-', '*', '+']).trim_start();
    let stripped = if let Some(rest) = stripped.strip_prefix(|c: char| c.is_ascii_digit()) {
        rest.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')')
            .trim_start()
    } else {
        stripped
    };

    if stripped.contains('|') {
        stripped
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    } else if stripped.contains('\t') {
        stripped
            .split('\t')
            .map(str::trim)
            .map(ToString::to_string)
            .collect()
    } else if stripped.contains(':') {
        let mut parts = Vec::new();
        if let Some((first, rest)) = stripped.split_once(':') {
            parts.push(first.trim().to_string());
            let rest = rest.trim();
            if custom_col_count >= 3 {
                let rest_tokens: Vec<&str> = rest.split_whitespace().collect();
                if rest_tokens.len() >= 2 {
                    parts.push(rest_tokens[0].to_string());
                    parts.push(rest_tokens[1..].join(" "));
                } else {
                    parts.push(rest.to_string());
                }
            } else {
                parts.push(rest.to_string());
            }
        } else {
            parts.push(stripped.to_string());
        }
        parts
    } else if stripped.contains(',') {
        stripped
            .split(',')
            .map(str::trim)
            .map(ToString::to_string)
            .collect()
    } else {
        vec![stripped.to_string()]
    }
}

/// Transforms lines or bullet lists into a GitHub Flavored Markdown table.
fn transform_to_table(prompt: &str, selected_text: &str) -> Result<String, IntentError> {
    let lines: Vec<&str> = selected_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    if lines.is_empty() {
        return Err(IntentError::TransformationFailed(
            "selected text is empty; table conversion requires at least one row".to_string(),
        ));
    }

    let custom_headers = extract_table_headers_from_prompt(prompt);
    let custom_col_count = custom_headers.as_ref().map_or(0, Vec::len);

    let mut parsed_rows: Vec<Vec<String>> = Vec::with_capacity(lines.len());
    let mut max_cols = 0;

    for line in lines {
        let cells = parse_table_row(line, custom_col_count);
        if cells.len() > max_cols {
            max_cols = cells.len();
        }
        parsed_rows.push(cells);
    }

    if max_cols == 0 {
        max_cols = 1;
    }

    let headers: Vec<String> = if let Some(custom) = custom_headers {
        let mut h = custom;
        while h.len() < max_cols {
            h.push(format!("Column {}", h.len() + 1));
        }
        h
    } else {
        (1..=max_cols).map(|i| format!("Column {i}")).collect()
    };

    let col_count = headers.len().max(max_cols);
    let mut out = String::new();

    // Header row
    out.push_str("| ");
    for (i, h) in headers.iter().enumerate() {
        out.push_str(h);
        if i + 1 < col_count {
            out.push_str(" | ");
        }
    }
    out.push_str(" |\n");

    // Separator row
    out.push_str("| ");
    for i in 0..col_count {
        out.push_str(":---");
        if i + 1 < col_count {
            out.push_str(" | ");
        }
    }
    out.push_str(" |\n");

    // Data rows
    for row in parsed_rows {
        out.push_str("| ");
        for col_idx in 0..col_count {
            let cell = row.get(col_idx).map_or("", String::as_str);
            out.push_str(cell);
            if col_idx + 1 < col_count {
                out.push_str(" | ");
            }
        }
        out.push_str(" |\n");
    }

    Ok(out)
}

/// Extracts header names mentioned in natural language prompt (e.g. "comparing item, cost, and frequency").
fn extract_table_headers_from_prompt(prompt: &str) -> Option<Vec<String>> {
    let lower = prompt.to_lowercase();
    let marker = if let Some(idx) = lower.find("comparing") {
        Some(idx + "comparing".len())
    } else if let Some(idx) = lower.find("columns for") {
        Some(idx + "columns for".len())
    } else if let Some(idx) = lower.find("headers") {
        Some(idx + "headers".len())
    } else {
        lower
            .find("with columns")
            .map(|idx| idx + "with columns".len())
    };

    let start_idx = marker?;

    let slice = prompt[start_idx..].trim();
    let end_idx = slice.find(['.', ';', '\n']).unwrap_or(slice.len());
    let list_str = &slice[..end_idx];

    let words: Vec<String> = list_str
        .replace(" and ", ",")
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
            }
        })
        .collect();

    if words.is_empty() {
        None
    } else {
        Some(words)
    }
}

/// Wraps selected text into a fenced code block with optional language tag.
fn transform_to_code_fence(prompt: &str, selected_text: &str) -> String {
    let lang = detect_programming_language(prompt);
    let mut out = String::new();
    out.push_str("```");
    if let Some(l) = lang {
        out.push_str(l);
    }
    out.push('\n');
    out.push_str(selected_text.trim_end());
    out.push_str("\n```\n");
    out
}

/// Detects language identifier from user prompt.
fn detect_programming_language(prompt: &str) -> Option<&'static str> {
    let lower = prompt.to_lowercase();
    if lower.contains("rust") {
        Some("rust")
    } else if lower.contains("python") || lower.contains("py") {
        Some("python")
    } else if lower.contains("json") {
        Some("json")
    } else if lower.contains("bash") || lower.contains("shell") || lower.contains("sh") {
        Some("bash")
    } else if lower.contains("javascript") || lower.contains("js") {
        Some("javascript")
    } else if lower.contains("typescript") || lower.contains("ts") {
        Some("typescript")
    } else if lower.contains("yaml") || lower.contains("yml") {
        Some("yaml")
    } else if lower.contains("toml") {
        Some("toml")
    } else if lower.contains("html") {
        Some("html")
    } else if lower.contains("css") {
        Some("css")
    } else if lower.contains("sql") {
        Some("sql")
    } else if lower.contains("markdown") || lower.contains("md") {
        Some("markdown")
    } else {
        None
    }
}

/// Wraps selected text into a GitHub / `CommonMark` callout block.
fn transform_to_callout(prompt: &str, selected_text: &str) -> String {
    let callout_type = detect_callout_type(prompt);
    let mut out = String::new();
    out.push_str("> [!");
    out.push_str(callout_type);
    out.push_str("]\n");

    for line in selected_text.lines() {
        out.push_str("> ");
        out.push_str(line.trim_end());
        out.push('\n');
    }

    out
}

/// Detects callout alert type from prompt.
fn detect_callout_type(prompt: &str) -> &'static str {
    let lower = prompt.to_lowercase();
    if lower.contains("warning") {
        "WARNING"
    } else if lower.contains("tip") {
        "TIP"
    } else if lower.contains("important") {
        "IMPORTANT"
    } else if lower.contains("caution") {
        "CAUTION"
    } else {
        "NOTE"
    }
}

/// Modifies heading levels or outline hierarchy.
fn transform_heading_structure(prompt: &str, selected_text: &str) -> String {
    let target_level = detect_heading_level(prompt);
    let mut out = String::new();

    for line in selected_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }

        let content = trimmed.trim_start_matches('#').trim_start();
        for _ in 0..target_level {
            out.push('#');
        }
        out.push(' ');
        out.push_str(content);
        out.push('\n');
    }

    out
}

/// Detects target heading level (1..=6) from prompt.
fn detect_heading_level(prompt: &str) -> usize {
    let lower = prompt.to_lowercase();
    if lower.contains("h1") || lower.contains("heading 1") || lower.contains("level 1") {
        1
    } else if lower.contains("h2") || lower.contains("heading 2") || lower.contains("level 2") {
        2
    } else if lower.contains("h3") || lower.contains("heading 3") || lower.contains("level 3") {
        3
    } else if lower.contains("h4") || lower.contains("heading 4") || lower.contains("level 4") {
        4
    } else if lower.contains("h5") || lower.contains("heading 5") || lower.contains("level 5") {
        5
    } else if lower.contains("h6") || lower.contains("heading 6") || lower.contains("level 6") {
        6
    } else {
        2
    }
}
