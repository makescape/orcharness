//! Regex → boolean query over trigrams (after Russ Cox, "Regular Expression
//! Matching with a Trigram Index"). The query may only over-approximate:
//! every file the regex matches must pass it; the regex check does the rest.
use super::trigram::{self, Trigram};
use regex_syntax::hir::{Class, Hir, HirKind};
use std::collections::BTreeSet;

/// Candidate-selection expression evaluated against trigram postings.
#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    /// No constraint: every file is a candidate.
    All,
    /// Files containing this trigram are candidates.
    Tri(Trigram),
    /// Intersection of the candidate sets of all child expressions.
    And(Vec<Query>),
    /// Union of the candidate sets of the child expressions.
    Or(Vec<Query>),
}

/// Exact strings a node can match, kept while the set stays small.
const MAX_EXACT: usize = 64;
const MAX_CLASS: usize = 8;

struct Info {
    exact: Option<BTreeSet<Vec<u8>>>,
    query: Query,
}

fn and(a: Query, b: Query) -> Query {
    match (a, b) {
        (Query::All, q) | (q, Query::All) => q,
        (Query::And(mut x), Query::And(y)) => {
            x.extend(y);
            Query::And(x)
        }
        (Query::And(mut x), q) | (q, Query::And(mut x)) => {
            x.push(q);
            Query::And(x)
        }
        (a, b) => Query::And(vec![a, b]),
    }
}

fn or(a: Query, b: Query) -> Query {
    match (a, b) {
        (Query::All, _) | (_, Query::All) => Query::All,
        (Query::Or(mut x), Query::Or(y)) => {
            x.extend(y);
            Query::Or(x)
        }
        (Query::Or(mut x), q) | (q, Query::Or(mut x)) => {
            x.push(q);
            Query::Or(x)
        }
        (a, b) => Query::Or(vec![a, b]),
    }
}

/// A string shorter than 3 bytes constrains nothing, so the whole OR is All.
fn exact_query(set: &BTreeSet<Vec<u8>>) -> Query {
    let mut q: Option<Query> = None;
    for s in set {
        let tris = trigram::of_literal(s);
        if tris.is_empty() {
            return Query::All;
        }
        let one = tris.into_iter().map(Query::Tri).fold(Query::All, and);
        q = Some(match q {
            None => one,
            Some(prev) => or(prev, one),
        });
    }
    q.unwrap_or(Query::All)
}

fn exact(strings: BTreeSet<Vec<u8>>) -> Info {
    Info {
        exact: Some(strings),
        query: Query::All,
    }
}

/// Exactness is lost: the strings become a query.
fn settle(info: Info) -> Query {
    match &info.exact {
        Some(set) => and(info.query, exact_query(set)),
        None => info.query,
    }
}

fn class_strings(class: &Class) -> Option<BTreeSet<Vec<u8>>> {
    let mut out = BTreeSet::new();
    match class {
        Class::Unicode(c) => {
            for r in c.ranges() {
                for ch in r.start()..=r.end() {
                    if out.len() >= MAX_CLASS {
                        return None;
                    }
                    let mut buf = [0; 4];
                    out.insert(ch.encode_utf8(&mut buf).as_bytes().to_vec());
                }
            }
        }
        Class::Bytes(c) => {
            for r in c.ranges() {
                for b in r.start()..=r.end() {
                    if out.len() >= MAX_CLASS {
                        return None;
                    }
                    out.insert(vec![b]);
                }
            }
        }
    }
    Some(out)
}

fn walk(hir: &Hir) -> Info {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => exact(BTreeSet::from([Vec::new()])),
        HirKind::Literal(lit) => exact(BTreeSet::from([lit.0.to_vec()])),
        HirKind::Class(class) => match class_strings(class) {
            Some(set) => exact(set),
            None => Info {
                exact: None,
                query: Query::All,
            },
        },
        HirKind::Capture(cap) => walk(&cap.sub),
        HirKind::Repetition(rep) => {
            let sub = walk(&rep.sub);
            Info {
                exact: None,
                query: if rep.min == 0 {
                    Query::All
                } else {
                    settle(sub)
                },
            }
        }
        HirKind::Concat(parts) => {
            let mut acc = exact(BTreeSet::from([Vec::new()]));
            for part in parts {
                let next = walk(part);
                acc = match (acc.exact, next.exact) {
                    (Some(a), Some(b)) if a.len() * b.len() <= MAX_EXACT => {
                        let mut product = BTreeSet::new();
                        for x in &a {
                            for y in &b {
                                product.insert([x.as_slice(), y.as_slice()].concat());
                            }
                        }
                        Info {
                            exact: Some(product),
                            query: and(acc.query, next.query),
                        }
                    }
                    (a, b) => {
                        // Too many combinations, or an inexact part: what is
                        // known so far becomes a query, and exactness restarts.
                        let left = settle(Info {
                            exact: a,
                            query: acc.query,
                        });
                        let right = Info {
                            exact: b,
                            query: next.query,
                        };
                        match right.exact {
                            Some(_) => Info {
                                exact: right.exact,
                                query: and(left, right.query),
                            },
                            None => Info {
                                exact: Some(BTreeSet::from([Vec::new()])),
                                query: and(left, right.query),
                            },
                        }
                    }
                };
            }
            acc
        }
        HirKind::Alternation(branches) => {
            let infos: Vec<Info> = branches.iter().map(walk).collect();
            if infos
                .iter()
                .all(|i| i.exact.is_some() && i.query == Query::All)
            {
                let set: BTreeSet<Vec<u8>> =
                    infos.into_iter().flat_map(|i| i.exact.unwrap()).collect();
                if set.len() <= MAX_EXACT {
                    return exact(set);
                }
                return Info {
                    exact: None,
                    query: exact_query(&set),
                };
            }
            let query = infos
                .into_iter()
                .map(settle)
                .reduce(or)
                .unwrap_or(Query::All);
            Info { exact: None, query }
        }
    }
}

/// Parsed with the same flags as the matcher, so case folding is planned too.
pub fn plan(pattern: &str, ignore_case: bool) -> Result<Query, Box<regex_syntax::Error>> {
    let hir = regex_syntax::ParserBuilder::new()
        .case_insensitive(ignore_case)
        .build()
        .parse(pattern)
        .map_err(Box::new)?;
    Ok(settle(walk(&hir)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tris(q: &Query) -> usize {
        match q {
            Query::All => 0,
            Query::Tri(_) => 1,
            Query::And(v) | Query::Or(v) => v.iter().map(tris).sum(),
        }
    }

    #[test]
    fn literals_alternations_and_wildcards() {
        assert!(matches!(plan("nvme_submit", false).unwrap(), Query::And(_)));
        assert_eq!(plan(r"\w+", false).unwrap(), Query::All);
        assert_eq!(plan("ab", false).unwrap(), Query::All);
        assert!(matches!(
            plan("kmalloc|kfree", false).unwrap(),
            Query::Or(_)
        ));
        // `.*` between two literals keeps both sides.
        assert_eq!(tris(&plan("spin_lock.*irqsave", false).unwrap()), 7 + 5);
        // Case folding yields small classes: still constrained.
        assert!(tris(&plan("deadlock", true).unwrap()) > 0);
        // An optional part constrains nothing, the rest still does.
        assert!(tris(&plan("foo(bar)?baz", false).unwrap()) > 0);
    }
}
