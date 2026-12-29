//! Layer-1 *fragment* types for incremental analysis.
//!
//! A [`FileFragment`] is one source file's contribution to the call graph
//! **before global resolution**: the function/method definitions it declares
//! plus its unresolved call sites. It is a pure function of that file's path +
//! text, so the engine can cache it by content hash and re-extract only the
//! files that actually changed (plan / Manifesto: incremental analysis for
//! giant repos). Linking calls to their definitions across files is then a
//! cheap second pass over the union of fragments
//! ([`LanguageAdapter::resolve_fragments`]).
//!
//! The default tree-sitter adapter opts in; adapters that cannot cheaply
//! separate extraction from resolution simply don't, and the engine falls back
//! to the whole-batch [`LanguageAdapter::parse`].
//!
//! [`LanguageAdapter::resolve_fragments`]: crate::adapter::LanguageAdapter::resolve_fragments
//! [`LanguageAdapter::parse`]: crate::adapter::LanguageAdapter::parse

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::graph::{Node, SourceSpan};

/// How a call site was written. Kept alongside the raw call so resolution can
/// pick the right [`EdgeKind`] once the target is known, without re-parsing.
///
/// [`EdgeKind`]: crate::graph::EdgeKind
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    /// `foo()` — free/associated function call resolved by path.
    Direct,
    /// `x.foo()` — method call (receiver-based).
    Method,
    /// `Type::foo()` — associated call by type path.
    Associated,
    /// `foo!(...)` — macro invocation.
    Macro,
    /// The callee is *started*, not called: the argument of a spawn call, or
    /// the synthetic node for a spawned closure. Resolves to an
    /// [`EdgeKind::Spawn`] edge, and only ever to a definition — an
    /// unresolvable spawn target is dropped rather than turned into an
    /// external placeholder, because a thread root that is not really there
    /// would be an invented one.
    ///
    /// [`EdgeKind::Spawn`]: crate::graph::EdgeKind::Spawn
    Spawn,
}

/// A single unresolved call site captured during per-file extraction.
///
/// The callee is stored *as written* (`path` + `short`) rather than as a node
/// id, because the target may live in another file that is resolved later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawCall {
    /// Fully qualified name of the enclosing caller (its definition's
    /// `qualified_name`); used to find the caller node after resolution.
    pub caller: String,
    /// Syntactic class of the call.
    pub kind: CallKind,
    /// Callee as written, e.g. `Type::foo`, `foo`, `bar`.
    pub path: String,
    /// Last path segment — the resolvable short name.
    pub short: String,
    /// The receiver's type (as written, path included) when the adapter could
    /// infer it cheaply: `Parser` for `self.expect()` inside `impl Parser`, or
    /// for `p.expect()` with `p: &Parser`; the impl type for `Self::f()`. `None`
    /// means unknown, and resolution must then stay conservative. Optional in
    /// the serialized form so fragments written before it existed still load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<String>,
    /// Call-site location. Its `file` field is fragment-local (there is only
    /// one file per fragment) and is remapped during resolution.
    pub call_site: SourceSpan,
    /// The call runs once per iteration: it sits in a loop body or in a
    /// closure passed to an iterator adapter (see [`crate::Edge::loop_site`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_loop: bool,
    /// The call sits in a closure handed to `block_in_place`, where blocking
    /// is allowed (see [`crate::Edge::blocking_ok`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocking_ok: bool,
    /// The call's result is `.await`ed right away (see [`crate::Edge::awaited`]).
    #[serde(default, skip_serializing_if = "is_false")]
    pub awaited: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A `type Name = Target<...>;` item, recorded so resolution can see through
/// it: `Cga3::basis()` with `type Cga3 = Multivector<..>` is a call to
/// `Multivector::basis` (ADR 0001 step 2). Only aliases of a named type are
/// kept; one of a tuple, reference or function pointer owns no methods.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeAlias {
    /// Module the alias is declared in, e.g. `garust_core`.
    pub module: String,
    /// The alias's name, e.g. `Cga3`.
    pub name: String,
    /// The aliased type's path as written, generic arguments dropped, e.g.
    /// `Multivector` or `crate::mv::Multivector`.
    pub target: String,
}

/// A `pub use` item: a name a module adds to its public surface (ADR 0001
/// step 3). `pub use garust_physics as physics;` in `garust` is module
/// `garust`, name `physics`, target `garust_physics`. Only fully `pub` uses
/// count; `pub(crate)` and private ones are imports, not public API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReExport {
    /// The module whose public surface gains the name.
    pub module: String,
    /// The name it is exposed under, or `*` for a glob (`pub use m::*`).
    pub name: String,
    /// The re-exported item's path, absolute (`crate::`, `self::` and
    /// `super::` resolved against `module`); for a glob, the module whose
    /// public items are re-exported.
    pub target: String,
    /// Where the `pub use` is written. In a fragment `span.file` is
    /// fragment-local and is remapped at resolution, like a definition's.
    pub span: SourceSpan,
}

/// An `impl Trait for Type` block, recorded so resolution can link the
/// trait's methods to the ones this block defines (ADR 0004). The methods
/// themselves are ordinary definitions; the block's line range tells which
/// of them implement this trait rather than another one on the same type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraitImpl {
    /// Module the `impl` block is written in.
    pub module: String,
    /// The trait's path as written, generic arguments dropped, e.g.
    /// `Model` or `crate::model::Model`.
    pub trait_path: String,
    /// The whole block. In a fragment `span.file` is fragment-local and is
    /// remapped at resolution, like a definition's.
    pub span: SourceSpan,
}

/// One file's pre-resolution contribution to the graph: the definitions it
/// declares and the call sites it contains.
///
/// Node ids inside `defs` are placeholders (assigned when the fragment is
/// resolved into a graph), and every `span.file` / `call_site.file` is
/// fragment-local and remapped at resolution time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFragment {
    /// Path of the file this fragment was extracted from.
    pub path: PathBuf,
    /// Functions/methods declared in the file, in source order.
    pub defs: Vec<Node>,
    /// Unresolved call sites in the file, in source order.
    pub calls: Vec<RawCall>,
    /// Type aliases declared in the file (languages that have them). Optional
    /// in the serialized form, like [`RawCall::receiver`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<TypeAlias>,
    /// `pub use` items in the file, in source order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<ReExport>,
    /// `impl Trait for Type` blocks in the file, in source order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub impls: Vec<TraitImpl>,
}

impl FileFragment {
    /// Build an (empty) fragment for `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        FileFragment {
            path: path.into(),
            defs: Vec::new(),
            calls: Vec::new(),
            aliases: Vec::new(),
            exports: Vec::new(),
            impls: Vec::new(),
        }
    }
}
