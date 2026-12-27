use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use crate::{
    cli::display::logging::warning,
    installer::types::{PackageId, VersionIntervals},
    platforms::{Target, TargetArchitecture},
    repositories::types::{Checksum, FileSize, TargetBounds, target_bounds::TargetName},
};

/// Represents the identifier of a prebuild file.
pub struct PrebuildFileId<'a> {
    pub package_id: &'a PackageId,
    pub revision: u64,
    pub prebuild_id: &'a str,
    pub extension: &'a str,
}

/// Represents the metadata file that comes with a prebuild.
#[derive(Serialize, Deserialize, Debug)]
pub struct PrebuildFileMeta {
    pub file_extension: String,
    pub checksum: Checksum,
    pub size: FileSize,
}

/// Represents the `prebuilds.toml` file, containing a list of all prebuilds that can be generated.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PrebuildsList {
    // A mapping from prebuild id to prebuild metadata
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    prebuilds: HashMap<String, PrebuildMeta>,
}

/// Represents the information about a prebuild in the `prebuilds.toml` file.
#[cfg_attr(test, derive(PartialEq))]
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PrebuildMeta {
    targets: Vec<TargetBounds>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_paths: Vec<PathBuf>,
}

impl<'a> PrebuildFileId<'a> {
    /// Creates a new `PrebuildFileId` from the required identifying information.
    pub fn from(package_id: &'a PackageId, revision: u64, prebuild_id: &'a str, prebuild_meta: &'a PrebuildFileMeta) -> Self {
        Self {
            package_id,
            revision,
            prebuild_id,
            extension: &prebuild_meta.file_extension,
        }
    }
}

impl PrebuildsList {
    /// Gets the prebuild that satisfies the given target the best.
    /// Returns the prebuild id and the `PrebuildMeta`, or `None` if no matching prebuild can be found.
    pub fn get_best_prebuild(&self, target: &Target) -> Option<(&String, &PrebuildMeta)> {
        let mut best_prebuild = None;
        let mut best_priority = 0;

        for (id, meta) in &self.prebuilds {
            let Some((priority, _)) = TargetBounds::get_best_target_priority(target, meta.targets.iter().collect()) else {
                continue;
            };

            if priority < best_priority {
                continue;
            }

            if priority == best_priority {
                warning!("Found two targets that satisfy and have the same priority!");
            }

            best_prebuild = Some((id, meta));
            best_priority = priority;
        }

        best_prebuild
    }

    /// Creates a default `PrebuildsList`, containing a prebuild for all supported targets.
    pub fn default<'a>(supported_targets: impl Iterator<Item = &'a TargetBounds>) -> Self {
        // Extract only supported targets from the given target bounds
        let mut targets = HashSet::new();
        for supported_target in supported_targets {
            match &supported_target.name {
                TargetName::Architecture(architecture) => {
                    targets.insert(architecture);
                },
                TargetName::Os(os) => targets.extend(TargetArchitecture::values().iter().filter(|x| x.get_os() == *os)),
                TargetName::Unix => targets.extend(TargetArchitecture::values().iter().filter(|x| x.get_os().is_unix())),
            }
        }

        let mut prebuilds = HashMap::new();
        for architecture in targets {
            let target = TargetBounds {
                name: TargetName::Architecture(architecture.clone()),
                addition: None,
                version_intervals: VersionIntervals::default(),
            };
            prebuilds.insert(
                architecture.to_string(),
                PrebuildMeta {
                    targets: vec![target],
                    exclude_paths: Vec::new(),
                },
            );
        }

        Self { prebuilds }
    }

    /// Creates the default prebuild id and meta pair for the given target.
    pub fn default_for_target(target: &Target) -> (String, PrebuildMeta) {
        let target_bounds = TargetBounds {
            name: TargetName::Architecture(target.architecture.clone()),
            addition: None,
            version_intervals: VersionIntervals::default(),
        };

        let prebuild_meta = PrebuildMeta {
            targets: vec![target_bounds],
            exclude_paths: Vec::new(),
        };

        (target.architecture.to_string(), prebuild_meta)
    }
}

#[cfg(test)]
pub mod tests {

    use std::str::FromStr;

    use crate::{installer::types::version_tests::create_version, platforms::OsVersion};

    use super::*;

    #[test]
    fn best_prebuild() {
        let target = Target {
            architecture: TargetArchitecture::MacOsAarch64,
            os: OsVersion::MacOs {
                version: create_version("3.4.1"),
            },
        };

        let prebuild_meta_a = PrebuildMeta {
            targets: vec![TargetBounds::from_str("unix").unwrap(), TargetBounds::from_str("mac").unwrap()],
            exclude_paths: vec![],
        };

        let prebuild_meta_b = PrebuildMeta {
            targets: vec![TargetBounds::from_str("linux").unwrap()],
            exclude_paths: vec![],
        };

        let prebuilds = HashMap::from([("a".into(), prebuild_meta_a.clone()), ("b".into(), prebuild_meta_b)]);
        let prebuilds_list = PrebuildsList { prebuilds };

        assert_eq!(
            prebuilds_list.get_best_prebuild(&target),
            Some((&"a".to_string(), &prebuild_meta_a))
        );
    }

    #[test]
    fn best_prebuild_no_match() {
        let target = Target {
            architecture: TargetArchitecture::MacOsAarch64,
            os: OsVersion::MacOs {
                version: create_version("3.4.1"),
            },
        };

        let prebuild_meta = PrebuildMeta {
            targets: vec![TargetBounds::from_str("linux").unwrap()],
            exclude_paths: vec![],
        };

        let prebuilds = HashMap::from([("a".into(), prebuild_meta.clone())]);
        let prebuilds_list = PrebuildsList { prebuilds };

        assert_eq!(prebuilds_list.get_best_prebuild(&target), None);
    }
}
