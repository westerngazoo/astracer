//! Rust type aliases (ADR 0001 step 2): recorded per file at extraction, then
//! seen through at resolution so `Cga3::basis()` with
//! `type Cga3 = Multivector<..>` links to `Multivector::basis`.
//!
//! Precision first (AGENTS.md): an alias only stands in for its target when
//! the name is not a type the repo owns itself, the alias is declared in a
//! crate the caller can see, and the visible aliases of that name agree. A
//! chain is followed for a few hops and a loop binds nothing.

use std::collections::{HashMap, HashSet};

use lcw_core::{CrateIdx, TypeAlias};
use tree_sitter::Node as TsNode;

use super::{field_text, join, last_segment, node_text, strip_turbofish, CallerScope};

/// Longest alias chain followed (`type A = B; type B = C; ...`). Real code
/// rarely nests more than two; a longer chain is more likely a loop through
/// re-exports than a type, so it binds nothing.
const MAX_ALIAS_HOPS: usize = 4;

/// Every alias in the analyzed sources, by name.
#[derive(Default)]
pub(super) struct AliasTable {
    by_name: HashMap<String, Vec<AliasDef>>,
}

struct AliasDef {
    module: String,
    /// The target path with relative heads (`crate`, `self`, `super`)
    /// dropped, so `super::X` and `X` compare equal.
    target: String,
    krate: Option<CrateIdx>,
}

impl AliasTable {
    pub(super) fn add(&mut self, alias: &TypeAlias, krate: Option<CrateIdx>) {
        let target = alias
            .target
            .split("::")
            .filter(|s| !s.is_empty() && !matches!(*s, "crate" | "self" | "super"))
            .collect::<Vec<_>>()
            .join("::");
        if target.is_empty() {
            return;
        }
        self.by_name
            .entry(alias.name.clone())
            .or_default()
            .push(AliasDef {
                module: alias.module.clone(),
                target,
                krate,
            });
    }

    /// The type `name` stands for, seen through up to [`MAX_ALIAS_HOPS`]
    /// aliases. `None` when `name` is a type the repo owns (`owners`, keyed by
    /// a definition's last module segment: its own methods come first), no
    /// alias of that name is visible, the visible ones disagree, the chain
    /// loops, or it is longer than the limit. A target the repo does not own
    /// (`HashMap`) is still returned: the caller's qualifier check then
    /// leaves the call external, as for any foreign type.
    pub(super) fn unalias(
        &self,
        owners: &HashMap<String, HashSet<String>>,
        name: &str,
        scope: &CallerScope,
    ) -> Option<String> {
        if owners.contains_key(name) {
            return None;
        }
        let mut seen = HashSet::from([name.to_string()]);
        let mut current = self.pick(name, scope)?;
        for _ in 1..MAX_ALIAS_HOPS {
            let last = last_segment(&current);
            if owners.contains_key(&last) {
                return Some(current);
            }
            if !seen.insert(last.clone()) {
                return None;
            }
            match self.pick(&last, scope) {
                Some(next) => current = next,
                None => return Some(current),
            }
        }
        None
    }

    /// The target of the alias `name` the caller means: among the aliases it
    /// can see, the ones in its own module, else its own crate, else all of
    /// them, and only when they agree on one target.
    fn pick(&self, name: &str, scope: &CallerScope) -> Option<String> {
        let visible: Vec<&AliasDef> = self
            .by_name
            .get(name)?
            .iter()
            .filter(|a| scope.sees_crate(a.krate))
            .collect();
        let caller_crate = scope.module.split("::").next().unwrap_or("");
        let tiers: [&dyn Fn(&AliasDef) -> bool; 3] = [
            &|a| a.module == scope.module || a.module == scope.name,
            &|a| a.module.split("::").next() == Some(caller_crate),
            &|_| true,
        ];
        for tier in tiers {
            let in_tier: Vec<&&AliasDef> = visible.iter().filter(|a| tier(a)).collect();
            if let Some(first) = in_tier.first() {
                let agree = in_tier.iter().all(|a| a.target == first.target);
                return agree.then(|| first.target.clone());
            }
        }
        None
    }
}

/// The aliases declared at module level in a file (nested `mod` blocks
/// included). Associated types inside `impl` / `trait` blocks and aliases
/// local to a function body are not module items and are skipped.
pub(super) fn collect_aliases(node: TsNode, text: &str, scope: &str, out: &mut Vec<TypeAlias>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "mod_item" => {
                if let Some(body) = child.child_by_field_name("body") {
                    let inner = join(scope, &field_text(child, "name", text));
                    collect_aliases(body, text, &inner, out);
                }
            }
            "type_item" => {
                let name = field_text(child, "name", text);
                let target = child
                    .child_by_field_name("type")
                    .and_then(|t| named_type(t, text));
                if let (false, Some(target)) = (name.is_empty(), target) {
                    out.push(TypeAlias {
                        module: scope.to_string(),
                        name,
                        target,
                    });
                }
            }
            _ => {}
        }
    }
}

/// The path of a named type (`Multivector<A, T>` -> `Multivector`), or `None`
/// for types that own no methods of their own (tuples, references, pointers,
/// `dyn` / `impl` traits, arrays).
fn named_type(ty: TsNode, text: &str) -> Option<String> {
    let head = match ty.kind() {
        "type_identifier" | "scoped_type_identifier" => ty,
        "generic_type" => ty.child_by_field_name("type")?,
        _ => return None,
    };
    let path = strip_turbofish(&node_text(head, text)).into_owned();
    (!path.is_empty()).then_some(path)
}
