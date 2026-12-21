//! The version ranges of the compatibility manifest, read as T3 Code reads them
//! (`packages/shared/src/semver.ts` of pingdotgg/t3code): comparators `>=`, `>`, `<=`, `<`,
//! `=` and `^` (none means `=`), each on a version of one to three numbers with an optional
//! `v`, missing numbers being 0; comparators separated by spaces must all hold, and groups
//! separated by `||` are alternatives.
//!
//! Not the `semver` crate: it has no `||`, joins comparators by commas, and reads a partial
//! `=1.2` as `1.2.*` where T3 Code reads `1.2.0`. A manifest written for one would mean
//! something else to the other.
//!
//! Read by [`crate::compat`], the manifest of orcharness-kernel-host and of the CLI and the bench, and
//! by [`crate::engine_program`], the rule of which program version orcharness runs.

/// A stable version: three numbers, nothing after. A prerelease or a build is unknown to
/// the manifest, as in T3 Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    /// Major component of the parsed engine version.
    pub major: u64,
    /// Minor component of the parsed engine version.
    pub minor: u64,
    /// Patch component of the parsed engine version.
    pub patch: u64,
}

impl Version {
    /// `1.2.3` or `v1.2.3`, and nothing else.
    pub fn parse_stable(text: &str) -> Option<Self> {
        let numbers = numbers(text.trim().strip_prefix('v').unwrap_or(text.trim()))?;
        match numbers {
            (major, Some(minor), Some(patch)) => Some(Self {
                major,
                minor,
                patch,
            }),
            _ => None,
        }
    }
}

/// One to three numbers separated by dots, the missing ones `None`.
fn numbers(text: &str) -> Option<(u64, Option<u64>, Option<u64>)> {
    let mut parts = text.split('.');
    let number = |part: Option<&str>| -> Option<Option<u64>> {
        match part {
            None => Some(None),
            Some(part) if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) => {
                part.parse().ok().map(Some)
            }
            Some(_) => None,
        }
    };
    let major = number(parts.next())??;
    let minor = number(parts.next())?;
    let patch = number(parts.next())?;
    if parts.next().is_some() || (minor.is_none() && patch.is_some()) {
        return None;
    }
    Some((major, minor, patch))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Caret,
    AtLeast,
    Above,
    AtMost,
    Below,
    Exactly,
}

struct Comparator {
    op: Op,
    target: Version,
    /// The numbers the range wrote: `^` reads `^0.2` and `^0.2.0` differently.
    minor_given: bool,
    patch_given: bool,
}

fn comparator(token: &str) -> Option<Comparator> {
    let (op, rest) = [
        (">=", Op::AtLeast),
        ("<=", Op::AtMost),
        (">", Op::Above),
        ("<", Op::Below),
        ("=", Op::Exactly),
        ("^", Op::Caret),
    ]
    .into_iter()
    .find_map(|(prefix, op)| token.strip_prefix(prefix).map(|rest| (op, rest)))
    .unwrap_or((Op::Exactly, token));
    let rest = rest.strip_prefix('v').unwrap_or(rest);
    let (major, minor, patch) = numbers(rest)?;
    Some(Comparator {
        op,
        target: Version {
            major,
            minor: minor.unwrap_or(0),
            patch: patch.unwrap_or(0),
        },
        minor_given: minor.is_some(),
        patch_given: patch.is_some(),
    })
}

/// The comparators of one group: an operator followed by spaces is joined to its version.
fn group(text: &str) -> Option<Vec<Comparator>> {
    let mut tokens: Vec<String> = Vec::new();
    let mut pending: Option<String> = None;
    for word in text.split_whitespace() {
        let word = match pending.take() {
            Some(op) => format!("{op}{word}"),
            None => word.to_owned(),
        };
        if matches!(word.as_str(), ">=" | "<=" | ">" | "<" | "=" | "^") {
            pending = Some(word);
        } else {
            tokens.push(word);
        }
    }
    if pending.is_some() || tokens.is_empty() {
        return None;
    }
    tokens.iter().map(|token| comparator(token)).collect()
}

/// A range the manifest may hold: every group has at least one valid comparator.
pub fn valid_range(range: &str) -> bool {
    range.split("||").all(|text| group(text).is_some())
}

impl Comparator {
    fn holds(&self, version: Version) -> bool {
        let target = self.target;
        match self.op {
            Op::AtLeast => version >= target,
            Op::Above => version > target,
            Op::AtMost => version <= target,
            Op::Below => version < target,
            Op::Exactly => version == target,
            Op::Caret => {
                if version < target {
                    false
                } else if target.major > 0 || !self.minor_given {
                    version.major == target.major
                } else if target.minor > 0 || !self.patch_given {
                    version.major == 0 && version.minor == target.minor
                } else {
                    version.major == 0 && version.minor == 0 && version.patch == target.patch
                }
            }
        }
    }
}

/// Whether `version` is in `range`; an invalid range holds for no version, even where
/// one of its groups would.
pub fn satisfies(version: Version, range: &str) -> bool {
    valid_range(range)
        && range.split("||").any(|text| {
            group(text).is_some_and(|comparators| comparators.iter().all(|c| c.holds(version)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse_stable(text).unwrap()
    }

    #[test]
    fn only_a_stable_version_of_three_numbers_is_read() {
        assert_eq!(
            v("v2.2.6"),
            Version {
                major: 2,
                minor: 2,
                patch: 6
            }
        );
        assert_eq!(v(" 0.164.0 "), v("0.164.0"));
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta",
            "1.2.x",
            "a.b.c",
            "1..3",
            "-1.2.3",
        ] {
            assert_eq!(Version::parse_stable(bad), None, "{bad}");
        }
    }

    #[test]
    fn comparators_read_as_in_t3_code() {
        assert!(satisfies(v("0.164.0"), "=0.164.0"));
        assert!(satisfies(v("0.164.0"), "0.164.0"));
        assert!(!satisfies(v("0.164.1"), "=0.164.0"));
        // A partial version is completed with zeros, never a wildcard.
        assert!(satisfies(v("1.2.0"), "=1.2"));
        assert!(!satisfies(v("1.2.5"), "=1.2"));
        assert!(satisfies(v("2.1.319"), ">=2.1.280"));
        assert!(!satisfies(v("2.1.279"), ">=2.1.280"));
        assert!(satisfies(v("2.0.17"), ">=2.0.0 <2.0.18"));
        assert!(!satisfies(v("2.0.18"), ">=2.0.0 <2.0.18"));
        assert!(satisfies(v("1.4.1"), "=1.4.5 || =1.4.1"));
        assert!(!satisfies(v("1.4.2"), "=1.4.5 || =1.4.1"));
        assert!(
            satisfies(v("3.0.0"), "> 2.9.9"),
            "an operator may stand apart"
        );
        assert!(satisfies(v("1.0.0"), "<=v1"));
    }

    #[test]
    fn a_caret_keeps_the_first_number_that_is_not_zero() {
        assert!(satisfies(v("1.9.0"), "^1.2.3"));
        assert!(!satisfies(v("2.0.0"), "^1.2.3"));
        assert!(!satisfies(v("1.2.2"), "^1.2.3"));
        assert!(satisfies(v("0.2.9"), "^0.2.3"));
        assert!(!satisfies(v("0.3.0"), "^0.2.3"));
        assert!(satisfies(v("0.0.3"), "^0.0.3"));
        assert!(!satisfies(v("0.0.4"), "^0.0.3"));
        assert!(satisfies(v("0.0.9"), "^0.0"), "^0.0 keeps the minor only");
        assert!(satisfies(v("0.9.0"), "^0"));
    }

    #[test]
    fn an_invalid_range_holds_for_nothing_and_is_told_apart() {
        for bad in [
            "",
            " ",
            "~1.2.3",
            ">=",
            "1.2.3 ||",
            ">=a",
            "=1.2.3-beta",
            "1.2.3.4",
        ] {
            assert!(!valid_range(bad), "{bad}");
            assert!(!satisfies(v("1.2.3"), bad), "{bad}");
        }
        for good in [
            "=0.164.0",
            ">=0.1.0",
            ">=2.0.0 <2.0.18",
            "=1.4.5 || =1.4.1",
            "^1",
        ] {
            assert!(valid_range(good), "{good}");
        }
    }
}
