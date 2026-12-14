//! Build mode and target configuration options parsed from CLI flags.

use std::collections::BTreeMap;

use crate::cli::Emit;

/// Explicit build-mode overrides (`--build-mode <mode>` / `--package-build-mode <pkg>=<mode>`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModeOptions {
    pub default_mode: Option<String>,
    pub package_modes: BTreeMap<String, String>,
}

impl ModeOptions {
    pub fn set_primary(&mut self, mode: String) -> Result<(), String> {
        if mode.trim().is_empty() {
            return Err("build mode must not be empty".into());
        }
        if self.default_mode.replace(mode).is_some() {
            return Err("--build-mode may only be specified once".into());
        }
        Ok(())
    }

    pub fn add_package(&mut self, spec: &str) -> Result<(), String> {
        let (pkg, mode) = spec
            .split_once('=')
            .ok_or("--package-build-mode requires package=mode")?;
        if pkg.trim().is_empty() || mode.trim().is_empty() {
            return Err("--package-build-mode requires non-empty package and mode".into());
        }
        self.package_modes
            .insert(pkg.trim().to_owned(), mode.trim().to_owned());
        Ok(())
    }

    pub fn validate_stage(&self, _emit: Emit) -> Result<(), String> {
        Ok(())
    }
}

/// Explicit target architecture / OS / CPU / feature overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetOptions {
    pub target_triple: Option<String>,
    pub target_arch: Option<String>,
    pub target_os: Option<String>,
    pub target_pointer_bits: Option<u32>,
    pub target_cpu: Option<String>,
    pub target_features: BTreeMap<String, bool>,
    pub package_targets: BTreeMap<String, (String, String, u32)>,
    pub package_features: BTreeMap<String, BTreeMap<String, bool>>,
}

impl TargetOptions {
    pub fn set_target_triple(&mut self, triple: String) -> Result<(), String> {
        let trimmed = triple.trim();
        if trimmed.is_empty() {
            return Err("--target value must not be empty".into());
        }
        let spec = fcu::FcuTargetSpec::from_triple(trimmed);
        self.target_triple = Some(trimmed.to_owned());
        self.target_arch = Some(spec.arch);
        self.target_os = Some(spec.os);
        self.target_pointer_bits = Some(spec.pointer_bits);
        Ok(())
    }

    pub fn effective_fcu_target(&self) -> fcu::FcuTargetSpec {
        let is_native_host = self.target_triple.is_none()
            && self.target_arch.is_none()
            && self.target_os.is_none()
            && self.target_pointer_bits.is_none();
        let mut spec = if let Some(ref triple) = self.target_triple {
            fcu::FcuTargetSpec::from_triple(triple)
        } else {
            fcu::FcuTargetSpec::host()
        };
        if let Some(ref arch) = self.target_arch {
            spec.arch = fcu::FcuTargetSpec::normalize_arch(arch);
        }
        if let Some(ref os) = self.target_os {
            spec.os = fcu::FcuTargetSpec::normalize_os(os);
        }
        if let Some(bits) = self.target_pointer_bits {
            spec.pointer_bits = bits;
        }
        let mut merged_features = std::collections::BTreeMap::<String, bool>::new();
        if is_native_host && matches!(self.target_cpu.as_deref(), None | Some("native")) {
            let mut tc = crate::host::Toolchain::default();
            tc.target_cpu = self.target_cpu.clone();
            if let Ok(nbt) = tc.native_build_target() {
                merged_features.extend(nbt.features);
            }
        }
        for (k, v) in &self.target_features {
            merged_features.insert(k.clone(), *v);
        }
        spec.features = merged_features.into_iter().collect();
        spec
    }

    pub fn effective_llvm_triple(&self) -> Option<String> {
        if let Some(ref triple) = self.target_triple {
            return Some(triple.clone());
        }
        if self.target_arch.is_some()
            || self.target_os.is_some()
            || self.target_pointer_bits.is_some()
        {
            return Some(self.effective_fcu_target().canonical_llvm_triple());
        }
        None
    }

    pub fn effective_llvm_target_attrs(&self) -> Option<String> {
        if self.target_features.is_empty() {
            return None;
        }
        let attrs: Vec<String> = self
            .target_features
            .iter()
            .map(|(feat, enabled)| {
                if *enabled {
                    format!("+{feat}")
                } else {
                    format!("-{feat}")
                }
            })
            .collect();
        Some(attrs.join(","))
    }

    pub fn package_identity(value: &str) -> Result<String, String> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err("package build target identity must not be empty".into());
        }
        Ok(trimmed.to_owned())
    }

    pub fn set_target(
        &mut self,
        owner: Option<String>,
        arch: String,
        os: String,
        bits: &str,
    ) -> Result<(), String> {
        if arch.trim().is_empty() {
            return Err("build target architecture must not be empty".into());
        }
        if os.trim().is_empty() {
            return Err("build target OS must not be empty".into());
        }
        let width: u32 = bits
            .parse()
            .map_err(|_| format!("invalid pointer width '{bits}'"))?;
        if !matches!(width, 16 | 32 | 64) {
            return Err(format!("unsupported pointer width '{width}'"));
        }
        if let Some(pkg) = owner {
            self.package_targets.insert(pkg, (arch, os, width));
        } else {
            self.target_triple = None;
            self.target_arch = Some(arch);
            self.target_os = Some(os);
            self.target_pointer_bits = Some(width);
        }
        Ok(())
    }

    pub fn set_target_cpu(&mut self, cpu: String) -> Result<(), String> {
        if cpu.trim().is_empty() {
            return Err("--target-cpu value must not be empty".into());
        }
        self.target_cpu = Some(cpu);
        Ok(())
    }

    pub fn add_feature(&mut self, owner: Option<String>, spec: &str) -> Result<(), String> {
        let (name, enabled) = Self::parse_feature_spec(spec)?;
        if let Some(pkg) = owner {
            self.package_features
                .entry(pkg)
                .or_default()
                .insert(name, enabled);
        } else {
            self.target_features.insert(name, enabled);
        }
        Ok(())
    }

    pub fn parse_feature_spec(spec: &str) -> Result<(String, bool), String> {
        let trimmed = spec.trim();
        if let Some((raw_name, raw_val)) = trimmed.split_once('=') {
            let name = raw_name.trim();
            let val = raw_val.trim();
            if name.is_empty() {
                return Err("build feature name must not be empty".into());
            }
            let enabled = match val {
                "true" | "1" => true,
                "false" | "0" => false,
                _ => {
                    return Err(format!(
                        "invalid build feature value '{val}' for '{name}'; expected true or false"
                    ));
                }
            };
            Ok((name.to_owned(), enabled))
        } else if let Some(rest) = trimmed.strip_prefix('+')
            && !rest.is_empty()
        {
            Ok((rest.to_owned(), true))
        } else if let Some(rest) = trimmed.strip_prefix('-')
            && !rest.is_empty()
        {
            Ok((rest.to_owned(), false))
        } else if !trimmed.is_empty() {
            Ok((trimmed.to_owned(), true))
        } else {
            Err("build feature name must not be empty".into())
        }
    }

    pub fn validate_stage(&self, _emit: Emit) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_target_drives_effective_llvm_triple_and_overrides_prior_triple() {
        let mut opts = TargetOptions::default();
        opts.set_target_triple("x86_64-pc-windows-gnu".into())
            .unwrap();
        assert_eq!(
            opts.effective_llvm_triple().as_deref(),
            Some("x86_64-pc-windows-gnu")
        );

        opts.set_target(None, "aarch64".into(), "linux".into(), "64")
            .unwrap();
        assert_eq!(
            opts.effective_llvm_triple().as_deref(),
            Some("aarch64-unknown-linux-gnu")
        );
        let spec = opts.effective_fcu_target();
        assert_eq!(spec.arch, "aarch64");
        assert_eq!(spec.os, "linux");
        assert_eq!(spec.pointer_bits, 64);

        opts.set_target(None, "wasm32".into(), "wasi".into(), "32")
            .unwrap();
        assert_eq!(
            opts.effective_llvm_triple().as_deref(),
            Some("wasm32-wasip1")
        );
    }

    #[test]
    fn parse_feature_spec_supports_equals_and_sign_forms() {
        let mut opts = TargetOptions::default();
        opts.add_feature(None, "avx2=true").unwrap();
        opts.add_feature(None, "fma=false").unwrap();
        opts.add_feature(None, "+sse4.2").unwrap();
        opts.add_feature(None, "-bmi1").unwrap();
        assert_eq!(
            opts.effective_llvm_target_attrs().as_deref(),
            Some("+avx2,-bmi1,-fma,+sse4.2")
        );
        assert!(opts.add_feature(None, "avx2=maybe").is_err());
        assert!(opts.add_feature(None, "=true").is_err());
        assert!(
            opts.set_target(None, "".into(), "linux".into(), "64")
                .is_err()
        );
    }
}
