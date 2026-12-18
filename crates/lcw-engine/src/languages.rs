//! Discover which fast-mode languages appear in a repository (by file extension).

use std::collections::HashMap;
use std::path::Path;

use ignore::overrides::OverrideBuilder;
use ignore::WalkBuilder;
use lcw_config::{Config, Language};

use crate::discover::DEFAULT_EXCLUDES;
use crate::EngineError;

/// Map a file extension to a supported fast-mode language, if any.
fn extension_to_language(ext: &str) -> Option<Language> {
    match ext {
        "rs" => Some(Language::Rust),
        "ts" | "tsx" | "mts" | "cts" => Some(Language::Typescript),
        "py" | "pyi" => Some(Language::Python),
        "go" => Some(Language::Go),
        "cpp" | "cc" | "cxx" | "c++" | "h" | "hpp" | "hh" | "hxx" => Some(Language::Cpp),
        _ => None,
    }
}

/// The file extensions [`discover_languages`] attributes to `lang`.
pub fn language_extensions(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Rust => &["rs"],
        Language::Typescript => &["ts", "tsx", "mts", "cts"],
        Language::Python => &["py", "pyi"],
        Language::Go => &["go"],
        Language::Cpp => &["cpp", "cc", "cxx", "c++", "h", "hpp", "hh", "hxx"],
    }
}

/// Well-known source extensions that have no adapter. Seeing one of these is
/// the signal "this repo has code `lcw` cannot read"; any other extension
/// (docs, configs, assets) is ignored on purpose so it never reads as
/// unsupported code.
const UNSUPPORTED_EXTENSIONS: &[&str] = &[
    "java", "kt", "kts", "scala", "cs", "fs", "vb", "rb", "php", "swift", "m", "mm", "dart", "lua",
    "pl", "pm", "ex", "exs", "erl", "hs", "ml", "clj", "r", "jl", "sh", "c", "zig", "nim",
    "groovy",
];

/// What a repository holds, by file extension: files per supported language
/// (in [`Language::ALL`] order) and per unsupported source extension (sorted
/// by count, then name). Pure data: build it with [`tally`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LanguageScan {
    pub supported: Vec<(Language, usize)>,
    pub unsupported: Vec<(String, usize)>,
}

/// Does `lcw` understand this repository? A pure function of a
/// [`LanguageScan`], so agents get the same answer from the CLI and MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// At least one supported language has files: use `lcw`.
    Supported,
    /// No supported language has files: fall back to reading and grepping.
    Unsupported,
}

/// Count `extensions` (without the dot, any case) into a [`LanguageScan`].
/// Unknown extensions are ignored. The walk lives apart in
/// [`scan_languages`], so this tests without a filesystem.
pub fn tally<'a>(extensions: impl IntoIterator<Item = &'a str>) -> LanguageScan {
    let mut langs: HashMap<Language, usize> = HashMap::new();
    let mut other: HashMap<String, usize> = HashMap::new();
    for ext in extensions {
        let ext = ext.to_ascii_lowercase();
        if let Some(l) = extension_to_language(&ext) {
            *langs.entry(l).or_default() += 1;
        } else if UNSUPPORTED_EXTENSIONS.contains(&ext.as_str()) {
            *other.entry(ext).or_default() += 1;
        }
    }
    let supported = Language::ALL
        .into_iter()
        .filter_map(|l| langs.get(&l).map(|n| (l, *n)))
        .collect();
    let mut unsupported: Vec<_> = other.into_iter().collect();
    unsupported.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    LanguageScan {
        supported,
        unsupported,
    }
}

/// The verdict for a scan: [`Verdict::Supported`] iff a supported language
/// has files. Unsupported code next to it does not change the answer (it only
/// shows in the scan, so an agent knows part of the repo is uncovered).
pub fn verdict(scan: &LanguageScan) -> Verdict {
    if scan.supported.is_empty() {
        Verdict::Unsupported
    } else {
        Verdict::Supported
    }
}

impl LanguageScan {
    /// One line for humans and agents, e.g.
    /// `supported: rust (31 files); unsupported: java (412 files)`.
    /// A side with nothing on it prints `none`.
    pub fn describe(&self) -> String {
        fn list<T: std::fmt::Display>(items: impl Iterator<Item = (T, usize)>) -> String {
            let v: Vec<String> = items
                .map(|(n, c)| format!("{n} ({c} file{})", if c == 1 { "" } else { "s" }))
                .collect();
            if v.is_empty() {
                "none".into()
            } else {
                v.join(", ")
            }
        }
        format!(
            "supported: {}; unsupported: {}",
            list(self.supported.iter().map(|(l, n)| (l.cache_suffix(), *n))),
            list(self.unsupported.iter().map(|(e, n)| (e.as_str(), *n))),
        )
    }
}

/// Walk `root` (default excludes applied, `livewalk.toml` not read) and
/// [`tally`] the extensions found. Errors: [`EngineError::Walk`] when the
/// directory cannot be read, [`EngineError::Config`] on a bad exclude pattern.
pub fn scan_languages(root: &Path) -> Result<LanguageScan, EngineError> {
    let config = Config::default();
    let mut overrides = OverrideBuilder::new(root);
    for pat in DEFAULT_EXCLUDES {
        overrides
            .add(&format!("!{pat}"))
            .map_err(|e| EngineError::Config(format!("bad default exclude '{pat}': {e}")))?;
        overrides
            .add(&format!("!**/{pat}/**"))
            .map_err(|e| EngineError::Config(format!("bad default exclude '{pat}': {e}")))?;
    }
    for pat in &config.adapter.exclude {
        overrides
            .add(&format!("!{pat}"))
            .map_err(|e| EngineError::Config(format!("bad exclude pattern '{pat}': {e}")))?;
    }
    let overrides = overrides
        .build()
        .map_err(|e| EngineError::Config(format!("building excludes: {e}")))?;

    let mut builder = WalkBuilder::new(root);
    builder
        .follow_links(config.adapter.follow_symlinks)
        .overrides(overrides);

    let mut exts = Vec::new();
    for result in builder.build() {
        let entry = result?;
        let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
            exts.push(ext.to_owned());
        }
    }
    Ok(tally(exts.iter().map(String::as_str)))
}

/// Scan `root` for source files and return the distinct supported languages
/// found, in [`Language::ALL`] order. Does not read `livewalk.toml`; the UI
/// uses this to offer a language picker without editing config.
pub fn discover_languages(root: &Path) -> Result<Vec<Language>, EngineError> {
    Ok(scan_languages(root)?
        .supported
        .into_iter()
        .map(|(l, _)| l)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn extensions_round_trip_through_the_language_map() {
        for lang in Language::ALL {
            for ext in language_extensions(lang) {
                assert_eq!(extension_to_language(ext), Some(lang), "{ext}");
            }
        }
    }

    #[test]
    fn discovers_rust_and_cpp_in_same_folder() {
        let root = std::env::temp_dir().join(format!(
            "lcw-discover-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/lib.rs"), "fn main() {}").unwrap();
        fs::write(root.join("src/native.cpp"), "int main() {}").unwrap();

        let langs = discover_languages(&root).unwrap();
        assert_eq!(langs, vec![Language::Rust, Language::Cpp]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tally_only_supported() {
        let scan = tally(["rs", "rs", "py"]);
        assert_eq!(
            scan.supported,
            vec![(Language::Rust, 2), (Language::Python, 1)]
        );
        assert!(scan.unsupported.is_empty());
        assert_eq!(verdict(&scan), Verdict::Supported);
    }

    #[test]
    fn tally_only_unsupported() {
        let scan = tally(["java", "java", "kt"]);
        assert!(scan.supported.is_empty());
        assert_eq!(
            scan.unsupported,
            vec![("java".to_string(), 2), ("kt".to_string(), 1)]
        );
        assert_eq!(verdict(&scan), Verdict::Unsupported);
    }

    #[test]
    fn tally_mixed_is_supported_and_reports_the_rest() {
        let scan = tally(["rs", "java", "JAVA"]);
        assert_eq!(scan.supported, vec![(Language::Rust, 1)]);
        assert_eq!(scan.unsupported, vec![("java".to_string(), 2)]);
        assert_eq!(verdict(&scan), Verdict::Supported);
        assert_eq!(
            scan.describe(),
            "supported: rust (1 file); unsupported: java (2 files)"
        );
    }

    #[test]
    fn tally_empty_is_unsupported() {
        let scan = tally([]);
        assert_eq!(scan, LanguageScan::default());
        assert_eq!(verdict(&scan), Verdict::Unsupported);
        assert_eq!(scan.describe(), "supported: none; unsupported: none");
    }

    #[test]
    fn tally_ignores_unknown_extensions() {
        let scan = tally(["md", "toml", "png", "", "weird"]);
        assert_eq!(scan, LanguageScan::default());
    }

    #[test]
    fn unsupported_table_never_overlaps_a_supported_extension() {
        for ext in UNSUPPORTED_EXTENSIONS {
            assert_eq!(extension_to_language(ext), None, "{ext}");
        }
    }
}
