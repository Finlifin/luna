//! Linux ELF debug companions and physical symbol queries. Source paths come
//! only from DWARF or a validated FL3 view, never from local source guesses.
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, PartialEq, Eq)]
pub struct Query {
    pub object: PathBuf,
    pub choice: Selection,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Selection {
    Address(u64),
    Lookup(String),
}

fn tool(name: &str, args: impl Fn(&mut Command)) -> Result<Output, String> {
    for program in [format!("llvm-{name}-21"), format!("llvm-{name}")] {
        let mut cmd = Command::new(&program);
        args(&mut cmd);
        match cmd.output() {
            Ok(out) if out.status.success() => return Ok(out),
            Ok(out) => {
                return Err(format!(
                    "{program} failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("cannot run {program}: {e}")),
        }
    }
    Err(format!("llvm-{name} not found on PATH"))
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut n = i as u32;
        for _ in 0..8 {
            n = (n >> 1) ^ if n & 1 == 1 { 0xedb88320 } else { 0 };
        }
        *t = n;
    }
    !data.iter().fold(u32::MAX, |crc, &b| {
        table[((crc as u8) ^ b) as usize] ^ (crc >> 8)
    })
}

// Only read the section names, GNU debug link and build ID. LLVM handles
// symbols and DWARF, including optimized inline stacks and location lists.
struct Elf<'a> {
    id: Option<&'a [u8]>,
    link: Option<(&'a str, u32)>,
}

fn number(data: &[u8], offset: usize, width: usize, le: bool) -> Option<u64> {
    let bytes = data.get(offset..offset.checked_add(width)?)?;
    let mut v = 0;
    for i in 0..width {
        v = (v << 8) | u64::from(bytes[if le { width - i - 1 } else { i }]);
    }
    Some(v)
}

fn elf(data: &[u8]) -> Option<Elf<'_>> {
    if data.get(..4)? != b"\x7fELF" {
        return None;
    }
    let (width, shoff, shentsize) = match data.get(4)? {
        1 => (4, 32, 46),
        2 => (8, 40, 58),
        _ => return None,
    };
    let le = match data.get(5)? {
        1 => true,
        2 => false,
        _ => return None,
    };
    let read = |s: &[u8], pos, n| usize::try_from(number(s, pos, n, le)?).ok();
    if !matches!(read(data, 16, 2)?, 2 | 3) {
        return None;
    }
    let base = read(data, shoff, width)?;
    let stride = read(data, shentsize, 2)?;
    let count = read(data, shentsize + 2, 2)?;
    let names = read(data, shentsize + 4, 2)?;
    if stride < if width == 4 { 40 } else { 64 } || names >= count {
        return None;
    }
    let sections = data.get(base..)?.get(..stride.checked_mul(count)?)?;
    let payload = |h: &[u8]| {
        let start = read(h, 8 + 2 * width, width)?;
        let len = read(h, 8 + 3 * width, width)?;
        data.get(start..)?.get(..len)
    };
    let strings = payload(&sections[names * stride..])?;
    let mut out = Elf {
        id: None,
        link: None,
    };
    for h in sections.chunks_exact(stride) {
        let s = strings.get(read(h, 0, 4)?..)?;
        if !s.starts_with(b".gnu_debuglink\0") && !s.starts_with(b".note.gnu.build-id\0") {
            continue;
        }
        let p = payload(h)?;
        if s.starts_with(b".gnu_debuglink") {
            let n = p.iter().position(|&b| b == 0)?;
            let name = std::str::from_utf8(&p[..n]).ok()?;
            if Path::new(name).file_name()?.to_str()? != name
                || n == 0
                || (n + 4) & !3 != p.len().checked_sub(4)?
            {
                return None;
            }
            out.link = Some((name, number(p, p.len() - 4, 4, le)? as u32));
        } else {
            if read(p, 0, 4)? != 4 || read(p, 8, 4)? != 3 || p.get(12..16)? != b"GNU\0" {
                return None;
            }
            let len = read(p, 4, 4)?;
            if len == 0 {
                return None;
            }
            out.id = Some(p.get(16..)?.get(..len)?);
        }
    }
    Some(out)
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn companion(image: &Path) -> Result<Option<PathBuf>, String> {
    let data = read_file(image)?;
    let info = elf(&data).ok_or_else(|| {
        format!(
            "expected a linked ELF image with section headers: {}",
            image.display()
        )
    })?;
    let Some((name, crc)) = info.link else {
        return Ok(None);
    };
    let path = image.with_file_name(name);
    let bytes = read_file(&path)?;
    let debug = elf(&bytes).ok_or("invalid ELF debug companion")?;
    if crc32(&bytes) != crc || (info.id.is_some() && info.id != debug.id) {
        return Err(format!(
            "debug file {} does not match {} (CRC or build ID)",
            path.display(),
            image.display()
        ));
    }
    Ok(Some(path))
}

pub(crate) fn has_matching_debug(image: &Path) -> bool {
    matches!(companion(image), Ok(Some(_)))
}

impl Query {
    pub fn execute(&self) -> Result<String, String> {
        let image = self
            .object
            .canonicalize()
            .map_err(|e| format!("cannot open {}: {e}", self.object.display()))?;
        let debug = companion(&image)?.unwrap_or(image);
        match &self.choice {
            Selection::Address(addr) => {
                let result = tool("symbolizer", |cmd| {
                    cmd.args(["--functions=linkage", "--inlines", "--obj"])
                        .arg(&debug)
                        .arg(format!("0x{addr:x}"));
                })?;
                let raw = String::from_utf8_lossy(&result.stdout);
                let mut out = String::new();
                let mut lines = raw.lines().filter(|s| !s.is_empty());
                while let Some(sym) = lines.next() {
                    let site = lines.next().unwrap_or("??:0:0");
                    if sym == "??" && site.starts_with("??:") {
                        continue;
                    }
                    let name = fcu_iir::fl3::decode(sym)
                        .map(|v| v.name)
                        .unwrap_or_else(|_| sym.into());
                    out.push_str(&format!("{name}  {site}\n"));
                }
                if out.is_empty() {
                    out = format!("{}  0x{addr:x} (unknown)\n", self.object.display());
                }
                Ok(out)
            }
            Selection::Lookup(want) => {
                let result = tool("nm", |cmd| {
                    cmd.args(["--defined-only", "--format=posix", "--print-size"])
                        .arg(&debug);
                })?;
                let mut hits = Vec::new();
                for line in String::from_utf8_lossy(&result.stdout).lines() {
                    let mut fields = line.split_whitespace();
                    let (Some(sym), Some(_kind), Some(addr), Some(size)) =
                        (fields.next(), fields.next(), fields.next(), fields.next())
                    else {
                        continue;
                    };
                    let name = fcu_iir::fl3::decode(sym)
                        .map(|d| d.name)
                        .unwrap_or_else(|_| sym.to_owned());
                    if name != *want && sym != want {
                        continue;
                    }
                    let (Ok(address), Ok(length)) =
                        (u64::from_str_radix(addr, 16), u64::from_str_radix(size, 16))
                    else {
                        continue;
                    };
                    let range = match address.checked_add(length) {
                        Some(end) if length != 0 => format!("[0x{address:x}, 0x{end:x})"),
                        _ => format!("0x{address:x}"),
                    };
                    hits.push((address, format!("{range}  {name}  {sym}\n")));
                }
                hits.sort();
                if hits.is_empty() {
                    return Err(format!("no physical symbol matches {want}"));
                }
                Ok(hits.into_iter().map(|(_, s)| s).collect())
            }
        }
    }
}

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn split(
    output: &Path,
    link: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = output.file_name().ok_or("invalid executable output path")?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temp = parent
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join(format!(
            ".luna-debug-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    fs::create_dir(&temp).map_err(|e| format!("cannot stage debug output: {e}"))?;
    let stage = Stage(temp);
    let full_dir = stage.0.join("linked");
    fs::create_dir(&full_dir).map_err(|e| e.to_string())?;
    let input = full_dir.join(name);
    let mut debug_name = OsString::from(name);
    debug_name.push(".debug");
    let debug = full_dir.join(&debug_name);
    let dest = parent.join(&debug_name);
    let stripped = stage.0.join("stripped");
    fs::create_dir(&stripped).map_err(|e| e.to_string())?;
    let stripped = stripped.join(name);
    link(&input)?;
    if elf(&read_file(&input)?).is_none_or(|e| e.id.is_none()) {
        return Err("expected Linux ELF with a build ID".into());
    }
    tool("objcopy", |cmd| {
        cmd.arg("--only-keep-debug").arg(&input).arg(&debug);
    })?;
    let mut option = OsString::from("--add-gnu-debuglink=");
    option.push(&debug);
    tool("objcopy", |cmd| {
        cmd.arg("--strip-debug")
            .arg(&option)
            .arg(&input)
            .arg(&stripped);
    })?;
    fs::rename(&stripped, &input).map_err(|e| e.to_string())?;
    if companion(&input)?.is_none() {
        return Err("missing GNU debug link".into());
    }
    // Validate both staged files before replacing an existing executable.
    let backup = stage.0.join("previous.debug");
    let replace = dest.is_file();
    if replace {
        if !has_matching_debug(output) {
            return Err(format!(
                "refusing to overwrite unrelated file {}",
                dest.display()
            ));
        }
        fs::hard_link(&dest, &backup).map_err(|e| e.to_string())?;
    }
    fs::rename(&debug, &dest).map_err(|e| e.to_string())?;
    if let Err(e) = fs::rename(&input, output) {
        if replace {
            let _ = fs::rename(&backup, &dest);
        } else {
            let _ = fs::remove_file(&dest);
        }
        return Err(e.to_string());
    }
    Ok(output.to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn gnu_crc_and_truncated_header() {
        assert_eq!(super::crc32(b"123456789"), 0xcbf43926);
        assert!(super::elf(b"\x7fELF\x02\x01").is_none());
    }
}
