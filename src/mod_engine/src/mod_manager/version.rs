//! Version parsing and range matching that works for every Minecraft version.
//!
//! * `Version`    - generic, total ordering ("1.20.1", "1.20-pre1", "47.2.0", "26.1" ...)
//! * `VersionReq` - Fabric/semver style ranges AND Maven ranges (Forge/NeoForge) in one type
//! * `McVersion`  - release versions are ordered; weekly snapshots / old-school names
//!                  (`24w14a`, `b1.7.3`, `rd-132211`) cannot be ordered, so they yield
//!                  `Verdict::Unknown` unless a range names them explicitly.
//!
//! Operators are stored as function pointers, so there is no operator `match` chain.

use std::cmp::Ordering;
use std::fmt;

use serde::{Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Verdict {
    Compatible,
    Incompatible,
    Unknown,
}

impl Verdict {
    pub fn from_bool(ok: bool) -> Self {
        [Verdict::Incompatible, Verdict::Compatible][ok as usize]
    }
}

// ---------------------------------------------------------------- Version

/// `Tag` is declared before `Num`, so any number outranks any tag:
/// `1.20-pre1 < 1.20` and `1.0.0-beta < 1.0.0`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Tag(String),
    Num(u64),
}

#[derive(Debug, Clone)]
pub struct Version {
    raw: String,
    parts: Vec<Part>,
}

impl Version {
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        let parts = raw
            .split(|c: char| matches!(c, '.' | '-' | '+' | '_' | ' '))
            .filter(|s| !s.is_empty())
            .flat_map(split_alnum)
            .collect();
        Self {
            raw: raw.to_owned(),
            parts,
        }
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }
}

fn make_part(s: &str, digits: bool) -> Part {
    match (digits, s.parse::<u64>()) {
        (true, Ok(n)) => Part::Num(n),
        _ => Part::Tag(s.to_ascii_lowercase()),
    }
}

/// "pre1" -> [Tag(pre), Num(1)]
fn split_alnum(token: &str) -> Vec<Part> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut digits = false;
    for c in token.chars() {
        let d = c.is_ascii_digit();
        if !cur.is_empty() && d != digits {
            out.push(make_part(&cur, digits));
            cur.clear();
        }
        digits = d;
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(make_part(&cur, digits));
    }
    out
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let zero = Part::Num(0);
        let len = self.parts.len().max(other.parts.len());
        (0..len)
            .map(|i| {
                self.parts
                    .get(i)
                    .unwrap_or(&zero)
                    .cmp(other.parts.get(i).unwrap_or(&zero))
            })
            .find(|o| *o != Ordering::Equal)
            .unwrap_or(Ordering::Equal)
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Version {}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

// ---------------------------------------------------------- VersionReq

type Test = fn(Ordering) -> bool;

fn t_ge(o: Ordering) -> bool {
    o != Ordering::Less
}
fn t_gt(o: Ordering) -> bool {
    o == Ordering::Greater
}
fn t_le(o: Ordering) -> bool {
    o != Ordering::Greater
}
fn t_lt(o: Ordering) -> bool {
    o == Ordering::Less
}
fn t_eq(o: Ordering) -> bool {
    o == Ordering::Equal
}

#[derive(Debug, Clone)]
struct Comparator {
    test: Test,
    bound: Version,
}

type Clause = Vec<Comparator>; // AND of comparators

fn when(test: Test, bound: &str) -> Comparator {
    Comparator {
        test,
        bound: Version::parse(bound),
    }
}

/// A requirement is an OR of clauses; each clause is an AND of comparators.
/// No clauses (or an empty clause) means "any version".
#[derive(Debug, Clone, Default)]
pub struct VersionReq {
    source: String,
    any_of: Vec<Clause>,
}

impl VersionReq {
    pub fn any() -> Self {
        Self::default()
    }

    pub fn exact(version: &str) -> Self {
        Self {
            source: version.trim().to_owned(),
            any_of: vec![vec![when(t_eq, version)]],
        }
    }

    pub fn is_any(&self) -> bool {
        self.any_of.is_empty() || self.any_of.iter().any(Vec::is_empty)
    }

    pub fn mentions(&self, token: &str) -> bool {
        self.source.contains(token)
    }

    pub fn matches(&self, v: &Version) -> bool {
        self.is_any()
            || self
                .any_of
                .iter()
                .any(|clause| clause.iter().all(|c| (c.test)(v.cmp(&c.bound))))
    }

    // ---- Fabric / semver:  ">=1.20 <1.21", "1.20.x", "~1.20.1", "^1.2", "*", ["a","b"] = OR
    pub fn parse_fabric<S: AsRef<str>>(alternatives: &[S]) -> Self {
        let source = alternatives
            .iter()
            .map(|s| s.as_ref())
            .collect::<Vec<_>>()
            .join(" || ");
        let any_of = source
            .split("||")
            .map(|alt| {
                tokens(alt)
                    .iter()
                    .flat_map(|t| parse_token(t))
                    .collect::<Clause>()
            })
            .collect();
        Self { source, any_of }
    }

    /// Strict Fabric requirement parser. Invalid or incomplete expressions are rejected.
    pub fn try_parse_fabric<S: AsRef<str>>(alternatives: &[S]) -> Result<Self, &'static str> {
        if alternatives.is_empty() {
            return Err("empty alternatives");
        }

        let source = alternatives
            .iter()
            .map(|s| s.as_ref())
            .collect::<Vec<_>>()
            .join(" || ");

        let mut any_of = Vec::new();
        for alternative in alternatives {
            for alt in alternative.as_ref().split("||") {
                any_of.push(parse_fabric_clause(alt)?);
            }
        }

        Ok(Self { source, any_of })
    }

    // ---- Maven (Forge/NeoForge):  "[1.20.1,1.21)", "[1.0]", "(,1.0],[2.0,)", "1.0" (= minimum)
    pub fn parse_maven(src: &str) -> Self {
        let text = src.trim();
        if text.is_empty() || text == "*" {
            return Self::any();
        }
        let is_open = |c: char| c == '[' || c == '(';
        let is_close = |c: char| c == ']' || c == ')';

        let mut clauses: Vec<Clause> = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find(is_open) {
            let Some(len) = rest[start..].find(is_close) else {
                break;
            };
            let end = start + len;
            clauses.push(interval(&rest[start..=end]));
            rest = &rest[end + 1..];
        }
        if clauses.is_empty() {
            clauses.push(vec![when(t_ge, text)]); // soft requirement => treated as a minimum
        }
        Self {
            source: text.to_owned(),
            any_of: clauses,
        }
    }
}

fn interval(text: &str) -> Clause {
    let lower_inclusive = text.starts_with('[');
    let upper_inclusive = text.ends_with(']');
    let inner = &text[1..text.len() - 1];
    let lower_ops: [Test; 2] = [t_gt, t_ge];
    let upper_ops: [Test; 2] = [t_lt, t_le];

    match inner.split_once(',') {
        None => vec![when(t_eq, inner.trim())],
        Some((lo, hi)) => {
            let (lo, hi) = (lo.trim(), hi.trim());
            let mut clause = Clause::new();
            if !lo.is_empty() {
                clause.push(when(lower_ops[lower_inclusive as usize], lo));
            }
            if !hi.is_empty() {
                clause.push(when(upper_ops[upper_inclusive as usize], hi));
            }
            clause
        }
    }
}

// ---- Fabric token handling (table driven)

type TokenParser = fn(&str) -> Clause;

fn is_wild(p: &str) -> bool {
    matches!(p, "x" | "X" | "*")
}

fn strip_wildcards(s: &str) -> String {
    s.split('.')
        .take_while(|p| !is_wild(p))
        .collect::<Vec<_>>()
        .join(".")
}

fn nums(s: &str) -> Vec<u64> {
    s.split('.').map_while(|p| p.parse().ok()).collect()
}

fn dotted(n: &[u64]) -> String {
    n.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
}

fn op(test: Test, rest: &str) -> Clause {
    let bound = strip_wildcards(rest);
    (!bound.is_empty())
        .then(|| when(test, &bound))
        .into_iter()
        .collect()
}

/// `>= lower` and `< (upper_nums with component `bump_at` incremented)`
fn range(lower: &str, upper_nums: &[u64], bump_at: usize) -> Clause {
    let mut upper = upper_nums[..=bump_at].to_vec();
    upper[bump_at] += 1;
    vec![when(t_ge, lower), when(t_lt, &dotted(&upper))]
}

fn p_ge(s: &str) -> Clause {
    op(t_ge, s)
}
fn p_le(s: &str) -> Clause {
    op(t_le, s)
}
fn p_gt(s: &str) -> Clause {
    op(t_gt, s)
}
fn p_lt(s: &str) -> Clause {
    op(t_lt, s)
}
fn p_eq(s: &str) -> Clause {
    op(t_eq, s)
}

fn p_tilde(s: &str) -> Clause {
    let n = nums(s);
    if n.is_empty() {
        return Clause::new();
    }
    range(s, &n, (n.len() >= 2) as usize)
}

fn p_caret(s: &str) -> Clause {
    let n = nums(s);
    if n.is_empty() {
        return Clause::new();
    }
    let idx = n.iter().position(|&x| x != 0).unwrap_or(n.len() - 1);
    range(s, &n, idx)
}

fn p_bare(s: &str) -> Clause {
    if s.split('.').any(is_wild) {
        let n = nums(s);
        return if n.is_empty() {
            Clause::new()
        } else {
            range(&dotted(&n), &n, n.len() - 1)
        };
    }
    vec![when(t_eq, s)]
}

/// Longer prefixes first.
const PREFIXES: [(&str, TokenParser); 7] = [
    (">=", p_ge),
    ("<=", p_le),
    (">", p_gt),
    ("<", p_lt),
    ("=", p_eq),
    ("~", p_tilde),
    ("^", p_caret),
];

fn parse_token(tok: &str) -> Clause {
    PREFIXES
        .iter()
        .find(|(prefix, _)| tok.starts_with(*prefix))
        .map_or_else(|| p_bare(tok), |(prefix, f)| f(&tok[prefix.len()..]))
}

fn valid_version_literal(value: &str, allow_wildcard: bool) -> bool {
    if value.is_empty()
        || !value.is_ascii()
        || value.starts_with('.')
        || value.ends_with('.')
        || value.contains("..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+' | b'*'))
    {
        return false;
    }

    let parts: Vec<_> = value.split('.').collect();
    let wildcard_positions: Vec<_> = parts
        .iter()
        .enumerate()
        .filter(|(_, part)| is_wild(part))
        .map(|(index, _)| index)
        .collect();

    if wildcard_positions.is_empty() {
        return true;
    }

    allow_wildcard
        && wildcard_positions.len() == 1
        && wildcard_positions[0] == parts.len() - 1
        && parts[..parts.len() - 1]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_fabric_clause(text: &str) -> Result<Clause, &'static str> {
    let mut clause = Clause::new();
    let mut pending = String::new();
    let mut saw_token = false;

    for part in text.split_whitespace() {
        if part
            .bytes()
            .all(|b| matches!(b, b'<' | b'>' | b'=' | b'~' | b'^'))
        {
            pending.push_str(part);
            continue;
        }

        let token = format!("{pending}{part}");
        pending.clear();

        let (operator, value) = PREFIXES
            .iter()
            .find(|(prefix, _)| token.starts_with(*prefix))
            .map(|(prefix, _)| (Some(*prefix), &token[prefix.len()..]))
            .unwrap_or((None, token.as_str()));

        let allow_wildcard = operator.is_none() || operator == Some("=");
        if !valid_version_literal(value, allow_wildcard) {
            return Err("invalid version token");
        }

        // Tilde and caret ranges must start with numeric components.
        if matches!(operator, Some("~") | Some("^"))
            && !value
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("invalid tilde/caret version");
        }

        let parsed = match operator {
            None => p_bare(value),
            Some(">=") => p_ge(value),
            Some("<=") => p_le(value),
            Some(">") => p_gt(value),
            Some("<") => p_lt(value),
            Some("=") => p_eq(value),
            Some("~") => p_tilde(value),
            Some("^") => p_caret(value),
            _ => return Err("unsupported version operator"),
        };
        if parsed.is_empty() && value != "*" && !value.split('.').any(is_wild) {
            return Err("version token produced an empty constraint");
        }

        clause.extend(parsed);
        saw_token = true;
    }

    if !pending.is_empty() {
        return Err("operator is missing its version");
    }
    if !saw_token {
        return Err("empty version alternative");
    }

    Ok(clause)
}

/// Splits on whitespace and glues stand-alone operators (">= 1.20") to their operand.
fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pending = String::new();
    for t in text.split_whitespace() {
        if t.chars().all(|c| "<>=~^".contains(c)) {
            pending.push_str(t);
        } else {
            out.push(format!("{pending}{t}"));
            pending.clear();
        }
    }
    out
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.source.trim();
        f.write_str(["*", text][!text.is_empty() as usize])
    }
}

impl Serialize for VersionReq {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

// ------------------------------------------------------------ McVersion

#[derive(Debug, Clone)]
pub enum McVersion {
    /// Orderable: 1.2.5, 1.7.10, 1.20.1, 1.20-pre1, 1.21.4-rc1, 26.1 ...
    Release(Version),
    /// Not orderable against releases: 24w14a, b1.7.3, rd-132211, ...
    Unordered(String),
}

fn is_weekly_snapshot(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 5
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b'w'
        && b[3].is_ascii_digit()
}

impl McVersion {
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim();
        let numeric_start = raw.chars().next().is_some_and(|c| c.is_ascii_digit());
        match numeric_start && !is_weekly_snapshot(raw) {
            true => McVersion::Release(Version::parse(raw)),
            false => McVersion::Unordered(raw.to_owned()),
        }
    }

    pub fn matches(&self, req: &VersionReq) -> Verdict {
        match self {
            McVersion::Release(v) => Verdict::from_bool(req.matches(v)),
            McVersion::Unordered(raw) => [Verdict::Unknown, Verdict::Compatible]
                [(req.is_any() || req.mentions(raw)) as usize],
        }
    }
}

impl fmt::Display for McVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McVersion::Release(v) => write!(f, "{v}"),
            McVersion::Unordered(s) => f.write_str(s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s)
    }

    #[test]
    fn ordering() {
        assert!(v("1.20.1") > v("1.20"));
        assert!(v("1.20") == v("1.20.0"));
        assert!(v("1.20-pre1") < v("1.20"));
        assert!(v("1.9") < v("1.10"));
        assert!(v("26.1") > v("1.21.11"));
    }

    #[test]
    fn fabric_ranges() {
        let r = VersionReq::parse_fabric(&[">=1.20 <1.21"]);
        assert!(r.matches(&v("1.20.4")) && !r.matches(&v("1.21")));
        let r = VersionReq::parse_fabric(&["1.20.x"]);
        assert!(r.matches(&v("1.20.6")) && !r.matches(&v("1.19.4")));
        let r = VersionReq::parse_fabric(&["~1.20.1"]);
        assert!(r.matches(&v("1.20.4")) && !r.matches(&v("1.21")));
        let r = VersionReq::parse_fabric(&["^1.2"]);
        assert!(r.matches(&v("1.9")) && !r.matches(&v("2.0")));
        let r = VersionReq::parse_fabric(&["1.16.5", "1.18.2"]);
        assert!(r.matches(&v("1.18.2")) && !r.matches(&v("1.17")));
        assert!(VersionReq::parse_fabric(&["*"]).matches(&v("0.1")));
    }

    #[test]
    fn strict_fabric_parser_rejects_invalid_or_empty_constraints() {
        for invalid in [
            "", "   ", "||", ">= ", ">=", "~", "^", "1..20", "1.20?", "1.20.x.2", "~release",
            "^release",
        ] {
            assert!(
                VersionReq::try_parse_fabric(&[invalid]).is_err(),
                "must reject {invalid:?}"
            );
        }

        assert!(VersionReq::try_parse_fabric(&["*"])
            .unwrap()
            .matches(&v("0.1")));
        assert!(VersionReq::try_parse_fabric(&["1.20.x"])
            .unwrap()
            .matches(&v("1.20.6")));
        assert!(VersionReq::try_parse_fabric(&[">= 1.20 < 1.21"])
            .unwrap()
            .matches(&v("1.20.4")));
        assert!(VersionReq::try_parse_fabric(&["1.16.5", "1.18.2"])
            .unwrap()
            .matches(&v("1.18.2")));
    }

    #[test]
    fn maven_ranges() {
        let r = VersionReq::parse_maven("[1.20.1,1.21)");
        assert!(r.matches(&v("1.20.6")) && !r.matches(&v("1.21")));
        let r = VersionReq::parse_maven("[1.20.1]");
        assert!(r.matches(&v("1.20.1")) && !r.matches(&v("1.20.2")));
        let r = VersionReq::parse_maven("(,1.0],[2.0,)");
        assert!(r.matches(&v("0.5")) && !r.matches(&v("1.5")) && r.matches(&v("2.0")));
    }

    #[test]
    fn minecraft_versions() {
        let req = VersionReq::parse_fabric(&[">=1.20"]);
        assert_eq!(
            McVersion::parse("1.20.1").matches(&req),
            Verdict::Compatible
        );
        assert_eq!(
            McVersion::parse("1.19.4").matches(&req),
            Verdict::Incompatible
        );
        assert_eq!(McVersion::parse("24w14a").matches(&req), Verdict::Unknown);
    }
}
