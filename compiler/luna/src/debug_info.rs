//! Source coordinates and cache inputs shared by the driver and the LLVM sink.
use fcu::{Fcu, SourceFileLineIndex};
use fcu_iir::{CguPlan, IirUnit};
use flurry_hash::Sha256;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DebugLevel {
    #[default]
    None,
    Lines,
    Full,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugOptions {
    pub level: DebugLevel,
    pub separate: bool,
    pub prefixes: Vec<(PathBuf, PathBuf)>,
}

impl DebugOptions {
    pub fn enabled(&self) -> bool {
        self.level != DebugLevel::None
    }

    pub fn remap(&mut self, arg: &str) -> Result<(), String> {
        let (a, b) = arg
            .split_once('=')
            .filter(|(a, _)| !a.is_empty())
            .ok_or("--remap-path-prefix requires FROM=TO")?;
        if let Some((_, dest)) = self.prefixes.iter().find(|(p, _)| p == Path::new(a)) {
            if dest != Path::new(b) {
                return Err(format!("conflicting debug path mappings for {a}"));
            }
        } else {
            self.prefixes.push((a.into(), b.into()));
        }
        Ok(())
    }

    pub(crate) fn sources(&self, fcu: &Fcu) -> Sources {
        let mut files = fcu.cold_meta.source_files();
        files.sort_by_key(|f| f.start_pos);
        for f in &mut files {
            let path = Path::new(&f.file_path);
            if let Some((base, to)) = self
                .prefixes
                .iter()
                .filter(|(from, _)| path.starts_with(from))
                .max_by_key(|(from, _)| from.components().count())
            {
                f.file_path = to
                    .join(path.strip_prefix(base).unwrap())
                    .to_string_lossy()
                    .into_owned();
            }
        }
        Sources(files)
    }

    pub(crate) fn plan(&self, fcu: &Fcu, units: &[IirUnit], plan: &CguPlan) -> CguPlan {
        let sources = self.sources(fcu);
        let mut plan = plan.clone();
        for cgu in &mut plan.cgus {
            let mut h = Sha256::new();
            h.update(b"luna.dwarf.v2");
            h.update(&cgu.cache_key.0);
            h.update_bool(self.level == DebugLevel::Full);
            for &idx in &cgu.unit_indices {
                let u = &units[idx];
                h.update_str(&u.symbol);
                let start = function_start(fcu, u);
                for pos in std::iter::once(start).chain(u.spans.iter().map(|s| s.start)) {
                    if let Some((file, line, col)) = sources.lookup(pos) {
                        h.update_u8(1);
                        h.update_str(file);
                        h.update_u32(line);
                        h.update_u32(col);
                    } else {
                        h.update_u8(0);
                    }
                }
                if self.level == DebugLevel::Full {
                    for local in &u.locals {
                        h.update_str(local.name.get().map_or("", |n| fcu.pool.sym_str(n)));
                        h.update_u32(local.scope_depth.into());
                    }
                }
            }
            cgu.cache_key.0 = h.finalize();
        }
        plan
    }
}

pub(crate) struct Sources(Vec<SourceFileLineIndex>);

impl Sources {
    pub(crate) fn lookup(&self, pos: u32) -> Option<(&str, u32, u32)> {
        if pos == 0 || pos == u32::MAX {
            return None;
        }
        let i = self
            .0
            .partition_point(|f| f.start_pos <= pos)
            .checked_sub(1)?;
        let file = &self.0[i];
        if pos > file.end_pos {
            return None;
        }
        let line = file.line_starts.partition_point(|p| *p <= pos);
        let col = pos - file.line_starts[line.checked_sub(1)?] + 1;
        Some((&file.file_path, line as u32, col))
    }
}

pub(crate) fn function_start(fcu: &Fcu, u: &IirUnit) -> u32 {
    if fcu.decls.meta(u.key.decl).is_none()
        || u.link_digest == [0; 32]
        || u.symbol.starts_with("_FL3D")
    {
        return 0;
    }
    fcu.cold_meta
        .reflection_span(u.key.decl)
        .map(|(_, s)| s.start)
        .filter(|p| *p > 0)
        .or_else(|| u.spans.iter().map(|s| s.start).filter(|p| *p != 0).min())
        .unwrap_or_default()
}
