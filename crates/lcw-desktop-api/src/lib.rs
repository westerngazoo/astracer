//! Shared serde types for the Live Code Walk UI hosts (Tauri backend, VS Code
//! extension via `lcw view-data`) and the wasm frontend. No Tauri or wasm
//! dependencies — by default only `lcw-core` + `serde`; the `host` feature
//! adds [`host`], the native operations every host answers the UI with.

use lcw_core::{GroupBox, ReportSnapshot};
use serde::{Deserialize, Serialize};

mod explain;
#[cfg(feature = "host")]
pub mod host;

pub use explain::{explain_prompt, EXPLAIN_SYSTEM_PROMPT};

/// A fully laid-out analysis result returned by `analyze_repo`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphView {
    pub report: ReportSnapshot,
    pub positions: Vec<[f32; 2]>,
    /// One box per crate. Older fixtures omit this field.
    #[serde(default)]
    pub groups: Vec<GroupBox>,
    /// Canonical repository root from the last analyze (for resolving relative paths).
    #[serde(default)]
    pub repo_root: String,
}

/// Streaming progress emitted on the `analyze-progress` event channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub phase: String,
    pub message: String,
}

/// Metrics forwarded to the LLM explainer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplainMetrics {
    pub cyclomatic: u32,
    pub lines_of_code: u32,
    pub parameters: u32,
    pub max_nesting: u32,
    pub allocations: u32,
}

/// Context assembled from a node card + source snippet for function explanation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainContext {
    pub qualified_name: String,
    pub kind: String,
    pub file: String,
    pub start_line: u32,
    pub end_line: u32,
    pub metrics: ExplainMetrics,
    pub fan_in: usize,
    pub fan_out: usize,
    pub callers: Vec<String>,
    pub callees: Vec<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_tree_summary: Option<String>,
}

/// Arguments for the `analyze_repo` Tauri command (camelCase on the wire).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyzeArgs {
    pub path: String,
    pub semantic: bool,
    pub use_cache: bool,
    /// Fast-mode language id (`rust`, `cpp`, …). Overrides `livewalk.toml` for this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Arguments for the `control_flow` command / `controlFlow` request: the
/// diagram of one function (ADR 0002).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlFlowArgs {
    /// The analyzed repository root.
    pub path: String,
    /// The function's exact qualified name in the graph.
    pub symbol: String,
    /// The graph's language (as in [`AnalyzeArgs::language`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// One language the repo scanner found (or the config default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanguageChoice {
    pub id: String,
    pub label: String,
}

/// Arguments for `discover_repo_languages`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverLanguagesArgs {
    pub path: String,
}

/// Arguments for the `read_source_snippet` Tauri command (camelCase on the wire).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadSourceSnippetArgs {
    pub file: String,
    pub start_line: u32,
    pub end_line: u32,
    /// When `file` is repo-relative, join with this root before reading.
    #[serde(default)]
    pub repo_root: String,
    /// Return the whole file (up to [`lcw_core::SNIPPET_WHOLE_FILE_MAX`] lines).
    #[serde(default)]
    pub whole_file: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcw_core::{GraphSnapshot, ReportSnapshot, Summary, Vertical};

    #[test]
    fn graph_view_roundtrip() {
        let view = GraphView {
            report: ReportSnapshot {
                vertical: Vertical::Unknown,
                summary: Summary::default(),
                graph: GraphSnapshot::default(),
                metrics: Vec::new(),
                diagnostics: Vec::new(),
                suggestions: Vec::new(),
            },
            positions: vec![[1.0, 2.0], [3.0, 4.0]],
            groups: Vec::new(),
            repo_root: String::new(),
        };
        let json = serde_json::to_string(&view).unwrap();
        let back: GraphView = serde_json::from_str(&json).unwrap();
        assert_eq!(back.positions, view.positions);
        assert_eq!(back.groups.len(), view.groups.len());
    }

    #[test]
    fn explain_context_camel_case_roundtrip() {
        let ctx = ExplainContext {
            qualified_name: "app::run".into(),
            kind: "function".into(),
            file: "main.rs".into(),
            start_line: 1,
            end_line: 10,
            metrics: ExplainMetrics {
                cyclomatic: 2,
                lines_of_code: 9,
                parameters: 0,
                max_nesting: 1,
                allocations: 0,
            },
            fan_in: 1,
            fan_out: 3,
            callers: vec!["main".into()],
            callees: vec![],
            source: "fn run() {}".into(),
            call_tree_summary: None,
        };
        let json = serde_json::to_string(&ctx).unwrap();
        assert!(json.contains("qualifiedName"));
        assert!(json.contains("startLine"));
        let back: ExplainContext = serde_json::from_str(&json).unwrap();
        assert_eq!(ctx, back);
    }

    #[test]
    fn analyze_args_camel_case() {
        let args = AnalyzeArgs {
            path: "/tmp/repo".into(),
            semantic: true,
            use_cache: false,
            language: Some("cpp".into()),
        };
        let json = serde_json::to_string(&args).unwrap();
        assert!(json.contains("useCache"));
        assert!(json.contains("language"));
        let back: AnalyzeArgs = serde_json::from_str(&json).unwrap();
        assert_eq!(args, back);
    }

    #[test]
    fn read_source_args_camel_case() {
        let args = ReadSourceSnippetArgs {
            file: "lib.rs".into(),
            start_line: 5,
            end_line: 20,
            repo_root: "/tmp/repo".into(),
            whole_file: false,
        };
        let json = serde_json::to_string(&args).unwrap();
        assert!(json.contains("startLine"));
        assert!(json.contains("wholeFile"));
        let back: ReadSourceSnippetArgs = serde_json::from_str(&json).unwrap();
        assert_eq!(args, back);
    }
}
