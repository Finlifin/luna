//! FL3 wire format (proposal 0009). The readable view is deliberately lossy.
//! Its digest is derived from the entire contract, never from the view.
use flurry_hash::Sha256;
use std::fmt::Write;

pub type Digest = [u8; 32];

const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";

const LIMIT: usize = 240;

const VIEW_LIMIT: usize = LIMIT - 5 - 33;

fn length(h: &mut Sha256, mut n: usize) {
    while n >= 128 {
        h.update_u8((n as u8) | 128);
        n >>= 7;
    }
    h.update_u8(n as u8);
}

pub fn atom(bytes: impl AsRef<[u8]>) -> Digest {
    let bytes = bytes.as_ref();
    let mut h = Sha256::new();
    h.update_u8(0);
    length(&mut h, bytes.len());
    h.update(bytes);
    h.finalize()
}

pub fn node(tag: &str, children: &[Digest]) -> Digest {
    let mut h = Sha256::new();
    h.update_u8(1);
    length(&mut h, tag.len());
    h.update(tag.as_bytes());
    length(&mut h, children.len());
    for child in children {
        h.update(child);
    }
    h.finalize()
}

pub fn full_digest(root: Digest) -> Digest {
    let mut h = Sha256::new();
    h.update(b"flurry.link.v3\0");
    h.update(&root);
    h.finalize()
}

fn plain(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// An over-budget view collapses deterministically, without slicing UTF-8 or
/// allocating an escaped copy of an arbitrarily large generated identifier.
#[derive(Default)]
pub struct View {
    buf: String,
    overflow: bool,
}

impl View {
    pub fn push(&mut self, s: &str) {
        if self.overflow || s.len() > VIEW_LIMIT - self.buf.len() {
            self.overflow = true;
        } else {
            self.buf.push_str(s);
        }
    }

    pub fn is_full(&self) -> bool {
        self.overflow || self.buf.len() == VIEW_LIMIT
    }

    pub fn segment(&mut self, tag: char, name: &str) {
        if self.overflow || name.is_empty() || name.len() > VIEW_LIMIT || name.contains('\0') {
            self.overflow = true;
            return;
        }
        self.push(&tag.to_string());
        if plain(name) {
            self.push(&format!("{}_", name.len()));
            self.push(name);
        } else {
            self.push(&format!("x{}_", name.len()));
            if name.len() * 2 > VIEW_LIMIT - self.buf.len() {
                self.overflow = true;
                return;
            }
            for b in name.bytes() {
                write!(self.buf, "{b:02x}").unwrap();
            }
        }
    }

    pub fn arguments(&mut self, count: usize) {
        self.push(&format!("G{count}_"));
    }

    /// The path up to (but excluding) the N segment. Include the leaf here
    /// so a long path can still preserve a short leaf.
    pub fn finish(mut self, kind: char, leaf: &str, args: &View, digest: Digest) -> String {
        debug_assert!(role(kind as u8).is_some());
        self.segment('N', leaf);
        if self.overflow || self.buf.len() >= VIEW_LIMIT {
            self = View::default();
            self.push("Z");
            self.segment('N', leaf);
            if self.overflow || self.buf.len() >= VIEW_LIMIT {
                self.buf.truncate(1);
            }
            self.buf.push('X');
        } else if args.overflow || self.buf.len() + args.buf.len() > VIEW_LIMIT {
            self.buf.push('X');
        } else {
            self.buf.push_str(&args.buf);
        }
        let mut name = format!("_FL3{kind}{}H", self.buf);
        for group in digest[..20].chunks_exact(5) {
            let bits = group.iter().fold(0u64, |acc, b| acc << 8 | *b as u64);
            for i in (0..8).rev() {
                name.push(ALPHABET[((bits >> (i * 5)) & 31) as usize] as char);
            }
        }
        name
    }
}

fn role(c: u8) -> Option<&'static str> {
    Some(match c {
        b'F' => "fn",
        b'M' => "method",
        b'S' => "static",
        b'D' => "drop",
        b'V' => "vtable",
        b'T' => "thunk",
        b'C' => "closure",
        b'E' => "effect",
        b'W' => "wrapper",
        _ => return None,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decoded<'a> {
    pub name: String,
    pub role: &'static str,
    pub digest: &'a str,
}

impl std::fmt::Display for Decoded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)?;
        if f.alternate() {
            write!(f, " [{}, {}]", self.role, self.digest)?;
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    Foreign,
    UnknownVersion,
    Malformed,
}

pub fn decode(symbol: &str) -> Result<Decoded<'_>, DecodeError> {
    use DecodeError::*;
    let suffix = symbol.strip_prefix("_FL").ok_or(Foreign)?;
    let rest = suffix.strip_prefix('3').ok_or(UnknownVersion)?;
    if !symbol.is_ascii() || symbol.len() > LIMIT || rest.len() < 36 {
        return Err(Malformed);
    }
    let (view, tail) = rest.split_at(rest.len() - 33);
    let digest = tail
        .strip_prefix('H')
        .filter(|s| s.bytes().all(|b| ALPHABET.contains(&b)))
        .ok_or(Malformed)?;
    let role = role(view.as_bytes()[0]).ok_or(Malformed)?;
    let mut p = Parser {
        rest: &view[1..],
        name: String::new(),
    };
    p.view().ok_or(Malformed)?;
    if !p.rest.is_empty() {
        return Err(Malformed);
    }
    Ok(Decoded {
        name: p.name,
        role,
        digest,
    })
}

// Input is ASCII and bounded to 240 bytes. Counted lists cannot allocate
// before decoding their elements. Each nested type consumes at least one byte.
struct Parser<'a> {
    rest: &'a str,
    name: String,
}

impl<'a> Parser<'a> {
    fn byte(&mut self) -> Option<u8> {
        let c = *self.rest.as_bytes().first()?;
        self.rest = &self.rest[1..];
        Some(c)
    }

    fn count(&mut self, allow_zero: bool) -> Option<usize> {
        let (s, rest) = self.rest.split_once('_')?;
        if s.is_empty()
            || !s.bytes().all(|b| b.is_ascii_digit())
            || s.starts_with('0') && (!allow_zero || s.len() != 1)
        {
            return None;
        }
        self.rest = rest;
        s.parse().ok()
    }

    fn id(&mut self) -> Option<()> {
        let escaped = self.rest.starts_with('x');
        if escaped {
            self.byte()?;
        }
        let n = self.count(false)?;
        let (data, rest) =
            self.rest
                .split_at_checked(if escaped { n.checked_mul(2)? } else { n })?;
        self.rest = rest;
        if escaped {
            if !data
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return None;
            }
            let bytes = (0..data.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&data[i..i + 2], 16).ok())
                .collect::<Option<Vec<_>>>()?;
            let id = std::str::from_utf8(&bytes).ok()?;
            if plain(id) || id.contains('\0') {
                return None;
            }
            write!(self.name, "{id:?}").ok()?;
        } else {
            if !plain(data) {
                return None;
            }
            self.name.push_str(data);
        }
        Some(())
    }

    fn view(&mut self) -> Option<()> {
        if self.rest.starts_with('Z') {
            self.byte()?;
            self.name.push_str("‹…›");
            if self.rest.starts_with('N') {
                self.byte()?;
                self.name.push('.');
                self.id()?;
            }
            if self.rest != "X" {
                return None;
            }
        } else {
            self.path()?;
        }
        if self.rest == "X" {
            self.byte()?;
            self.name.push_str("<‹…›>");
            Some(())
        } else {
            self.args()
        }
    }

    fn path(&mut self) -> Option<()> {
        if self.byte()? != b'P' {
            return None;
        }
        self.id()?;
        loop {
            self.name.push('.');
            match self.byte()? {
                b'M' | b'T' | b'I' | b'L' => self.id()?,
                b'N' => return self.id(),
                _ => return None,
            }
        }
    }

    fn args(&mut self) -> Option<()> {
        if self.byte()? != b'G' {
            return None;
        }
        let n = self.count(true)?;
        if n == 0 {
            return Some(());
        }
        if n > self.rest.len() {
            return None;
        }
        self.name.push('<');
        for i in 0..n {
            if i != 0 {
                self.name.push_str(", ");
            }
            match self.byte()? {
                b't' => self.ty()?,
                b'e' => self.name.push_str("‹env›"),
                b'k' => self.name.push_str("‹value›"),
                _ => return None,
            }
        }
        self.name.push('>');
        Some(())
    }

    fn ty(&mut self) -> Option<()> {
        loop {
            match self.byte()? {
                b'p' => self.name.push('*'),
                b'q' => self.name.push('?'),
                b'd' => {
                    self.path()?;
                    return self.args();
                }
                c @ (b'u' | b'i' | b'f') => {
                    let width = self.count(false)?;
                    return write!(self.name, "{}{width}", c as char).ok();
                }
                c => {
                    self.name.push_str(match c {
                        b'b' => "bool",
                        b'v' => "void",
                        b'w' => "usize",
                        b'j' => "isize",
                        b's' => "str",
                        b'x' => "‹type›",
                        _ => return None,
                    });
                    return Some(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_vector() {
        let unit = |tag| node(tag, &[]);
        let target = node(
            "target",
            &[
                atom("x86_64-unknown-linux-gnu"),
                atom("le"),
                atom("64"),
                atom("flurry-1"),
            ],
        );
        let package = node(
            "package",
            &[
                atom("demo"),
                unit("unversioned"),
                unit("root"),
                unit("config"),
            ],
        );
        let owner = node(
            "owner",
            &[
                package,
                node("module", &[atom("math")]),
                node("function", &[atom("bump")]),
            ],
        );
        let u = node("direct", &[node("u", &[atom("32")])]);
        let call = node(
            "call",
            &[
                unit("fast"),
                unit("fixed"),
                node("params", &[u]),
                node("result", &[u]),
                unit("env"),
                unit("errors"),
                unit("effects"),
                unit("hidden"),
            ],
        );
        let digest = full_digest(node(
            "link",
            &[
                target,
                unit("fn"),
                owner,
                unit("args"),
                call,
                unit("choices"),
            ],
        ));
        assert_eq!(
            flurry_hash::hex_encode(&digest),
            "a6966dd45c224e4ea2583a44e974007f9c204ae18a50c54dc6b2f6697d9782ee"
        );
        let mut path = View::default();
        path.segment('P', "demo");
        path.segment('M', "math");
        let mut args = View::default();
        args.arguments(0);
        let name = path.finish('F', "bump", &args, digest);
        assert_eq!(
            name,
            "_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb"
        );
        assert_eq!(
            format!("{:#}", decode(&name).unwrap()),
            "demo.math.bump [fn, u2lg3vc4ejhe5isyhjcos5aap6ocasxb]"
        );
    }

    #[test]
    fn structural_names_and_limits() {
        let make = |pkg: &str, leaf: &str, params: &str| {
            let mut path = View::default();
            path.segment('P', pkg);
            let mut args = View::default();
            args.push(params);
            let name = path.finish('M', leaf, &args, [0; 32]);
            assert!(name.len() <= LIMIT);
            decode(&name).unwrap().name
        };
        assert_eq!(
            make("a__b", "α.x", "G4_tu32_tpqbktdP1_xN1_YG1_e"),
            "a__b.\"α.x\"<u32, *?bool, ‹value›, x.Y<‹env›>>"
        );
        assert_eq!(make("p", "bump", &"x".repeat(220)), "p.bump<‹…›>");
        assert_eq!(make(&"a".repeat(200), "bump", "G0_"), "‹…›.bump<‹…›>");
        assert_eq!(make("p", &"x".repeat(201), "G0_"), "‹…›<‹…›>");
    }

    #[test]
    fn malformed_symbols_cannot_partially_decode() {
        for bad in [
            "P04_demoN4_bumpG0_",
            "P1_pN0_G0_",
            "Px1_61N1_xG0_",
            "P1_pNx1_ffG0_",
            "P1_pNx1_00G0_",
            "P1_pN1_nG1_tp",
            "P1_pN1_nG0__",
            "P1_pN1_nG18446744073709551616_",
            "P1_pN1_nG1_tu0_",
            "ZN3_abcG0_",
            "P1_pN1_nG2_tb",
            "P1_pN1_nG+1_k",
        ] {
            assert_eq!(
                decode(&format!("_FL3F{bad}H{}", "a".repeat(32))),
                Err(DecodeError::Malformed)
            );
        }
        assert_eq!(decode("_FL4"), Err(DecodeError::UnknownVersion));
        assert_eq!(decode("main"), Err(DecodeError::Foreign));
    }
}
