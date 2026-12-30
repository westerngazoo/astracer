//! Which token budget a query runs under: the explicit one, `--compact`, or a
//! default cap for the two commands whose bare output is huge when piped.

/// Budget behind `--compact` and behind the pipe default.
pub const COMPACT_BUDGET: usize = 1500;

/// The commands that print the whole repository when nothing limits them
/// (`outline` is ~57k tokens on this repo, `entries` ~2.6k), and so get a
/// default cap when their reader is a program rather than a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unbounded {
    Yes,
    No,
}

/// The budget for one run, in tokens; `None` means unlimited.
///
/// An explicit `--budget N` wins, and `--budget 0` means unlimited. Without
/// it, `--compact` asks for [`COMPACT_BUDGET`], and so does an [`Unbounded`]
/// command whose stdout is not a terminal: a person at a terminal can scroll,
/// an agent piping the output pays for every token (T11).
pub fn effective(
    explicit: Option<usize>,
    compact: bool,
    command: Unbounded,
    stdout_is_terminal: bool,
) -> Option<usize> {
    match explicit {
        Some(0) => None,
        Some(b) => Some(b),
        None if compact => Some(COMPACT_BUDGET),
        None if command == Unbounded::Yes && !stdout_is_terminal => Some(COMPACT_BUDGET),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piped_unbounded_command_gets_the_default_cap() {
        assert_eq!(
            effective(None, false, Unbounded::Yes, false),
            Some(COMPACT_BUDGET)
        );
    }

    #[test]
    fn a_terminal_or_a_bounded_command_stays_unlimited() {
        assert_eq!(effective(None, false, Unbounded::Yes, true), None);
        assert_eq!(effective(None, false, Unbounded::No, false), None);
    }

    #[test]
    fn explicit_budget_wins_and_zero_means_unlimited() {
        assert_eq!(
            effective(Some(300), false, Unbounded::Yes, false),
            Some(300)
        );
        assert_eq!(effective(Some(0), true, Unbounded::Yes, false), None);
    }

    #[test]
    fn compact_applies_to_every_command() {
        assert_eq!(
            effective(None, true, Unbounded::No, true),
            Some(COMPACT_BUDGET)
        );
    }
}
