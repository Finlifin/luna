//! Zero-dependency SemVer 2.0 version and requirement engine for Luna packages.
//!
//! Supported `VersionReq` syntax:
//! - Wildcards: `*`, `1.*`, `1.2.*` (also `x` / `X`)
//! - Caret requirements: `^1.2.3`, `^0.2.3`, `^0.0.3`, `^1.2`, `^1`
//! - Tilde requirements: `~1.2.3`, `~1.2`, `~1`
//! - Comparison operators: `>=`, `<=`, `>`, `<`, `=`
//! - Bare version: `1.2.3` (standard Cargo-compatible caret `^` semantics)
//! - Conjunction (AND): comma-separated comparators, e.g. `>=1.2.0, <2.0.0`
//! - Disjunction (OR): `||`-separated clauses, e.g. `^1.0.0 || ^2.0.0`
//!
//! Pre-release matching follows standard SemVer/Cargo semantics: a pre-release
//! version matches an AND-clause only when every comparator holds and at least
//! one comparator in that clause names a pre-release on the same
//! `(major, minor, patch)` triple. Build metadata (`+...`) is preserved in
//! `Display` and ignored for precedence and matching per SemVer 2.0 §10.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

/// A strict Semantic Version 2.0 (`MAJOR.MINOR.PATCH[-PRE][+BUILD]`).
#[derive(Debug, Clone)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
    pub build: Option<String>,
}

impl Version {
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: Vec::new(),
            build: None,
        }
    }

    /// Parse a strict SemVer 2.0 version string.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("invalid SemVer version '': version must not be empty".into());
        }
        if trimmed != input {
            return Err(format!(
                "invalid SemVer version '{input}': unexpected leading or trailing whitespace"
            ));
        }

        let (without_build, build) = match input.split_once('+') {
            Some((head, build_part)) => {
                validate_build_metadata(input, build_part)?;
                (head, Some(build_part.to_owned()))
            }
            None => (input, None),
        };

        let (core, pre) = match without_build.split_once('-') {
            Some((head, pre_part)) => {
                let ids = parse_prerelease(input, pre_part)?;
                (head, ids)
            }
            None => (without_build, Vec::new()),
        };

        let mut parts = core.split('.');
        let major_str = parts
            .next()
            .ok_or_else(|| format!("invalid SemVer version '{input}': missing major number"))?;
        let minor_str = parts
            .next()
            .ok_or_else(|| format!("invalid SemVer version '{input}': missing minor number"))?;
        let patch_str = parts
            .next()
            .ok_or_else(|| format!("invalid SemVer version '{input}': missing patch number"))?;
        if parts.next().is_some() {
            return Err(format!(
                "invalid SemVer version '{input}': expected exactly MAJOR.MINOR.PATCH"
            ));
        }

        let major = parse_numeric_core(input, "major", major_str)?;
        let minor = parse_numeric_core(input, "minor", minor_str)?;
        let patch = parse_numeric_core(input, "patch", patch_str)?;

        Ok(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }

    /// SemVer 2.0 §11 precedence comparison (ignores build metadata).
    pub fn cmp_precedence(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| cmp_prerelease(&self.pre, &other.pre))
    }

    /// Exact structural equality including build metadata.
    pub fn exact_eq(&self, other: &Self) -> bool {
        self.major == other.major
            && self.minor == other.minor
            && self.patch == other.patch
            && self.pre == other.pre
            && self.build == other.build
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_precedence(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_precedence(other)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (index, id) in self.pre.iter().enumerate() {
                if index > 0 {
                    f.write_str(".")?;
                }
                f.write_str(id)?;
            }
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

impl FromStr for Version {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

fn parse_numeric_core(full: &str, label: &str, raw: &str) -> Result<u64, String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid SemVer version '{full}': {label} component '{raw}' must be an unsigned integer"
        ));
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return Err(format!(
            "invalid SemVer version '{full}': {label} component '{raw}' must not have leading zeros"
        ));
    }
    raw.parse::<u64>().map_err(|_| {
        format!("invalid SemVer version '{full}': {label} component '{raw}' overflows u64")
    })
}

fn is_semver_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

fn parse_prerelease(full: &str, raw: &str) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        return Err(format!(
            "invalid SemVer version '{full}': pre-release section after '-' must not be empty"
        ));
    }
    let mut ids = Vec::new();
    for part in raw.split('.') {
        if part.is_empty() {
            return Err(format!(
                "invalid SemVer version '{full}': empty pre-release identifier"
            ));
        }
        if !part.bytes().all(is_semver_ident_char) {
            return Err(format!(
                "invalid SemVer version '{full}': pre-release identifier '{part}' contains invalid characters"
            ));
        }
        if part.bytes().all(|b| b.is_ascii_digit()) && part.len() > 1 && part.starts_with('0') {
            return Err(format!(
                "invalid SemVer version '{full}': numeric pre-release identifier '{part}' must not have leading zeros"
            ));
        }
        ids.push(part.to_owned());
    }
    Ok(ids)
}

fn validate_build_metadata(full: &str, raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err(format!(
            "invalid SemVer version '{full}': build metadata after '+' must not be empty"
        ));
    }
    for part in raw.split('.') {
        if part.is_empty() {
            return Err(format!(
                "invalid SemVer version '{full}': empty build metadata identifier"
            ));
        }
        if !part.bytes().all(is_semver_ident_char) {
            return Err(format!(
                "invalid SemVer version '{full}': build metadata identifier '{part}' contains invalid characters"
            ));
        }
    }
    Ok(())
}

fn cmp_prerelease(left: &[String], right: &[String]) -> Ordering {
    match (left.is_empty(), right.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (l, r) in left.iter().zip(right.iter()) {
                let l_num = l.bytes().all(|b| b.is_ascii_digit());
                let r_num = r.bytes().all(|b| b.is_ascii_digit());
                let ord = match (l_num, r_num) {
                    // Numeric identifiers have no leading zeros, so length then ASCII compares exact integer value.
                    (true, true) => l.len().cmp(&r.len()).then_with(|| l.cmp(r)),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => l.cmp(r),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            left.len().cmp(&right.len())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Caret,
    Tilde,
    Exact,
    Greater,
    GreaterEq,
    Less,
    LessEq,
    Wildcard,
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Op::Caret => f.write_str("^"),
            Op::Tilde => f.write_str("~"),
            Op::Exact => f.write_str("="),
            Op::Greater => f.write_str(">"),
            Op::GreaterEq => f.write_str(">="),
            Op::Less => f.write_str("<"),
            Op::LessEq => f.write_str("<="),
            Op::Wildcard => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparator {
    pub op: Op,
    pub major: Option<u64>,
    pub minor: Option<u64>,
    pub patch: Option<u64>,
    pub pre: Vec<String>,
}

impl Comparator {
    fn matches_ignore_pre_gate(&self, v: &Version) -> bool {
        match self.op {
            Op::Wildcard => match (self.major, self.minor) {
                (None, _) => true,
                (Some(maj), None) => v.major == maj,
                (Some(maj), Some(min)) => v.major == maj && v.minor == min,
            },
            Op::Exact => {
                let Some(maj) = self.major else {
                    return false;
                };
                if v.major != maj {
                    return false;
                }
                if let Some(min) = self.minor {
                    if v.minor != min {
                        return false;
                    }
                    if let Some(pat) = self.patch {
                        return v.patch == pat
                            && cmp_prerelease(&v.pre, &self.pre) == Ordering::Equal;
                    }
                }
                true
            }
            Op::Greater => {
                let Some(maj) = self.major else {
                    return false;
                };
                match (self.minor, self.patch) {
                    (None, None) => v.major > maj,
                    (Some(min), None) => v.major > maj || (v.major == maj && v.minor > min),
                    (Some(min), Some(pat)) => {
                        let bound = Version {
                            major: maj,
                            minor: min,
                            patch: pat,
                            pre: self.pre.clone(),
                            build: None,
                        };
                        v.cmp_precedence(&bound) == Ordering::Greater
                    }
                    (None, Some(_)) => false,
                }
            }
            Op::GreaterEq => {
                let Some(maj) = self.major else {
                    return false;
                };
                let bound = Version {
                    major: maj,
                    minor: self.minor.unwrap_or(0),
                    patch: self.patch.unwrap_or(0),
                    pre: self.pre.clone(),
                    build: None,
                };
                v.cmp_precedence(&bound) != Ordering::Less
            }
            Op::Less => {
                let Some(maj) = self.major else {
                    return false;
                };
                let bound = Version {
                    major: maj,
                    minor: self.minor.unwrap_or(0),
                    patch: self.patch.unwrap_or(0),
                    pre: self.pre.clone(),
                    build: None,
                };
                v.cmp_precedence(&bound) == Ordering::Less
            }
            Op::LessEq => {
                let Some(maj) = self.major else {
                    return false;
                };
                match (self.minor, self.patch) {
                    (None, None) => v.major <= maj,
                    (Some(min), None) => v.major < maj || (v.major == maj && v.minor <= min),
                    (Some(min), Some(pat)) => {
                        let bound = Version {
                            major: maj,
                            minor: min,
                            patch: pat,
                            pre: self.pre.clone(),
                            build: None,
                        };
                        v.cmp_precedence(&bound) != Ordering::Greater
                    }
                    (None, Some(_)) => false,
                }
            }
            Op::Tilde => {
                let Some(maj) = self.major else {
                    return false;
                };
                let lower = Version {
                    major: maj,
                    minor: self.minor.unwrap_or(0),
                    patch: self.patch.unwrap_or(0),
                    pre: self.pre.clone(),
                    build: None,
                };
                if v.cmp_precedence(&lower) == Ordering::Less {
                    return false;
                }
                match self.minor {
                    None => v.major == maj,
                    Some(min) => v.major == maj && v.minor == min,
                }
            }
            Op::Caret => {
                let Some(maj) = self.major else {
                    return false;
                };
                let lower = Version {
                    major: maj,
                    minor: self.minor.unwrap_or(0),
                    patch: self.patch.unwrap_or(0),
                    pre: self.pre.clone(),
                    build: None,
                };
                if v.cmp_precedence(&lower) == Ordering::Less {
                    return false;
                }
                if maj > 0 {
                    v.major == maj
                } else {
                    match (self.minor, self.patch) {
                        (None, _) => v.major == 0,
                        (Some(0), None) => v.major == 0 && v.minor == 0,
                        (Some(0), Some(pat)) => v.major == 0 && v.minor == 0 && v.patch == pat,
                        (Some(min), _) => v.major == 0 && v.minor == min,
                    }
                }
            }
        }
    }

    fn allows_prerelease_of(&self, v: &Version) -> bool {
        if self.pre.is_empty() {
            return false;
        }
        self.major == Some(v.major)
            && self.minor.unwrap_or(0) == v.minor
            && self.patch.unwrap_or(0) == v.patch
    }
}

impl fmt::Display for Comparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.op {
            Op::Wildcard => match (self.major, self.minor) {
                (None, _) => f.write_str("*"),
                (Some(maj), None) => write!(f, "{maj}.*"),
                (Some(maj), Some(min)) => write!(f, "{maj}.{min}.*"),
            },
            op => {
                write!(f, "{op}")?;
                if let Some(maj) = self.major {
                    write!(f, "{maj}")?;
                    if let Some(min) = self.minor {
                        write!(f, ".{min}")?;
                        if let Some(pat) = self.patch {
                            write!(f, ".{pat}")?;
                        }
                    }
                }
                if !self.pre.is_empty() {
                    f.write_str("-")?;
                    for (idx, id) in self.pre.iter().enumerate() {
                        if idx > 0 {
                            f.write_str(".")?;
                        }
                        f.write_str(id)?;
                    }
                }
                Ok(())
            }
        }
    }
}

/// A SemVer 2.0 version requirement supporting comma-separated AND comparators
/// and `||`-separated OR clauses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionReq {
    /// Disjunction (`||`) of conjunctions (`,`) of comparators.
    pub clauses: Vec<Vec<Comparator>>,
}

impl VersionReq {
    /// Parse a SemVer version requirement expression.
    ///
    /// Bare versions (e.g. `"0.1.0"`, `"1.2.3"`) use standard Cargo-compatible
    /// caret (`^`) semantics.
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("invalid SemVer requirement '': requirement must not be empty".into());
        }

        let mut clauses = Vec::new();
        for raw_clause in trimmed.split("||") {
            let clause_str = raw_clause.trim();
            if clause_str.is_empty() {
                return Err(format!(
                    "invalid SemVer requirement '{input}': empty clause around '||'"
                ));
            }
            let mut comparators = Vec::new();
            for raw_comp in clause_str.split(',') {
                let comp_str = raw_comp.trim();
                if comp_str.is_empty() {
                    return Err(format!(
                        "invalid SemVer requirement '{input}': empty comparator around ','"
                    ));
                }
                comparators.push(parse_comparator(input, comp_str)?);
            }
            clauses.push(comparators);
        }

        Ok(Self { clauses })
    }

    /// Evaluate whether `version` satisfies this requirement.
    pub fn matches(&self, version: &Version) -> bool {
        self.clauses.iter().any(|clause| {
            let all_match = clause
                .iter()
                .all(|comp| comp.matches_ignore_pre_gate(version));
            if !all_match {
                return false;
            }
            if version.pre.is_empty() {
                true
            } else {
                clause.iter().any(|comp| comp.allows_prerelease_of(version))
            }
        })
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (c_idx, clause) in self.clauses.iter().enumerate() {
            if c_idx > 0 {
                f.write_str(" || ")?;
            }
            for (idx, comp) in clause.iter().enumerate() {
                if idx > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{comp}")?;
            }
        }
        Ok(())
    }
}

impl FromStr for VersionReq {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

fn is_wildcard_token(s: &str) -> bool {
    matches!(s, "*" | "x" | "X")
}

fn parse_comparator(full: &str, raw: &str) -> Result<Comparator, String> {
    let raw = raw.trim();
    if is_wildcard_token(raw) {
        return Ok(Comparator {
            op: Op::Wildcard,
            major: None,
            minor: None,
            patch: None,
            pre: Vec::new(),
        });
    }

    let (op, rest, explicit_op) = if let Some(r) = raw.strip_prefix(">=") {
        (Op::GreaterEq, r.trim(), true)
    } else if let Some(r) = raw.strip_prefix("<=") {
        (Op::LessEq, r.trim(), true)
    } else if let Some(r) = raw.strip_prefix('>') {
        (Op::Greater, r.trim(), true)
    } else if let Some(r) = raw.strip_prefix('<') {
        (Op::Less, r.trim(), true)
    } else if let Some(r) = raw.strip_prefix('=') {
        (Op::Exact, r.trim(), true)
    } else if let Some(r) = raw.strip_prefix('^') {
        (Op::Caret, r.trim(), true)
    } else if let Some(r) = raw.strip_prefix('~') {
        (Op::Tilde, r.trim(), true)
    } else {
        (Op::Caret, raw, false)
    };

    if rest.is_empty() {
        return Err(format!(
            "invalid SemVer requirement '{full}': missing version after operator in '{raw}'"
        ));
    }

    // Strip optional build metadata after validating it.
    let without_build = match rest.split_once('+') {
        Some((head, build_part)) => {
            validate_build_metadata(full, build_part)?;
            head
        }
        None => rest,
    };

    let (core, pre) = match without_build.split_once('-') {
        Some((head, pre_part)) => {
            let ids = parse_prerelease(full, pre_part)?;
            (head, ids)
        }
        None => (without_build, Vec::new()),
    };

    let segments: Vec<&str> = core.split('.').collect();
    if segments.is_empty() || segments.len() > 3 {
        return Err(format!(
            "invalid SemVer requirement '{full}': malformed version '{raw}'"
        ));
    }

    // Handle wildcard patterns like `1.*`, `1.2.*`, `1.x`.
    if segments.iter().any(|s| is_wildcard_token(s)) {
        if explicit_op {
            return Err(format!(
                "invalid SemVer requirement '{full}': wildcard cannot be combined with operator in '{raw}'"
            ));
        }
        if !pre.is_empty() {
            return Err(format!(
                "invalid SemVer requirement '{full}': wildcard cannot include pre-release in '{raw}'"
            ));
        }
        return match segments.as_slice() {
            [a] if is_wildcard_token(a) => Ok(Comparator {
                op: Op::Wildcard,
                major: None,
                minor: None,
                patch: None,
                pre: Vec::new(),
            }),
            [maj, b] if is_wildcard_token(b) => Ok(Comparator {
                op: Op::Wildcard,
                major: Some(parse_numeric_core(full, "major", maj)?),
                minor: None,
                patch: None,
                pre: Vec::new(),
            }),
            [maj, min, c] if is_wildcard_token(c) => {
                if is_wildcard_token(min) {
                    Ok(Comparator {
                        op: Op::Wildcard,
                        major: Some(parse_numeric_core(full, "major", maj)?),
                        minor: None,
                        patch: None,
                        pre: Vec::new(),
                    })
                } else {
                    Ok(Comparator {
                        op: Op::Wildcard,
                        major: Some(parse_numeric_core(full, "major", maj)?),
                        minor: Some(parse_numeric_core(full, "minor", min)?),
                        patch: None,
                        pre: Vec::new(),
                    })
                }
            }
            _ => Err(format!(
                "invalid SemVer requirement '{full}': misplaced wildcard in '{raw}'"
            )),
        };
    }

    let major = parse_numeric_core(full, "major", segments[0])?;
    let minor = if segments.len() >= 2 {
        Some(parse_numeric_core(full, "minor", segments[1])?)
    } else {
        None
    };
    let patch = if segments.len() == 3 {
        Some(parse_numeric_core(full, "patch", segments[2])?)
    } else {
        None
    };

    if !pre.is_empty() && patch.is_none() {
        return Err(format!(
            "invalid SemVer requirement '{full}': pre-release requires full MAJOR.MINOR.PATCH in '{raw}'"
        ));
    }

    Ok(Comparator {
        op,
        major: Some(major),
        minor,
        patch,
        pre,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse_and_display_roundtrip() {
        let v = Version::parse("1.2.3-alpha.1+build.42").unwrap();
        assert_eq!(v.major, 1);
        assert_eq!(v.minor, 2);
        assert_eq!(v.patch, 3);
        assert_eq!(v.pre, vec!["alpha", "1"]);
        assert_eq!(v.build.as_deref(), Some("build.42"));
        assert_eq!(v.to_string(), "1.2.3-alpha.1+build.42");

        assert_eq!(Version::parse("0.0.0").unwrap().to_string(), "0.0.0");
    }

    #[test]
    fn version_rejects_invalid_inputs() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3+",
            "1.2.3-01",
            "1.2.3-alpha..1",
            "1.2.3+build..1",
            "1.2.3-alpha_1",
            " 1.2.3",
            "1.2.3 ",
        ] {
            assert!(
                Version::parse(bad).is_err(),
                "expected SemVer rejection for '{bad}'"
            );
        }
    }

    #[test]
    fn version_precedence_matches_semver_2_spec() {
        // SemVer 2.0 §11 canonical ordering example:
        let ordered = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0",
            "2.0.0",
        ];
        let parsed: Vec<Version> = ordered.iter().map(|s| Version::parse(s).unwrap()).collect();
        for pair in parsed.windows(2) {
            assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
        }

        // Numeric pre-release < alphanumeric pre-release.
        assert!(Version::parse("1.0.0-1").unwrap() < Version::parse("1.0.0-alpha").unwrap());
        // Build metadata does not affect precedence.
        let a = Version::parse("1.0.0+20130313144700").unwrap();
        let b = Version::parse("1.0.0+exp.sha.5114f85").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), Ordering::Equal);
        assert!(!a.exact_eq(&b));
    }

    #[test]
    fn caret_requirements_handle_major_zero_x_and_zero_zero_x() {
        let r1 = VersionReq::parse("^1.2.3").unwrap();
        assert!(!r1.matches(&Version::parse("1.2.2").unwrap()));
        assert!(r1.matches(&Version::parse("1.2.3").unwrap()));
        assert!(r1.matches(&Version::parse("1.9.9").unwrap()));
        assert!(!r1.matches(&Version::parse("2.0.0").unwrap()));
        assert!(!r1.matches(&Version::parse("1.3.0-alpha").unwrap()));

        let r02 = VersionReq::parse("^0.2.3").unwrap();
        assert!(!r02.matches(&Version::parse("0.2.2").unwrap()));
        assert!(r02.matches(&Version::parse("0.2.3").unwrap()));
        assert!(r02.matches(&Version::parse("0.2.9").unwrap()));
        assert!(!r02.matches(&Version::parse("0.3.0").unwrap()));

        let r003 = VersionReq::parse("^0.0.3").unwrap();
        assert!(!r003.matches(&Version::parse("0.0.2").unwrap()));
        assert!(r003.matches(&Version::parse("0.0.3").unwrap()));
        assert!(!r003.matches(&Version::parse("0.0.4").unwrap()));

        // Bare version uses caret semantics.
        let bare = VersionReq::parse("0.1.0").unwrap();
        assert!(bare.matches(&Version::parse("0.1.0").unwrap()));
        assert!(bare.matches(&Version::parse("0.1.5").unwrap()));
        assert!(!bare.matches(&Version::parse("0.2.0").unwrap()));
    }

    #[test]
    fn tilde_exact_range_wildcard_and_boolean_combinations() {
        let tilde = VersionReq::parse("~1.2.3").unwrap();
        assert!(!tilde.matches(&Version::parse("1.2.2").unwrap()));
        assert!(tilde.matches(&Version::parse("1.2.3").unwrap()));
        assert!(tilde.matches(&Version::parse("1.2.9").unwrap()));
        assert!(!tilde.matches(&Version::parse("1.3.0").unwrap()));

        let exact = VersionReq::parse("=1.2.3").unwrap();
        assert!(exact.matches(&Version::parse("1.2.3").unwrap()));
        assert!(exact.matches(&Version::parse("1.2.3+meta").unwrap()));
        assert!(!exact.matches(&Version::parse("1.2.4").unwrap()));

        let and_req = VersionReq::parse(">=1.2.0, <2.0.0").unwrap();
        assert!(!and_req.matches(&Version::parse("1.1.9").unwrap()));
        assert!(and_req.matches(&Version::parse("1.2.0").unwrap()));
        assert!(and_req.matches(&Version::parse("1.9.9").unwrap()));
        assert!(!and_req.matches(&Version::parse("2.0.0").unwrap()));

        let or_req = VersionReq::parse("^1.2.0 || >=3.0.0, <=3.2.0").unwrap();
        assert!(or_req.matches(&Version::parse("1.5.0").unwrap()));
        assert!(!or_req.matches(&Version::parse("2.0.0").unwrap()));
        assert!(or_req.matches(&Version::parse("3.0.0").unwrap()));
        assert!(or_req.matches(&Version::parse("3.2.0").unwrap()));
        assert!(!or_req.matches(&Version::parse("3.2.1").unwrap()));

        let star = VersionReq::parse("*").unwrap();
        assert!(star.matches(&Version::parse("0.0.1").unwrap()));
        assert!(star.matches(&Version::parse("9.9.9").unwrap()));
        assert!(!star.matches(&Version::parse("1.0.0-alpha").unwrap()));

        let star_minor = VersionReq::parse("1.2.*").unwrap();
        assert!(star_minor.matches(&Version::parse("1.2.0").unwrap()));
        assert!(star_minor.matches(&Version::parse("1.2.7").unwrap()));
        assert!(!star_minor.matches(&Version::parse("1.3.0").unwrap()));

        let pre_req = VersionReq::parse(">=1.2.3-alpha.1, <2.0.0").unwrap();
        assert!(!pre_req.matches(&Version::parse("1.2.3-alpha.0").unwrap()));
        assert!(pre_req.matches(&Version::parse("1.2.3-alpha.1").unwrap()));
        assert!(pre_req.matches(&Version::parse("1.2.3-beta").unwrap()));
        assert!(pre_req.matches(&Version::parse("1.2.3").unwrap()));
        assert!(!pre_req.matches(&Version::parse("1.2.4-alpha").unwrap()));
    }

    #[test]
    fn requirement_rejects_malformed_expressions() {
        for bad in [
            "",
            "^",
            "~",
            ">= ",
            "^1.2.3,",
            ",^1.2.3",
            "^1.2.3 ||",
            "|| ^1.2.3",
            "==1.2.3",
            "^1.*",
            "^1.2-alpha",
            "1.2.3.4",
            "01.0.0",
        ] {
            assert!(
                VersionReq::parse(bad).is_err(),
                "expected VersionReq rejection for '{bad}'"
            );
        }
    }
}
