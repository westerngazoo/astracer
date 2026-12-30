//! Layer 1 seam: the closed interface every language front end implements
//! (Principle I). Swapping tree-sitter for a semantic rust-analyzer backend is
//! just a different `LanguageAdapter` impl behind this trait.

use std::path::{Path, PathBuf};

use crate::control_flow::ControlFlow;
use crate::fragment::FileFragment;
use crate::graph::CodeGraph;
use crate::source::SourceFile;
use crate::workspace::CrateGraph;

/// Project facts resolution may use beyond the sources themselves.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolveContext<'a> {
    /// The workspace's crates and their dependencies (Rust). A call never
    /// binds to a crate the caller's crate does not depend on.
    pub crates: Option<&'a CrateGraph>,
    /// The analyzed repository root. Adapters that derive module names from
    /// file paths (Python, TypeScript, C++) strip it so a name never carries
    /// the absolute location of the checkout.
    pub root: Option<&'a Path>,
}

impl ResolveContext<'_> {
    /// `path` relative to [`root`](Self::root), or `path` itself when there is
    /// no root or `path` lies outside it.
    pub fn relative<'p>(&self, path: &'p Path) -> &'p Path {
        self.root
            .and_then(|root| path.strip_prefix(root).ok())
            .unwrap_or(path)
    }
}

/// Errors an adapter can raise. Parsing is best-effort: an adapter should
/// prefer skipping a broken file (and reporting it) over aborting the run.
#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("failed to parse {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("adapter error: {0}")]
    Other(String),
}

/// A language front end that turns source files into a [`CodeGraph`].
pub trait LanguageAdapter: Send + Sync {
    /// Stable identifier, e.g. `"treesitter-rust"`.
    fn name(&self) -> &'static str;

    /// File extensions this adapter handles, without the dot, e.g. `["rs"]`.
    fn extensions(&self) -> &'static [&'static str];

    /// Parse a batch of files into a single graph. Cross-file resolution is
    /// the adapter's responsibility.
    fn parse(&self, files: &[SourceFile]) -> Result<CodeGraph, AdapterError>;

    /// Whether this adapter supports the incremental extract/resolve split.
    ///
    /// When `true`, the engine caches per-file [`FileFragment`]s by content
    /// hash and only re-runs [`extract_fragment`](Self::extract_fragment) on
    /// files that changed, then links everything with
    /// [`resolve_fragments`](Self::resolve_fragments). Default: `false` (the
    /// engine falls back to the whole-batch [`parse`](Self::parse)).
    fn supports_incremental(&self) -> bool {
        false
    }

    /// Extract one file's [`FileFragment`] — its definitions plus unresolved
    /// call sites — without any cross-file linking. Must be a pure function of
    /// the file's path + text so the result is safely cacheable.
    ///
    /// Only called when [`supports_incremental`](Self::supports_incremental)
    /// returns `true`; the default errors.
    fn extract_fragment(&self, file: &SourceFile) -> Result<FileFragment, AdapterError> {
        let _ = file;
        Err(AdapterError::Other(
            "this adapter does not support incremental extraction".into(),
        ))
    }

    /// Link a set of fragments into one [`CodeGraph`] (the global cross-file
    /// resolution pass). The result must not depend on whether a given fragment
    /// was freshly extracted or served from cache.
    ///
    /// Only called when [`supports_incremental`](Self::supports_incremental)
    /// returns `true`; the default errors.
    fn resolve_fragments(&self, fragments: &[FileFragment]) -> Result<CodeGraph, AdapterError> {
        let _ = fragments;
        Err(AdapterError::Other(
            "this adapter does not support incremental resolution".into(),
        ))
    }

    /// [`parse`](Self::parse) with project context. Adapters that cannot use
    /// the context ignore it (the default).
    fn parse_with(
        &self,
        files: &[SourceFile],
        ctx: &ResolveContext,
    ) -> Result<CodeGraph, AdapterError> {
        let _ = ctx;
        self.parse(files)
    }

    /// [`resolve_fragments`](Self::resolve_fragments) with project context.
    fn resolve_fragments_with(
        &self,
        fragments: &[FileFragment],
        ctx: &ResolveContext,
    ) -> Result<CodeGraph, AdapterError> {
        let _ = ctx;
        self.resolve_fragments(fragments)
    }

    /// The control flow of the function called `name` whose definition
    /// starts nearest `near_line` (1-based) in `source`, for a diagram
    /// (ADR 0002). `None` when there is no such function with a body, or
    /// this language has no builder yet (the default).
    fn control_flow(&self, source: &str, name: &str, near_line: u32) -> Option<ControlFlow> {
        let _ = (source, name, near_line);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_strips_the_root() {
        let root = Path::new("/home/u/proj");
        let ctx = ResolveContext {
            root: Some(root),
            ..Default::default()
        };
        assert_eq!(
            ctx.relative(Path::new("/home/u/proj/pkg/mod.py")),
            Path::new("pkg/mod.py")
        );
    }

    #[test]
    fn relative_keeps_paths_outside_the_root_or_without_one() {
        let ctx = ResolveContext {
            root: Some(Path::new("/home/u/proj")),
            ..Default::default()
        };
        // A sibling that merely shares a string prefix is not inside the root.
        let outside = Path::new("/home/u/project2/app.py");
        assert_eq!(ctx.relative(outside), outside);
        let rel = Path::new("pkg/mod.py");
        assert_eq!(ResolveContext::default().relative(rel), rel);
    }
}
