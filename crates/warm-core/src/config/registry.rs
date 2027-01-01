use super::{Profile, ToolState};
use anyhow::{Result, ensure};
use std::collections::BTreeSet;
use std::path::Path;

/// The name and project-relative launcher of a supported compiler.
#[derive(Debug)]
pub struct Compiler {
    pub name: &'static str,
    pub launcher: Option<&'static str>,
    pub load: fn(Option<&serde_json::value::RawValue>) -> Result<Box<dyn ToolState>>,
}

/// Built-in profile definitions and the compiler identifiers the executable accepts.
#[derive(Debug)]
pub struct Profiles {
    source: &'static str,
    compilers: &'static [Compiler],
    parsed: std::sync::OnceLock<Result<Vec<Profile>>>,
}

impl Profiles {
    /// Defers parsing until a project uses the built-in profiles.
    pub const fn new(source: &'static str, compilers: &'static [Compiler]) -> Self {
        Self {
            source,
            compilers,
            parsed: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn validate_registration(&self) -> Result<()> {
        for (i, compiler) in self.compilers.iter().enumerate() {
            let name = compiler.name;
            ensure!(!name.is_empty(), "Missing compiler name");
            ensure!(
                !self.compilers[..i].iter().any(|c| c.name == name),
                "Duplicate compiler {name}"
            );
        }
        Ok(())
    }

    pub(super) fn bundled(&self) -> Result<&[Profile]> {
        self.parsed
            .get_or_init(|| {
                let mut profiles: Vec<Profile> = json5::from_str(self.source)?;
                validate_profiles(&mut profiles)?;
                self.check(&profiles)?;
                Ok(profiles)
            })
            .as_deref()
            .map_err(|error| anyhow::anyhow!("Invalid built-in profiles: {error:#}"))
    }

    pub(super) fn compiler(&self, name: &str) -> Option<&'static Compiler> {
        self.compilers.iter().find(|compiler| compiler.name == name)
    }

    pub(super) fn matches_launcher(&self, path: &Path) -> bool {
        self.compilers
            .iter()
            .filter_map(|compiler| compiler.launcher)
            .any(|launcher| path.ends_with(launcher))
    }

    pub(super) fn check(&self, profiles: &[Profile]) -> Result<()> {
        for name in profiles.iter().filter_map(|p| p.compiler.as_deref()) {
            ensure!(self.compiler(name).is_some(), "Unknown compiler {name}");
        }
        Ok(())
    }
}

pub(super) fn validate_profiles(profiles: &mut [Profile]) -> Result<()> {
    let mut names = BTreeSet::new();
    for profile in profiles {
        profile.validate()?;
        ensure!(
            names.insert(&profile.executable),
            "Each executable can occur only once per profile list"
        );
    }
    Ok(())
}
